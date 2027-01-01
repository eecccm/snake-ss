//! 踢人/拉黑与解除拉黑协调器（纯离线，无网络 IO）：维护本房拉黑名单（按 `device_id`）、
//! 踢人确认清单（同设备其他全部身份）、同设备另一会话的联动断开结算，以及 `unban` 后
//! 各身份能否立即重入的判定。
//!
//! 对应 v4.6 Q3 C、v4.7 Q4 B、v4.8 Q7 A、v4.9 Q6 A、v5.0 Q6 A、v5.1 Q11 A、v5.7 Q8 B、
//! v5.8 Q1 A/Q2 B、v5.9 Q4 B、v6.0 Q3 A/Q5 A/Q9 A、v6.1 Q6 A，§10.1/§10.2：
//! - 仅房主可 `kick`/`unban`（否则 `NotHost`）；不能踢房主自己（`CannotKickHost`）。
//! - 等待大厅：可踢玩家/观众；但处于掉线等待重连倒计时中的玩家拒绝 `target_pending_reconnect`，
//!   掉线倒计时中的观众拒绝 `use_release_spectator`（改用 `release_spectator`，不拉黑）。
//! - 对局中：只能踢观众（玩家返回 `player_not_kickable_in_game`）；对局中掉线保留席位的观众
//!   可被踢并立即释放席位（R134：只有主动退出或被踢才立即释放）。
//! - 被踢玩家一律保留原 pid/昵称/原席位（`Reserved`，占名额；非系列赛同样保留，v5.7 Q8 B），
//!   观众立即移出观战席；被踢设备进入本房拉黑名单（`device_id` 为键），再次 `hello` 拒 `kicked`。
//! - 踢人确认 `kick_confirmation` 列出同设备在本房的全部其他身份（在线、掉线等待、仅保留席位、
//!   `withdrawn`、观众在线/掉线等待），即使没有活跃会话也列出保留身份；`execute_kick` 与确认清单
//!   使用同一份校验，保证“无提示不联动”。
//! - 同设备另一活跃/等待会话联动断开（`LinkedEffect`）：对局中玩家立即按主动退出判负离房
//!   （`voluntary_forfeit`，保留席位与积分）；等待大厅玩家按大厅主动退出（非系列赛释放席位、
//!   系列赛锁定期间保留席位/积分）；观众立即释放观战席位；原本处于掉线等待/投票/冷却的会话
//!   立即取消（`cancelled_disconnect_wait=true` 且 pid 进入 `pending_removals`，供
//!   `PauseCoordinator`/`VoteBoard` 接线移除 `paused.pending[]` 与当前轮投票/冷却）。
//!   仅有离线保留席位/`withdrawn` 身份时不产生联动，只拉黑。
//! - `unban` 只移除拉黑，不豁免口令/票据：观众若对局中且 `allow_midgame_spectate=true` 且观战席
//!   有空位可立即再观战，席满 `SpectatorFull`（`can_rejoin_now=false`），关闭中途观战
//!   `MidgameSpectateDisabled`；玩家对局中解除 `RoundInProgress`（须等本局结束回大厅），
//!   等待大厅（含系列赛锁定期间，可回原席）`can_rejoin_now=true` 且 `seat_reserved` 标出席位仍保留、
//!   `preserved_pid` 为原 pid；`series_generation` 变化说明已开启新系列赛（回来积分从 0 计）。
//!
//! 边界：不维护积分、票据、`rejoin_token`、暂停/投票状态机本身；`player_forfeit`/`leave_lobby`/
//! `spectator_left` 等其他广播由对应层按 `LinkedEffect` 生成；`MemberUnbanned.preserved_series_score`
//! 由系列赛账本提供。

use crate::lobby::RoomPhase;
use crate::messages::{
    EvictTreatment, KickReason, KickRole, Kicked, MemberKicked, MemberUnbanned, SameDeviceRole,
    SameDeviceRoleState, SessionEvictReason, SessionEvicted, UnbanBlockReason,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// 踢人目标：玩家 pid 或观众 sid。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KickTarget {
    Player(u8),
    Spectator(u32),
}

/// 玩家席位在本房的存在状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerPresence {
    /// 在线活跃会话。
    Online,
    /// 掉线等待重连/投票/冷却中（等待大厅掉线倒计时或对局中掉线暂停）。
    DisconnectWaiting,
    /// 离线保留席位（主动退出/被踢/掉线超时/判负后仍占玩家名额）。
    Reserved,
    /// 系列赛中已退出（`withdrawn`，占名额、保留积分）。
    Withdrawn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerEntry {
    pub pid: u8,
    pub name: String,
    pub device_id: Option<String>,
    pub presence: PlayerPresence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpectatorEntry {
    pub sid: u32,
    pub name: String,
    pub device_id: Option<String>,
    /// 在线活跃观众；`false` 表示掉线重连倒计时中（仍占观战席）。
    pub online: bool,
}

/// 拉黑名单条目（仅按 `device_id` 识别，换设备/重装后不再命中）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BanEntry {
    pub device_id: String,
    pub role: KickRole,
    pub pid: Option<u8>,
    pub sid: Option<u32>,
    pub name: String,
    pub banned_at_ms: u64,
    /// 拉黑时的系列赛代数；`unban` 时与当前代数比较判断是否已开启新系列赛。
    pub series_generation: u32,
}

/// 房主执行 `kick`/`unban` 的失败原因（`code()` 为线协议错误码）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KickError {
    NotHost,
    CannotKickHost,
    TargetNotFound,
    TargetPendingReconnect,
    PlayerNotKickableInGame,
    UseReleaseSpectator,
    NotBanned,
}

impl KickError {
    pub const fn code(self) -> &'static str {
        match self {
            KickError::NotHost => "not_host",
            KickError::CannotKickHost => "cannot_kick_host",
            KickError::TargetNotFound => "target_not_found",
            KickError::TargetPendingReconnect => "target_pending_reconnect",
            KickError::PlayerNotKickableInGame => "player_not_kickable_in_game",
            KickError::UseReleaseSpectator => "use_release_spectator",
            KickError::NotBanned => "not_banned",
        }
    }
}

/// 踢人确认（R166/R172）：目标信息 + 该设备在本房全部其他身份（含无活跃会话的保留身份）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KickConfirmation {
    pub target_role: KickRole,
    pub pid: Option<u8>,
    pub sid: Option<u32>,
    pub name: String,
    pub device_id: Option<String>,
    pub device_fp: Option<String>,
    pub other_identities: Vec<SameDeviceRole>,
}

/// 同设备另一会话被联动断开的结算口径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkedEffect {
    /// 对局中玩家：立即按主动退出判负离房（`voluntary_forfeit`），保留席位与当前系列赛积分。
    PlayerMatchForfeit {
        pid: u8,
        cancelled_disconnect_wait: bool,
    },
    /// 等待大厅玩家：按大厅主动退出处理；非系列赛 `seat_released=true` 释放席位，系列赛保留席位/积分。
    PlayerLobbyExit {
        pid: u8,
        seat_released: bool,
        cancelled_disconnect_wait: bool,
    },
    /// 同设备观众：立即释放观战席位（观众直接离席）。
    SpectatorReleased {
        sid: u32,
        cancelled_disconnect_wait: bool,
    },
}

/// `kick` 执行结果（用于生成 `kicked`/`member_kicked`/`session_evicted` 等消息与结算广播）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KickOutcome {
    pub target_role: KickRole,
    pub pid: Option<u8>,
    pub sid: Option<u32>,
    pub name: String,
    pub device_id: Option<String>,
    pub device_fp: Option<String>,
    /// 是否已加入拉黑名单（目标没有 `device_id` 时为 `false`）。
    pub banned: bool,
    /// 被踢玩家是否保留原席位（玩家恒为 `true`；观众为 `false`）。
    pub seat_preserved: bool,
    /// 踢人前采集的同设备其他身份清单（`member_kicked.same_device_roles[]`）。
    pub same_device_roles: Vec<SameDeviceRole>,
    pub linked: Vec<LinkedEffect>,
    /// 需要取消掉线等待/从 `paused.pending[]`、当前轮投票与冷却中移除的 pid（升序）。
    pub pending_removals: Vec<u8>,
}

impl KickOutcome {
    /// 发给被踢者的 `kicked(reason="host_kick")`。
    pub fn kicked_message(&self) -> Kicked {
        Kicked {
            role: self.target_role,
            pid: self.pid,
            sid: self.sid,
            reason: KickReason::HostKick,
        }
    }

    /// 广播的 `member_kicked`（含同设备其他身份清单一览）。
    pub fn member_kicked(&self) -> MemberKicked {
        MemberKicked {
            role: self.target_role,
            pid: self.pid,
            sid: self.sid,
            device_fp: self.device_fp.clone(),
            same_device_roles: self.same_device_roles.clone(),
        }
    }

    /// 同设备被联动断开的会话逐个生成 `session_evicted(reason="same_device_kick", treatment="immediate_forfeit")`。
    pub fn evictions(&self) -> Vec<SessionEvicted> {
        self.linked
            .iter()
            .map(|effect| match *effect {
                LinkedEffect::PlayerMatchForfeit { pid, .. }
                | LinkedEffect::PlayerLobbyExit { pid, .. } => SessionEvicted {
                    role: KickRole::Player,
                    pid: Some(pid),
                    sid: None,
                    reason: SessionEvictReason::SameDeviceKick,
                    treatment: EvictTreatment::ImmediateForfeit,
                },
                LinkedEffect::SpectatorReleased { sid, .. } => SessionEvicted {
                    role: KickRole::Spectator,
                    pid: None,
                    sid: Some(sid),
                    reason: SessionEvictReason::SameDeviceKick,
                    treatment: EvictTreatment::ImmediateForfeit,
                },
            })
            .collect()
    }
}

/// 解除拉黑结果（`unban` 成功后返回，用于广播 `member_unbanned`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnbanOutcome {
    pub device_id: String,
    pub role: KickRole,
    pub pid: Option<u8>,
    pub sid: Option<u32>,
    pub name: String,
    pub can_rejoin_now: bool,
    pub reason: Option<UnbanBlockReason>,
    pub seat_reserved: bool,
    pub preserved_pid: Option<u8>,
    pub series_generation: u32,
    /// 拉黑之后是否已开启新系列赛（回来保留原席位但新系列赛积分从 0 计）。
    pub new_series_since_ban: bool,
    pub spectator_slots_free: u8,
}

impl UnbanOutcome {
    /// 构造 `member_unbanned` 广播；`preserved_series_score` 由系列赛账本提供（新系列赛传 `Some(0)`）。
    pub fn to_member_unbanned(&self, preserved_series_score: Option<u32>) -> MemberUnbanned {
        MemberUnbanned {
            role: self.role,
            pid: self.pid,
            sid: self.sid,
            by: "host".into(),
            can_rejoin_now: self.can_rejoin_now,
            reason: self.reason,
            seat_reserved: self.seat_reserved,
            preserved_pid: self.preserved_pid,
            preserved_series_score,
            series_generation: Some(self.series_generation),
        }
    }
}

/// 设备指纹（用于 `member_kicked.device_fp` 等界面/日志展示，不暴露 `device_id` 原文）：
/// `SHA-256("snake-device-fp/1" ‖ device_id)` 前 16 位小写 hex。
pub fn device_fingerprint(device_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"snake-device-fp/1");
    hasher.update(device_id.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 踢人/拉黑/解封协调器：持有本房玩家与观众名册快照、拉黑名单与阶段/房间配置开关。
#[derive(Debug)]
pub struct KickCoordinator {
    host_pid: u8,
    phase: RoomPhase,
    allow_midgame_spectate: bool,
    max_spectators: u8,
    series_locked: bool,
    series_generation: u32,
    players: BTreeMap<u8, PlayerEntry>,
    spectators: BTreeMap<u32, SpectatorEntry>,
    bans: BTreeMap<String, BanEntry>,
}

impl KickCoordinator {
    /// 默认等待大厅阶段、允许中途观战、非系列赛锁定、系列赛代数 0。
    pub fn new(host_pid: u8, max_spectators: u8) -> Self {
        Self {
            host_pid,
            phase: RoomPhase::Lobby,
            allow_midgame_spectate: true,
            max_spectators,
            series_locked: false,
            series_generation: 0,
            players: BTreeMap::new(),
            spectators: BTreeMap::new(),
            bans: BTreeMap::new(),
        }
    }

    pub fn host_pid(&self) -> u8 {
        self.host_pid
    }

    pub fn phase(&self) -> RoomPhase {
        self.phase
    }

    pub fn set_phase(&mut self, phase: RoomPhase) {
        self.phase = phase;
    }

    pub fn allow_midgame_spectate(&self) -> bool {
        self.allow_midgame_spectate
    }

    pub fn set_allow_midgame_spectate(&mut self, allow: bool) {
        self.allow_midgame_spectate = allow;
    }

    pub fn max_spectators(&self) -> u8 {
        self.max_spectators
    }

    /// 系列赛锁定期间（首局 `start` 起至 `series_complete=true`，含两局间隙）。
    pub fn series_locked(&self) -> bool {
        self.series_locked
    }

    pub fn set_series_locked(&mut self, locked: bool) {
        self.series_locked = locked;
    }

    /// 系列赛代数（每次 `new_series` 递增），用于判断解除拉黑是否已跨系列赛。
    pub fn series_generation(&self) -> u32 {
        self.series_generation
    }

    pub fn set_series_generation(&mut self, generation: u32) {
        self.series_generation = generation;
    }

    /// 观战席剩余空位（掉线等待中的观众仍占席位）。
    pub fn spectator_slots_free(&self) -> u8 {
        let used = self.spectators.len().min(u8::MAX as usize) as u8;
        self.max_spectators.saturating_sub(used)
    }

    pub fn upsert_player(
        &mut self,
        pid: u8,
        name: impl Into<String>,
        device_id: Option<String>,
        presence: PlayerPresence,
    ) {
        self.players.insert(
            pid,
            PlayerEntry {
                pid,
                name: name.into(),
                device_id,
                presence,
            },
        );
    }

    pub fn remove_player(&mut self, pid: u8) -> bool {
        self.players.remove(&pid).is_some()
    }

    pub fn set_player_presence(&mut self, pid: u8, presence: PlayerPresence) -> bool {
        match self.players.get_mut(&pid) {
            Some(entry) => {
                entry.presence = presence;
                true
            }
            None => false,
        }
    }

    pub fn player(&self, pid: u8) -> Option<&PlayerEntry> {
        self.players.get(&pid)
    }

    pub fn upsert_spectator(
        &mut self,
        sid: u32,
        name: impl Into<String>,
        device_id: Option<String>,
        online: bool,
    ) {
        self.spectators.insert(
            sid,
            SpectatorEntry {
                sid,
                name: name.into(),
                device_id,
                online,
            },
        );
    }

    pub fn remove_spectator(&mut self, sid: u32) -> bool {
        self.spectators.remove(&sid).is_some()
    }

    pub fn set_spectator_online(&mut self, sid: u32, online: bool) -> bool {
        match self.spectators.get_mut(&sid) {
            Some(entry) => {
                entry.online = online;
                true
            }
            None => false,
        }
    }

    pub fn spectator(&self, sid: u32) -> Option<&SpectatorEntry> {
        self.spectators.get(&sid)
    }

    pub fn is_banned(&self, device_id: &str) -> bool {
        self.bans.contains_key(device_id)
    }

    pub fn ban(&self, device_id: &str) -> Option<&BanEntry> {
        self.bans.get(device_id)
    }

    pub fn ban_count(&self) -> usize {
        self.bans.len()
    }

    /// 当前拉黑名单设备（按 `device_id` 升序）。
    pub fn banned_devices(&self) -> Vec<&str> {
        self.bans.keys().map(String::as_str).collect()
    }

    /// 踢人前的权限/目标校验（`kick_confirmation` 与 `execute_kick` 共用）。
    fn validate(
        &self,
        requester_pid: u8,
        target: KickTarget,
    ) -> Result<(KickRole, Option<u8>, Option<u32>), KickError> {
        if requester_pid != self.host_pid {
            return Err(KickError::NotHost);
        }
        match target {
            KickTarget::Player(pid) => {
                if pid == self.host_pid {
                    return Err(KickError::CannotKickHost);
                }
                let entry = self.players.get(&pid).ok_or(KickError::TargetNotFound)?;
                if self.phase == RoomPhase::Playing {
                    return Err(KickError::PlayerNotKickableInGame);
                }
                if entry.presence == PlayerPresence::DisconnectWaiting {
                    return Err(KickError::TargetPendingReconnect);
                }
                Ok((KickRole::Player, Some(pid), None))
            }
            KickTarget::Spectator(sid) => {
                let entry = self.spectators.get(&sid).ok_or(KickError::TargetNotFound)?;
                if self.phase == RoomPhase::Lobby && !entry.online {
                    return Err(KickError::UseReleaseSpectator);
                }
                Ok((KickRole::Spectator, None, Some(sid)))
            }
        }
    }

    fn target_info(
        &self,
        role: KickRole,
        pid: Option<u8>,
        sid: Option<u32>,
    ) -> (String, Option<String>) {
        match role {
            KickRole::Player => {
                let entry = &self.players[&pid.expect("player pid")];
                (entry.name.clone(), entry.device_id.clone())
            }
            KickRole::Spectator => {
                let entry = &self.spectators[&sid.expect("spectator sid")];
                (entry.name.clone(), entry.device_id.clone())
            }
        }
    }

    /// 该设备在本房的其他全部身份（排除踢人目标本身），按玩家 pid、观众 sid 升序。
    fn same_device_roles(
        &self,
        device_id: Option<&str>,
        exclude: KickTarget,
    ) -> Vec<SameDeviceRole> {
        let Some(device_id) = device_id else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in self.players.values() {
            if entry.device_id.as_deref() != Some(device_id) {
                continue;
            }
            if matches!(exclude, KickTarget::Player(pid) if pid == entry.pid) {
                continue;
            }
            let state = match entry.presence {
                PlayerPresence::Online => SameDeviceRoleState::Online,
                PlayerPresence::DisconnectWaiting => SameDeviceRoleState::DisconnectWaiting,
                PlayerPresence::Reserved => SameDeviceRoleState::Reserved,
                PlayerPresence::Withdrawn => SameDeviceRoleState::Withdrawn,
            };
            out.push(SameDeviceRole {
                role: KickRole::Player,
                pid: Some(entry.pid),
                sid: None,
                name: entry.name.clone(),
                state,
            });
        }
        for entry in self.spectators.values() {
            if entry.device_id.as_deref() != Some(device_id) {
                continue;
            }
            if matches!(exclude, KickTarget::Spectator(sid) if sid == entry.sid) {
                continue;
            }
            let state = if entry.online {
                SameDeviceRoleState::SpectatorOnline
            } else {
                SameDeviceRoleState::SpectatorDisconnectWaiting
            };
            out.push(SameDeviceRole {
                role: KickRole::Spectator,
                pid: None,
                sid: Some(entry.sid),
                name: entry.name.clone(),
                state,
            });
        }
        out
    }

    /// 踢人确认清单：校验房主权限与目标可踢性，并列出同设备其他全部身份（R166/R172）。
    pub fn kick_confirmation(
        &self,
        requester_pid: u8,
        target: KickTarget,
    ) -> Result<KickConfirmation, KickError> {
        let (target_role, pid, sid) = self.validate(requester_pid, target)?;
        let (name, device_id) = self.target_info(target_role, pid, sid);
        let other_identities = self.same_device_roles(device_id.as_deref(), target);
        let device_fp = device_id.as_deref().map(device_fingerprint);
        Ok(KickConfirmation {
            target_role,
            pid,
            sid,
            name,
            device_id,
            device_fp,
            other_identities,
        })
    }

    /// 执行 `kick`：拉黑目标设备、被踢玩家保留席位、同设备另一会话联动断开。
    pub fn execute_kick(
        &mut self,
        requester_pid: u8,
        target: KickTarget,
        now_ms: u64,
    ) -> Result<KickOutcome, KickError> {
        let (target_role, pid, sid) = self.validate(requester_pid, target)?;
        let (name, device_id) = self.target_info(target_role, pid, sid);
        let same_device_roles = self.same_device_roles(device_id.as_deref(), target);
        let device_fp = device_id.as_deref().map(device_fingerprint);

        // 1) 被踢目标本身：玩家保留席位（Reserved），观众立即释放观战席。
        match target {
            KickTarget::Player(target_pid) => {
                if let Some(entry) = self.players.get_mut(&target_pid)
                    && matches!(
                        entry.presence,
                        PlayerPresence::Online | PlayerPresence::DisconnectWaiting
                    )
                {
                    entry.presence = PlayerPresence::Reserved;
                }
            }
            KickTarget::Spectator(target_sid) => {
                self.spectators.remove(&target_sid);
            }
        }

        // 2) 同设备其他身份联动断开（仅有离线保留/withdrawn 身份时不联动、只拉黑）。
        let mut linked = Vec::new();
        let mut pending_removals = Vec::new();
        if let Some(device_id) = device_id.as_deref() {
            let linked_players: Vec<(u8, PlayerPresence)> = self
                .players
                .values()
                .filter(|entry| entry.device_id.as_deref() == Some(device_id))
                .filter(|entry| {
                    !matches!(target, KickTarget::Player(t) if t == entry.pid)
                        && matches!(
                            entry.presence,
                            PlayerPresence::Online | PlayerPresence::DisconnectWaiting
                        )
                })
                .map(|entry| (entry.pid, entry.presence))
                .collect();
            for (linked_pid, presence) in linked_players {
                let cancelled = presence == PlayerPresence::DisconnectWaiting;
                if cancelled {
                    pending_removals.push(linked_pid);
                }
                match self.phase {
                    RoomPhase::Playing => {
                        if let Some(entry) = self.players.get_mut(&linked_pid) {
                            entry.presence = PlayerPresence::Reserved;
                        }
                        linked.push(LinkedEffect::PlayerMatchForfeit {
                            pid: linked_pid,
                            cancelled_disconnect_wait: cancelled,
                        });
                    }
                    RoomPhase::Lobby => {
                        if self.series_locked {
                            if let Some(entry) = self.players.get_mut(&linked_pid) {
                                entry.presence = PlayerPresence::Reserved;
                            }
                            linked.push(LinkedEffect::PlayerLobbyExit {
                                pid: linked_pid,
                                seat_released: false,
                                cancelled_disconnect_wait: cancelled,
                            });
                        } else {
                            self.players.remove(&linked_pid);
                            linked.push(LinkedEffect::PlayerLobbyExit {
                                pid: linked_pid,
                                seat_released: true,
                                cancelled_disconnect_wait: cancelled,
                            });
                        }
                    }
                }
            }

            let linked_spectators: Vec<(u32, bool)> = self
                .spectators
                .values()
                .filter(|entry| entry.device_id.as_deref() == Some(device_id))
                .filter(|entry| !matches!(target, KickTarget::Spectator(t) if t == entry.sid))
                .map(|entry| (entry.sid, !entry.online))
                .collect();
            for (linked_sid, cancelled) in linked_spectators {
                self.spectators.remove(&linked_sid);
                linked.push(LinkedEffect::SpectatorReleased {
                    sid: linked_sid,
                    cancelled_disconnect_wait: cancelled,
                });
            }
        }
        pending_removals.sort_unstable();

        // 3) 目标设备加入本房拉黑名单（按 device_id，仅房主 unban 或房间销毁解除）。
        let banned = match &device_id {
            Some(device_id) => {
                self.bans.insert(
                    device_id.clone(),
                    BanEntry {
                        device_id: device_id.clone(),
                        role: target_role,
                        pid,
                        sid,
                        name: name.clone(),
                        banned_at_ms: now_ms,
                        series_generation: self.series_generation,
                    },
                );
                true
            }
            None => false,
        };

        Ok(KickOutcome {
            target_role,
            pid,
            sid,
            name,
            device_id,
            device_fp,
            banned,
            seat_preserved: target_role == KickRole::Player,
            same_device_roles,
            linked,
            pending_removals,
        })
    }

    /// 解除拉黑（仅房主）：移出拉黑名单并判定观众/玩家此刻能否立即按正常准入重入。
    pub fn unban(&mut self, requester_pid: u8, device_id: &str) -> Result<UnbanOutcome, KickError> {
        if requester_pid != self.host_pid {
            return Err(KickError::NotHost);
        }
        let ban = self.bans.remove(device_id).ok_or(KickError::NotBanned)?;
        let free = self.spectator_slots_free();
        let (can_rejoin_now, reason, seat_reserved, preserved_pid) = match ban.role {
            KickRole::Spectator => {
                if free == 0 {
                    (false, Some(UnbanBlockReason::SpectatorFull), false, None)
                } else if self.phase == RoomPhase::Playing && !self.allow_midgame_spectate {
                    (
                        false,
                        Some(UnbanBlockReason::MidgameSpectateDisabled),
                        false,
                        None,
                    )
                } else {
                    (true, None, false, None)
                }
            }
            KickRole::Player => {
                let reserved =
                    ban.pid
                        .and_then(|pid| self.players.get(&pid))
                        .is_some_and(|entry| {
                            matches!(
                                entry.presence,
                                PlayerPresence::Reserved | PlayerPresence::Withdrawn
                            )
                        });
                match self.phase {
                    RoomPhase::Lobby => (true, None, reserved, ban.pid),
                    RoomPhase::Playing => (
                        false,
                        Some(UnbanBlockReason::RoundInProgress),
                        reserved,
                        ban.pid,
                    ),
                }
            }
        };
        let new_series_since_ban = self.series_generation != ban.series_generation;
        Ok(UnbanOutcome {
            device_id: ban.device_id,
            role: ban.role,
            pid: ban.pid,
            sid: ban.sid,
            name: ban.name,
            can_rejoin_now,
            reason,
            seat_reserved,
            preserved_pid,
            series_generation: self.series_generation,
            new_series_since_ban,
            spectator_slots_free: free,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coordinator(phase: RoomPhase, max_spectators: u8) -> KickCoordinator {
        let mut c = KickCoordinator::new(1, max_spectators);
        c.set_phase(phase);
        c.upsert_player(1, "房主", Some("dev-host".into()), PlayerPresence::Online);
        c.upsert_player(2, "玩家二", Some("dev-p2".into()), PlayerPresence::Online);
        c.upsert_player(3, "玩家三", Some("dev-p3".into()), PlayerPresence::Online);
        c.upsert_spectator(5, "观众五", Some("dev-s5".into()), true);
        c
    }

    #[test]
    fn host_only_kick_permissions_and_pending_guards() {
        let mut c = coordinator(RoomPhase::Lobby, 4);
        assert_eq!(
            c.kick_confirmation(2, KickTarget::Player(3)),
            Err(KickError::NotHost)
        );
        assert_eq!(
            c.execute_kick(2, KickTarget::Player(3), 10),
            Err(KickError::NotHost)
        );
        assert_eq!(
            c.execute_kick(1, KickTarget::Player(1), 10),
            Err(KickError::CannotKickHost)
        );
        assert_eq!(KickError::CannotKickHost.code(), "cannot_kick_host");
        assert_eq!(
            c.execute_kick(1, KickTarget::Player(9), 10),
            Err(KickError::TargetNotFound)
        );
        assert_eq!(
            c.execute_kick(1, KickTarget::Spectator(9), 10),
            Err(KickError::TargetNotFound)
        );

        // 等待大厅掉线等待重连中的玩家不可提前踢出（v6.0 Q3 A）。
        c.set_player_presence(3, PlayerPresence::DisconnectWaiting);
        assert_eq!(
            c.execute_kick(1, KickTarget::Player(3), 10),
            Err(KickError::TargetPendingReconnect)
        );
        assert_eq!(
            KickError::TargetPendingReconnect.code(),
            "target_pending_reconnect"
        );

        // 等待大厅掉线倒计时中的观众走 release_spectator，不拉黑（v6.2 Q8 C）。
        c.set_spectator_online(5, false);
        assert_eq!(
            c.execute_kick(1, KickTarget::Spectator(5), 10),
            Err(KickError::UseReleaseSpectator)
        );
        assert_eq!(c.ban_count(), 0);
        assert!(c.player(3).is_some());
        assert!(c.spectator(5).is_some());

        // 对局中只能踢观众，不能踢玩家（含离线保留席位的玩家）。
        c.set_phase(RoomPhase::Playing);
        c.set_player_presence(3, PlayerPresence::Online);
        assert_eq!(
            c.execute_kick(1, KickTarget::Player(2), 10),
            Err(KickError::PlayerNotKickableInGame)
        );
        c.set_player_presence(2, PlayerPresence::Reserved);
        assert_eq!(
            c.kick_confirmation(1, KickTarget::Player(2)),
            Err(KickError::PlayerNotKickableInGame)
        );
        assert_eq!(c.ban_count(), 0);
    }

    #[test]
    fn lobby_kick_player_bans_device_and_preserves_seat() {
        let mut c = coordinator(RoomPhase::Lobby, 4);
        let confirm = c.kick_confirmation(1, KickTarget::Player(2)).unwrap();
        assert_eq!(confirm.target_role, KickRole::Player);
        assert_eq!(confirm.pid, Some(2));
        assert_eq!(confirm.sid, None);
        assert_eq!(confirm.device_fp, Some(device_fingerprint("dev-p2")));
        assert!(confirm.other_identities.is_empty());

        let outcome = c.execute_kick(1, KickTarget::Player(2), 500).unwrap();
        assert!(outcome.banned);
        assert!(outcome.seat_preserved);
        assert!(outcome.linked.is_empty());
        assert!(outcome.pending_removals.is_empty());
        assert!(c.is_banned("dev-p2"));
        assert!(!c.is_banned("dev-p3"));
        let ban = c.ban("dev-p2").unwrap();
        assert_eq!(ban.role, KickRole::Player);
        assert_eq!(ban.pid, Some(2));
        assert_eq!(ban.banned_at_ms, 500);
        assert_eq!(ban.series_generation, 0);
        // 被踢玩家保留原 pid/昵称/原席位（非系列赛同样保留，v5.7 Q8 B）。
        let entry = c.player(2).unwrap();
        assert_eq!(entry.presence, PlayerPresence::Reserved);
        assert_eq!(entry.name, "玩家二");

        let kicked = outcome.kicked_message();
        assert_eq!(kicked.role, KickRole::Player);
        assert_eq!(kicked.pid, Some(2));
        assert_eq!(kicked.reason, KickReason::HostKick);
        let broadcast = outcome.member_kicked();
        assert_eq!(broadcast.sid, None);
        assert_eq!(
            broadcast.device_fp.as_deref(),
            Some(device_fingerprint("dev-p2").as_str())
        );
        assert!(broadcast.same_device_roles.is_empty());
        assert!(outcome.evictions().is_empty());
    }

    #[test]
    fn lobby_kick_spectator_links_same_device_player() {
        // 非系列赛：同设备在线玩家按大厅主动退出并释放席位。
        let mut c = coordinator(RoomPhase::Lobby, 4);
        c.upsert_spectator(6, "观众六", Some("dev-p2".into()), true);
        let confirm = c.kick_confirmation(1, KickTarget::Spectator(6)).unwrap();
        assert_eq!(confirm.target_role, KickRole::Spectator);
        assert_eq!(confirm.sid, Some(6));
        assert_eq!(confirm.other_identities.len(), 1);
        assert_eq!(confirm.other_identities[0].role, KickRole::Player);
        assert_eq!(confirm.other_identities[0].pid, Some(2));
        assert_eq!(
            confirm.other_identities[0].state,
            SameDeviceRoleState::Online
        );

        let outcome = c.execute_kick(1, KickTarget::Spectator(6), 700).unwrap();
        assert!(outcome.banned);
        assert!(!outcome.seat_preserved);
        assert_eq!(
            outcome.linked,
            vec![LinkedEffect::PlayerLobbyExit {
                pid: 2,
                seat_released: true,
                cancelled_disconnect_wait: false,
            }]
        );
        assert!(c.spectator(6).is_none());
        assert!(c.player(2).is_none());
        assert!(c.is_banned("dev-p2"));
        assert_eq!(outcome.member_kicked().same_device_roles.len(), 1);
        let evicted = outcome.evictions();
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].role, KickRole::Player);
        assert_eq!(evicted[0].pid, Some(2));
        assert_eq!(evicted[0].reason, SessionEvictReason::SameDeviceKick);
        assert_eq!(evicted[0].treatment, EvictTreatment::ImmediateForfeit);

        // 系列赛锁定期间：同设备在线玩家按大厅主动退出但保留席位/积分。
        let mut c = coordinator(RoomPhase::Lobby, 4);
        c.set_series_locked(true);
        c.upsert_spectator(6, "观众六", Some("dev-p2".into()), true);
        let outcome = c.execute_kick(1, KickTarget::Spectator(6), 700).unwrap();
        assert_eq!(
            outcome.linked,
            vec![LinkedEffect::PlayerLobbyExit {
                pid: 2,
                seat_released: false,
                cancelled_disconnect_wait: false,
            }]
        );
        assert_eq!(c.player(2).unwrap().presence, PlayerPresence::Reserved);
        assert!(c.is_banned("dev-p2"));
    }

    #[test]
    fn linked_disconnect_waiting_sessions_are_cancelled() {
        // 等待大厅：同设备玩家处于掉线等待 → 踢观众时取消其等待并直接结算。
        let mut c = coordinator(RoomPhase::Lobby, 4);
        c.upsert_spectator(6, "观众六", Some("dev-p2".into()), true);
        c.set_player_presence(2, PlayerPresence::DisconnectWaiting);
        let outcome = c.execute_kick(1, KickTarget::Spectator(6), 100).unwrap();
        assert_eq!(outcome.pending_removals, vec![2]);
        assert_eq!(
            outcome.linked,
            vec![LinkedEffect::PlayerLobbyExit {
                pid: 2,
                seat_released: true,
                cancelled_disconnect_wait: true,
            }]
        );
        assert!(c.player(2).is_none());

        // 对局中：同设备玩家处于掉线等待/投票 → 取消 pending 并立即按主动退出判负离房。
        let mut c = coordinator(RoomPhase::Playing, 4);
        c.upsert_spectator(6, "观众六", Some("dev-p2".into()), true);
        c.set_player_presence(2, PlayerPresence::DisconnectWaiting);
        let outcome = c.execute_kick(1, KickTarget::Spectator(6), 100).unwrap();
        assert_eq!(outcome.pending_removals, vec![2]);
        assert_eq!(
            outcome.linked,
            vec![LinkedEffect::PlayerMatchForfeit {
                pid: 2,
                cancelled_disconnect_wait: true,
            }]
        );
        // 保留原席位与积分，不进入新的掉线等待。
        let entry = c.player(2).unwrap();
        assert_eq!(entry.presence, PlayerPresence::Reserved);
        assert_eq!(entry.name, "玩家二");
        assert_eq!(outcome.evictions().len(), 1);
    }

    #[test]
    fn in_game_kick_only_spectator_and_forfeits_same_device_player() {
        let mut c = coordinator(RoomPhase::Playing, 4);
        c.upsert_spectator(6, "观众六", Some("dev-p2".into()), true);
        // 对局中观众掉线保留席位，可被踢并立即释放（R134）。
        c.set_spectator_online(5, false);
        let outcome = c.execute_kick(1, KickTarget::Spectator(5), 900).unwrap();
        assert!(outcome.banned);
        assert!(c.spectator(5).is_none());
        assert!(outcome.linked.is_empty()); // dev-s5 无其他身份
        assert!(c.is_banned("dev-s5"));

        // 踢同设备观众 → 在线玩家立即按主动退出判负离房并保留席位。
        let outcome = c.execute_kick(1, KickTarget::Spectator(6), 950).unwrap();
        assert_eq!(
            outcome.linked,
            vec![LinkedEffect::PlayerMatchForfeit {
                pid: 2,
                cancelled_disconnect_wait: false,
            }]
        );
        assert_eq!(c.player(2).unwrap().presence, PlayerPresence::Reserved);
        assert_eq!(c.player(3).unwrap().presence, PlayerPresence::Online);
        assert!(c.spectator(6).is_none());
        assert_eq!(outcome.pending_removals.len(), 0);
        let evicted = outcome.evictions();
        assert_eq!(evicted[0].pid, Some(2));
        assert_eq!(evicted[0].role, KickRole::Player);

        // 同设备掉线等待中的观众被联动时标出取消等待（观众 5 掉线 + 观众 7 在线同设备）。
        assert_eq!(
            c.execute_kick(1, KickTarget::Player(3), 100).unwrap_err(),
            KickError::PlayerNotKickableInGame
        );
        let mut c = coordinator(RoomPhase::Playing, 4);
        c.set_spectator_online(5, false);
        c.upsert_spectator(7, "观众七", Some("dev-s5".into()), true);
        let outcome = c.execute_kick(1, KickTarget::Spectator(7), 100).unwrap();
        assert_eq!(
            outcome.linked,
            vec![LinkedEffect::SpectatorReleased {
                sid: 5,
                cancelled_disconnect_wait: true
            }]
        );
        assert!(c.spectator(5).is_none());
        assert!(c.spectator(7).is_none());
        assert_eq!(c.spectator_slots_free(), 4);
    }

    #[test]
    fn kick_confirmation_lists_all_other_identities_including_offline_seats() {
        let mut c = coordinator(RoomPhase::Lobby, 4);
        // dev-z：在线玩家 4（掉线等待）、保留席位 5、withdrawn 6，以及观众 8（踢人目标）。
        c.upsert_player(
            4,
            "玩家四",
            Some("dev-z".into()),
            PlayerPresence::DisconnectWaiting,
        );
        c.upsert_player(5, "玩家五", Some("dev-z".into()), PlayerPresence::Reserved);
        c.upsert_player(6, "玩家六", Some("dev-z".into()), PlayerPresence::Withdrawn);
        c.upsert_spectator(8, "观众八", Some("dev-z".into()), true);

        let confirm = c.kick_confirmation(1, KickTarget::Spectator(8)).unwrap();
        let states: Vec<(KickRole, Option<u8>, SameDeviceRoleState)> = confirm
            .other_identities
            .iter()
            .map(|r| (r.role, r.pid, r.state))
            .collect();
        assert_eq!(
            states,
            vec![
                (
                    KickRole::Player,
                    Some(4),
                    SameDeviceRoleState::DisconnectWaiting
                ),
                (KickRole::Player, Some(5), SameDeviceRoleState::Reserved),
                (KickRole::Player, Some(6), SameDeviceRoleState::Withdrawn),
            ]
        );
        assert_eq!(confirm.other_identities[1].name, "玩家五");
        assert!(confirm.other_identities.iter().all(|r| r.sid.is_none()));

        let outcome = c.execute_kick(1, KickTarget::Spectator(8), 300).unwrap();
        // 仅活跃/等待会话联动；离线保留席位与 withdrawn 身份不自动释放（拉黑生效）。
        assert_eq!(outcome.linked.len(), 1);
        assert!(matches!(
            outcome.linked[0],
            LinkedEffect::PlayerLobbyExit { pid: 4, .. }
        ));
        assert!(c.player(4).is_none());
        assert_eq!(c.player(5).unwrap().presence, PlayerPresence::Reserved);
        assert_eq!(c.player(6).unwrap().presence, PlayerPresence::Withdrawn);
        assert_eq!(outcome.member_kicked().same_device_roles.len(), 3);

        // 重复踢同一离线保留席位身份：允许（仅补拉黑），席位仍保留。
        c.upsert_player(7, "玩家七", Some("dev-w".into()), PlayerPresence::Reserved);
        let repeat = c.execute_kick(1, KickTarget::Player(7), 400).unwrap();
        assert!(repeat.banned);
        assert!(repeat.seat_preserved);
        assert_eq!(c.player(7).unwrap().presence, PlayerPresence::Reserved);

        // 无 device_id 的目标：拉黑不生效、不联动。
        c.upsert_spectator(9, "本地观众", None, true);
        let outcome = c.execute_kick(1, KickTarget::Spectator(9), 500).unwrap();
        assert!(!outcome.banned);
        assert!(outcome.device_fp.is_none());
        assert_eq!(c.ban_count(), 2);
    }

    #[test]
    fn unban_rules_for_spectator_and_player() {
        // 等待大厅：观众解除后可立即再观战；玩家解除后可立即回原席且席位仍保留。
        let mut c = coordinator(RoomPhase::Lobby, 1);
        c.set_series_generation(1);
        c.execute_kick(1, KickTarget::Spectator(5), 10).unwrap();
        assert_eq!(c.unban(2, "dev-s5"), Err(KickError::NotHost));
        assert_eq!(c.unban(1, "dev-unknown"), Err(KickError::NotBanned));
        let out = c.unban(1, "dev-s5").unwrap();
        assert!(out.can_rejoin_now);
        assert_eq!(out.reason, None);
        assert!(!out.seat_reserved);
        assert_eq!(out.role, KickRole::Spectator);
        assert_eq!(out.sid, Some(5));
        assert_eq!(out.series_generation, 1);
        assert!(!out.new_series_since_ban);
        assert_eq!(out.spectator_slots_free, 1);
        assert!(!c.is_banned("dev-s5"));
        assert_eq!(c.unban(1, "dev-s5"), Err(KickError::NotBanned));
        let wire = out.to_member_unbanned(None);
        assert_eq!(wire.by, "host");
        assert!(wire.can_rejoin_now);
        assert_eq!(wire.preserved_pid, None);

        c.execute_kick(1, KickTarget::Player(2), 20).unwrap();
        let out = c.unban(1, "dev-p2").unwrap();
        assert!(out.can_rejoin_now);
        assert_eq!(out.reason, None);
        assert!(out.seat_reserved);
        assert_eq!(out.preserved_pid, Some(2));
        let wire = out.to_member_unbanned(Some(7));
        assert_eq!(wire.preserved_pid, Some(2));
        assert_eq!(wire.preserved_series_score, Some(7));
        assert_eq!(wire.series_generation, Some(1));

        // 对局中席满：解除观众拉黑但 can_rejoin_now=false, reason="spectator_full"。
        let mut c = coordinator(RoomPhase::Playing, 1);
        c.execute_kick(1, KickTarget::Spectator(5), 30).unwrap();
        c.upsert_spectator(6, "观众六", Some("dev-s6".into()), true);
        let out = c.unban(1, "dev-s5").unwrap();
        assert!(!out.can_rejoin_now);
        assert_eq!(out.reason, Some(UnbanBlockReason::SpectatorFull));
        assert_eq!(out.spectator_slots_free, 0);
        assert_eq!(
            serde_json::to_value(out.to_member_unbanned(None)).unwrap()["reason"],
            "spectator_full"
        );
        assert!(!c.is_banned("dev-s5"));

        // 对局中关闭中途观战：解除观众拉黑须等本局结束回大厅。
        let mut c = coordinator(RoomPhase::Playing, 4);
        c.set_allow_midgame_spectate(false);
        c.execute_kick(1, KickTarget::Spectator(5), 40).unwrap();
        let out = c.unban(1, "dev-s5").unwrap();
        assert!(!out.can_rejoin_now);
        assert_eq!(out.reason, Some(UnbanBlockReason::MidgameSpectateDisabled));
        assert_eq!(out.spectator_slots_free, 4);

        // 对局中解除玩家拉黑：须等本局结束回等待大厅；席位仍保留。
        let mut c = coordinator(RoomPhase::Lobby, 4);
        c.set_series_generation(3);
        c.execute_kick(1, KickTarget::Player(2), 50).unwrap();
        c.set_phase(RoomPhase::Playing);
        c.set_series_generation(4);
        let out = c.unban(1, "dev-p2").unwrap();
        assert!(!out.can_rejoin_now);
        assert_eq!(out.reason, Some(UnbanBlockReason::RoundInProgress));
        assert!(out.seat_reserved);
        assert_eq!(out.preserved_pid, Some(2));
        assert_eq!(out.series_generation, 4);
        assert!(out.new_series_since_ban);
        assert_eq!(
            serde_json::to_value(out.to_member_unbanned(Some(0))).unwrap()["preserved_series_score"],
            0
        );
    }
}
