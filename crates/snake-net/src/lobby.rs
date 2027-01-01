//! 等待大厅状态机（纯内存、确定性时间注入、无网络 IO）。
//!
//! 对应方案 v6.4 的 §6.1 / §10.2 / R158 / R159 / R167–R168 / R171 / R176–R179。
//! 所有时间点由调用方以毫秒时间戳传入，状态机本身不读系统时钟，便于测试与回放。
//!
//! 边界：本模块只覆盖等待大厅阶段；对局内输入校验、掉线投票、系列赛计分、
//! 邀请票据/PSK/PoP 验签、踢人拉黑与聊天限流将在后续 P2 模块实现。

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// 基础类型
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomPhase {
    Lobby,
    Playing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerKind {
    Human,
    Ai,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatStatus {
    /// 在座：在线或掉线等待重连中。
    Active,
    /// 保留席位：主动退出/被踢/掉线超时后仍占玩家名额。
    Reserved,
    /// 系列赛中已退出（仍占玩家名额、保留积分但不具冠军资格）。
    Withdrawn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiDifficulty {
    Easy,
    Normal,
    Hard,
}

impl AiDifficulty {
    pub const fn as_str(self) -> &'static str {
        match self {
            AiDifficulty::Easy => "easy",
            AiDifficulty::Normal => "normal",
            AiDifficulty::Hard => "hard",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomKind {
    Multiplayer,
    HumanVsAi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartSource {
    HostManual,
    AutoCountdown,
    HostInstantStart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoStartCancelReason {
    HostCancelled,
    HostMenuOpened,
    HostConfirmDialogCancelled,
    MemberJoined,
    MemberSwitched,
    AiRosterChanged,
    RosterChanged,
    PlayerDisconnected,
    SpectatorChanged,
    SeatReleased,
    StartRequirementsUnmet,
}

/// 倒计时冻结暂停原因（`auto_start_paused.reason`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoStartPauseReason {
    /// 倒计时期间房主掉线：冻结等待房主重连（R188，v6.3 Q4 A）。
    HostDisconnected,
    /// 倒计时期间房主打开“立即开始”二次确认弹窗（R202，v6.4 Q2 C）。
    HostConfirmDialog,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomConfig {
    pub max_players: u8,
    pub max_spectators: u8,
    pub allow_ai_backfill: bool,
    pub allow_midgame_spectate: bool,
    pub auto_start_on_ready: bool,
    pub allow_chat: bool,
    pub lobby_channel: bool,
}

impl Default for RoomConfig {
    fn default() -> Self {
        Self {
            max_players: 4,
            max_spectators: 6,
            allow_ai_backfill: true,
            allow_midgame_spectate: true,
            auto_start_on_ready: false,
            allow_chat: true,
            lobby_channel: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ConfigError {
    MaxPlayersOutOfRange,
    MaxSpectatorsOutOfRange,
}

impl RoomConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !(2..=8).contains(&self.max_players) {
            return Err(ConfigError::MaxPlayersOutOfRange);
        }
        if self.max_spectators > 8 {
            return Err(ConfigError::MaxSpectatorsOutOfRange);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerSlot {
    pub pid: u8,
    pub name: String,
    pub join_seq: u32,
    pub kind: PlayerKind,
    pub is_host: bool,
    pub ai_difficulty: Option<AiDifficulty>,
    /// AI 的序号（同一难度独立编号，系列赛内 withdrawn 记录保留原序号）。
    pub ai_seq: Option<u8>,
    pub seat: SeatStatus,
    pub online: bool,
    pub ready: bool,
    pub device_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpectatorSlot {
    pub sid: u32,
    pub name: String,
    pub join_seq: u32,
    pub device_id: Option<String>,
    /// 观战席在线状态：掉线等待重连期间保留原 sid 与席位，online=false。
    pub online: bool,
}

/// 系列赛内被移除 AI 的记录（用于同难度同序号恢复；新系列赛/独立对局清空）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WithdrawnAi {
    pub pid: u8,
    pub name: String,
    pub ai_difficulty: AiDifficulty,
    pub ai_seq: u8,
    pub join_seq: u32,
}

/// 强制释放后保留在积分榜/摘要中的记录（不再占席位、不在成员列表显示）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingRecord {
    pub pid: u8,
    pub name: String,
    pub withdrawn: bool,
    pub force_released: bool,
}

/// 倒计时冻结态：暂停瞬间的剩余毫秒数与原因；恢复后 `start_at_ms = now_ms + remaining_ms`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CountdownPause {
    pub reason: AutoStartPauseReason,
    pub remaining_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Countdown {
    pub start_at_ms: u64,
    /// 冻结暂停态（`None` 表示正常走表）；暂停期间 `tick` 不推进也不到点。
    #[serde(default)]
    pub paused: Option<CountdownPause>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartPlayer {
    pub pid: u8,
    pub name: String,
    pub kind: PlayerKind,
    pub ai_difficulty: Option<AiDifficulty>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartMatchInfo {
    pub match_id: String,
    pub round_no: u32,
    pub room_kind: RoomKind,
    pub started_by: StartSource,
    pub players: Vec<StartPlayer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LobbyEvent {
    AutoStartCountdown { seconds: u8, start_at_ms: u64 },
    AutoStartCancelled { reason: AutoStartCancelReason },
    AutoStartPaused { reason: AutoStartPauseReason, remaining_ms: u64 },
    AutoStartResumed { remaining_ms: u64 },
    StartMatch { info: StartMatchInfo },
    MemberJoined { pid: u8, name: String },
    MembersUpdated,
    SpectatorJoined { sid: u32, name: String },
    SpectatorLeft { sid: u32, name: String },
    MemberSwitched { sid: u32, new_pid: u8, name: String },
    SeatReleased { target_pid: u8, remaining_players: usize, seats_free: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum LobbyError {
    InvalidConfig { detail: String },
    NotHost,
    NotInLobby,
    RoomFull,
    SeriesLocked,
    AiDisabledByHost,
    NotAi,
    AiLimitReached,
    SpectateDisabled,
    RoleAlreadyActive,
    RoleNotSpectator,
    SeatNotReleasable { reason: String },
    SameDeviceAckRequired,
    NotInCountdown,
    /// 房主掉线冻结倒计时期间拒绝新玩家加入、角色切换与观众加入/重新观战（R201，`host_unavailable`）。
    HostUnavailable,
    StartRequirementsUnmet { reason: String, unready_pids: Vec<u8>, need_more_players: u8 },
    HostCannotReady,
    PlayerNotFound,
    SpectatorNotFound,
    PlayerNotOnline,
    SpectatorNotOnline,
}

// ---------------------------------------------------------------------------
// Lobby
// ---------------------------------------------------------------------------

pub const HOST_PID: u8 = 1;
pub const MAX_AI: usize = 3;
pub const AUTO_START_SECONDS: u8 = 3;

#[derive(Debug, Clone)]
pub struct Lobby {
    pub room_id: String,
    pub config: RoomConfig,
    pub phase: RoomPhase,
    pub players: Vec<PlayerSlot>,
    pub spectators: Vec<SpectatorSlot>,
    pub withdrawn_ai: Vec<WithdrawnAi>,
    pub standings: Vec<StandingRecord>,
    /// 系列赛进行中（首局开始后到 series_complete=true 为 true）；锁定期间拒绝新玩家加入。
    pub series_locked: bool,
    /// 当前是否处于有一个进行中的系列赛（决定 withdrawn AI 记录是否保留）。
    pub series_active: bool,
    pub countdown: Option<Countdown>,
    pub match_counter: u32,
    pub round_no: u32,
    pub next_pid: u8,
    pub next_sid: u32,
    pub next_join_seq: u32,
}

impl Lobby {
    pub fn new(
        config: RoomConfig,
        room_id: impl Into<String>,
        host_name: impl Into<String>,
        host_device_id: Option<String>,
    ) -> Result<Self, LobbyError> {
        config.validate().map_err(|e| LobbyError::InvalidConfig {
            detail: format!("{e:?}"),
        })?;
        let host_name = host_name.into();
        let host = PlayerSlot {
            pid: HOST_PID,
            name: host_name,
            join_seq: 1,
            kind: PlayerKind::Human,
            is_host: true,
            ai_difficulty: None,
            ai_seq: None,
            seat: SeatStatus::Active,
            online: true,
            ready: true,
            device_id: host_device_id,
        };
        Ok(Self {
            room_id: room_id.into(),
            config,
            phase: RoomPhase::Lobby,
            players: vec![host],
            spectators: Vec::new(),
            withdrawn_ai: Vec::new(),
            standings: Vec::new(),
            series_locked: false,
            series_active: false,
            countdown: None,
            match_counter: 0,
            round_no: 0,
            next_pid: 2,
            next_sid: 1,
            next_join_seq: 2,
        })
    }

    pub fn host(&self) -> &PlayerSlot {
        &self.players[0]
    }

    pub fn seats_used(&self) -> usize {
        self.players.len()
    }

    pub fn seats_free(&self) -> u8 {
        self.config.max_players.saturating_sub(self.players.len() as u8)
    }

    pub fn active_ai_count(&self) -> usize {
        self.players
            .iter()
            .filter(|p| p.kind == PlayerKind::Ai && p.seat == SeatStatus::Active)
            .count()
    }

    pub fn has_non_host_human(&self) -> bool {
        self.players
            .iter()
            .any(|p| !p.is_host && p.kind == PlayerKind::Human)
    }

    /// 在线且可操作的真人数（Active + online）。
    pub fn online_human_count(&self) -> usize {
        self.players
            .iter()
            .filter(|p| p.kind == PlayerKind::Human && p.seat == SeatStatus::Active && p.online)
            .count()
    }

    /// 开局门禁（R158 + R159 + R167）：
    /// ① 在线可操作真人 + 在座 AI ≥ 2 且至少 1 名真人；
    /// ② 除房主外全部持有玩家席位的人类玩家（含掉线等待/保留/已退出）均已回大厅并 ready。
    pub fn start_gate(&self) -> Result<(), LobbyError> {
        let online_humans = self.online_human_count();
        let ais = self.active_ai_count();
        let total = online_humans + ais;
        let unready_pids: Vec<u8> = self
            .players
            .iter()
            .filter(|p| {
                !p.is_host
                    && p.kind == PlayerKind::Human
                    && !(p.seat == SeatStatus::Active && p.online && p.ready)
            })
            .map(|p| p.pid)
            .collect();
        if total < 2 || online_humans < 1 {
            return Err(LobbyError::StartRequirementsUnmet {
                reason: "至少还需 1 名在线玩家或 AI".to_owned(),
                unready_pids,
                need_more_players: 2u8.saturating_sub(total as u8),
            });
        }
        if !unready_pids.is_empty() {
            return Err(LobbyError::StartRequirementsUnmet {
                reason: "有玩家未回到等待大厅或未点就绪".to_owned(),
                unready_pids,
                need_more_players: 0,
            });
        }
        Ok(())
    }

    fn unused_name(&self, base: &str) -> String {
        let taken = |candidate: &str| {
            self.players.iter().any(|p| p.name == candidate)
                || self.spectators.iter().any(|s| s.name == candidate)
        };
        if !taken(base) {
            return base.to_owned();
        }
        let mut n = 2u32;
        loop {
            let c = format!("{base}#{n}");
            if !taken(&c) {
                return c;
            }
            n += 1;
        }
    }

    fn alloc_pid(&mut self) -> u8 {
        loop {
            let pid = self.next_pid;
            self.next_pid = self.next_pid.wrapping_add(1).max(2);
            let used =
                self.players.iter().any(|p| p.pid == pid) || self.withdrawn_ai.iter().any(|a| a.pid == pid);
            if !used && pid != HOST_PID {
                return pid;
            }
        }
    }

    fn alloc_join_seq(&mut self) -> u32 {
        let seq = self.next_join_seq;
        self.next_join_seq += 1;
        seq
    }

    fn maybe_arm_countdown(&mut self, events: &mut Vec<LobbyEvent>, now_ms: u64) {
        if self.phase != RoomPhase::Lobby
            || !self.config.auto_start_on_ready
            || !self.has_non_host_human()
            || !self.host().online
            || self.countdown.is_some()
        {
            return;
        }
        if self.start_gate().is_ok() {
            let start_at_ms = now_ms.saturating_add((AUTO_START_SECONDS as u64) * 1000);
            self.countdown = Some(Countdown {
                start_at_ms,
                paused: None,
            });
            events.push(LobbyEvent::AutoStartCountdown {
                seconds: AUTO_START_SECONDS,
                start_at_ms,
            });
        }
    }

    /// 倒计时期间发生名单/状态变化：若正在倒计时先取消并广播原因，再按新名单重算是否重新倒计时。
    fn cancel_countdown_and_reevaluate(
        &mut self,
        reason: AutoStartCancelReason,
        events: &mut Vec<LobbyEvent>,
        now_ms: u64,
    ) {
        if self.countdown.take().is_some() {
            events.push(LobbyEvent::AutoStartCancelled { reason });
        }
        self.maybe_arm_countdown(events, now_ms);
    }

    // -----------------------------------------------------------------------
    // 入房、离房、重连
    // -----------------------------------------------------------------------

    /// 新人类玩家入房（PSK/票据/PoP 校验由上层在调用前完成）。
    pub fn join_human(
        &mut self,
        name: &str,
        device_id: Option<String>,
        now_ms: u64,
    ) -> Result<(u8, Vec<LobbyEvent>), LobbyError> {
        if self.phase != RoomPhase::Lobby {
            return Err(LobbyError::NotInLobby);
        }
        if self.host_frozen() {
            return Err(LobbyError::HostUnavailable);
        }
        if self.series_locked {
            return Err(LobbyError::SeriesLocked);
        }
        if let Some(dev) = device_id.as_deref() {
            if self
                .players
                .iter()
                .any(|p| p.kind == PlayerKind::Human && p.device_id.as_deref() == Some(dev))
            {
                return Err(LobbyError::RoleAlreadyActive);
            }
        }
        if self.players.len() >= self.config.max_players as usize {
            return Err(LobbyError::RoomFull);
        }
        let unique = self.unused_name(name);
        let pid = self.alloc_pid();
        let join_seq = self.alloc_join_seq();
        self.players.push(PlayerSlot {
            pid,
            name: unique.clone(),
            join_seq,
            kind: PlayerKind::Human,
            is_host: false,
            ai_difficulty: None,
            ai_seq: None,
            seat: SeatStatus::Active,
            online: true,
            ready: false,
            device_id,
        });
        let mut events = vec![
            LobbyEvent::MemberJoined {
                pid,
                name: unique,
            },
            LobbyEvent::MembersUpdated,
        ];
        self.cancel_countdown_and_reevaluate(
            AutoStartCancelReason::MemberJoined,
            &mut events,
            now_ms,
        );
        Ok((pid, events))
    }

    /// 新观众入房。
    pub fn join_spectator(
        &mut self,
        name: &str,
        device_id: Option<String>,
        now_ms: u64,
    ) -> Result<(u32, Vec<LobbyEvent>), LobbyError> {
        if self.host_frozen() {
            return Err(LobbyError::HostUnavailable);
        }
        if self.phase == RoomPhase::Playing && !self.config.allow_midgame_spectate {
            return Err(LobbyError::SpectateDisabled);
        }
        if let Some(dev) = device_id.as_deref() {
            if self.spectators.iter().any(|s| s.device_id.as_deref() == Some(dev)) {
                return Err(LobbyError::RoleAlreadyActive);
            }
        }
        if self.spectators.len() >= self.config.max_spectators as usize {
            return Err(LobbyError::RoomFull);
        }
        let unique = self.unused_name(name);
        let sid = self.next_sid;
        self.next_sid += 1;
        let join_seq = self.alloc_join_seq();
        self.spectators.push(SpectatorSlot {
            sid,
            name: unique.clone(),
            join_seq,
            device_id,
            online: true,
        });
        let mut events = vec![
            LobbyEvent::SpectatorJoined {
                sid,
                name: unique,
            },
            LobbyEvent::MembersUpdated,
        ];
        self.cancel_countdown_and_reevaluate(
            AutoStartCancelReason::SpectatorChanged,
            &mut events,
            now_ms,
        );
        Ok((sid, events))
    }

    /// 观众离开（主动退出/被踢/掉线超时等，由上层按具体原因调用）。
    pub fn leave_spectator(&mut self, sid: u32, now_ms: u64) -> Result<Vec<LobbyEvent>, LobbyError> {
        let idx = self
            .spectators
            .iter()
            .position(|s| s.sid == sid)
            .ok_or(LobbyError::SpectatorNotFound)?;
        let s = self.spectators.remove(idx);
        let mut events = vec![
            LobbyEvent::SpectatorLeft {
                sid: s.sid,
                name: s.name,
            },
            LobbyEvent::MembersUpdated,
        ];
        self.cancel_countdown_and_reevaluate(
            AutoStartCancelReason::SpectatorChanged,
            &mut events,
            now_ms,
        );
        Ok(events)
    }

    /// 观众掉线（网络断开，保留原观战席位等待重连；倒计时期间取消并重排）。
    pub fn spectator_disconnected(
        &mut self,
        sid: u32,
        now_ms: u64,
    ) -> Result<Vec<LobbyEvent>, LobbyError> {
        if self.host_frozen() {
            return Err(LobbyError::HostUnavailable);
        }
        let idx = self
            .spectators
            .iter()
            .position(|s| s.sid == sid)
            .ok_or(LobbyError::SpectatorNotFound)?;
        if !self.spectators[idx].online {
            return Err(LobbyError::SpectatorNotOnline);
        }
        self.spectators[idx].online = false;
        let mut events = Vec::new();
        self.cancel_countdown_and_reevaluate(
            AutoStartCancelReason::SpectatorChanged,
            &mut events,
            now_ms,
        );
        Ok(events)
    }

    /// 观众重连：恢复原观战席在线状态（原 sid 与昵称不变）。
    pub fn spectator_reconnected(
        &mut self,
        sid: u32,
        now_ms: u64,
    ) -> Result<Vec<LobbyEvent>, LobbyError> {
        if self.host_frozen() {
            return Err(LobbyError::HostUnavailable);
        }
        let idx = self
            .spectators
            .iter()
            .position(|s| s.sid == sid)
            .ok_or(LobbyError::SpectatorNotFound)?;
        self.spectators[idx].online = true;
        let mut events = Vec::new();
        self.maybe_arm_countdown(&mut events, now_ms);
        Ok(events)
    }

    /// 玩家掉线（网络断开，保留原席位、原 ready 值等待重连）。
    /// 倒计时期间任一真人掉线立即取消倒计时（`player_disconnected`）。
    pub fn player_disconnected(
        &mut self,
        pid: u8,
        now_ms: u64,
    ) -> Result<Vec<LobbyEvent>, LobbyError> {
        let p = self
            .players
            .iter_mut()
            .find(|p| p.pid == pid)
            .ok_or(LobbyError::PlayerNotFound)?;
        if !p.online {
            return Err(LobbyError::PlayerNotOnline);
        }
        p.online = false;
        // R188（v6.3 Q4 A）：3 秒倒计时期间房主掉线 → 冻结剩余秒数并广播 auto_start_paused(host_disconnected)，
        // 不取消倒计时；房主重连后从剩余毫秒数继续（房主掉线超时由上层按既有规则处理）。
        if pid == HOST_PID {
            let mut events = Vec::new();
            if let Some(c) = self.countdown.as_mut() {
                match c.paused {
                    None => {
                        let remaining_ms = c.start_at_ms.saturating_sub(now_ms);
                        c.paused = Some(CountdownPause {
                            reason: AutoStartPauseReason::HostDisconnected,
                            remaining_ms,
                        });
                        events.push(LobbyEvent::AutoStartPaused {
                            reason: AutoStartPauseReason::HostDisconnected,
                            remaining_ms,
                        });
                    }
                    Some(pause) if pause.reason != AutoStartPauseReason::HostDisconnected => {
                        // 确认弹窗暂停期间房主又掉线：转为房主掉线冻结（保持已冻结的剩余毫秒数）。
                        let remaining_ms = pause.remaining_ms;
                        c.paused = Some(CountdownPause {
                            reason: AutoStartPauseReason::HostDisconnected,
                            remaining_ms,
                        });
                        events.push(LobbyEvent::AutoStartPaused {
                            reason: AutoStartPauseReason::HostDisconnected,
                            remaining_ms,
                        });
                    }
                    Some(_) => {}
                }
            }
            return Ok(events);
        }
        let mut events = Vec::new();
        self.cancel_countdown_and_reevaluate(
            AutoStartCancelReason::PlayerDisconnected,
            &mut events,
            now_ms,
        );
        Ok(events)
    }

    /// 玩家重连：网络掉线恢复时保留原 `ready`；从保留席位/已退出回来时恢复原席但需重新 ready。
    /// 房主在倒计时冻结期内重连：从冻结的剩余毫秒数继续倒计时并广播 `auto_start_resumed(remaining_ms)`。
    pub fn player_reconnected(&mut self, pid: u8, now_ms: u64) -> Result<Vec<LobbyEvent>, LobbyError> {
        let p = self
            .players
            .iter_mut()
            .find(|p| p.pid == pid)
            .ok_or(LobbyError::PlayerNotFound)?;
        p.online = true;
        if p.seat != SeatStatus::Active {
            p.seat = SeatStatus::Active;
            p.ready = false;
        }
        let mut events = Vec::new();
        if pid == HOST_PID
            && let Some(c) = self.countdown.as_mut()
            && let Some(pause) = c.paused
            && pause.reason == AutoStartPauseReason::HostDisconnected
        {
            let remaining_ms = pause.remaining_ms;
            c.paused = None;
            c.start_at_ms = now_ms.saturating_add(remaining_ms);
            events.push(LobbyEvent::AutoStartResumed { remaining_ms });
        }
        self.maybe_arm_countdown(&mut events, now_ms);
        Ok(events)
    }

    /// 玩家退出/判负后转为保留席位（系列赛进行中则记 withdrawn），仍占玩家名额。
    pub fn withdraw_player(&mut self, pid: u8, now_ms: u64) -> Result<Vec<LobbyEvent>, LobbyError> {
        let series_active = self.series_active;
        let p = self
            .players
            .iter_mut()
            .find(|p| p.pid == pid)
            .ok_or(LobbyError::PlayerNotFound)?;
        if p.is_host {
            return Err(LobbyError::NotHost);
        }
        p.online = false;
        p.ready = false;
        p.seat = if series_active {
            SeatStatus::Withdrawn
        } else {
            SeatStatus::Reserved
        };
        let mut events = vec![LobbyEvent::MembersUpdated];
        self.cancel_countdown_and_reevaluate(
            AutoStartCancelReason::RosterChanged,
            &mut events,
            now_ms,
        );
        Ok(events)
    }

    // -----------------------------------------------------------------------
    // 就绪与开始
    // -----------------------------------------------------------------------

    pub fn set_ready(
        &mut self,
        pid: u8,
        ready: bool,
        now_ms: u64,
    ) -> Result<Vec<LobbyEvent>, LobbyError> {
        if self.phase != RoomPhase::Lobby {
            return Err(LobbyError::NotInLobby);
        }
        let p = self
            .players
            .iter_mut()
            .find(|p| p.pid == pid)
            .ok_or(LobbyError::PlayerNotFound)?;
        if p.is_host {
            return Err(LobbyError::HostCannotReady);
        }
        if p.kind != PlayerKind::Human || p.seat != SeatStatus::Active || !p.online {
            return Err(LobbyError::PlayerNotOnline);
        }
        p.ready = ready;
        let mut events = vec![LobbyEvent::MembersUpdated];
        self.cancel_countdown_and_reevaluate(
            AutoStartCancelReason::RosterChanged,
            &mut events,
            now_ms,
        );
        Ok(events)
    }

    fn begin_match(&mut self, started_by: StartSource) -> StartMatchInfo {
        self.phase = RoomPhase::Playing;
        self.countdown = None;
        self.match_counter += 1;
        self.round_no += 1;
        let humans = self.online_human_count();
        let room_kind = if humans >= 2 {
            RoomKind::Multiplayer
        } else {
            RoomKind::HumanVsAi
        };
        let players = self
            .players
            .iter()
            .filter(|p| p.seat == SeatStatus::Active)
            .map(|p| StartPlayer {
                pid: p.pid,
                name: p.name.clone(),
                kind: p.kind,
                ai_difficulty: p.ai_difficulty,
            })
            .collect();
        StartMatchInfo {
            match_id: format!("{}-m{}", self.room_id, self.match_counter),
            round_no: self.round_no,
            room_kind,
            started_by,
            players,
        }
    }

    /// 当前倒计时是否处于冻结暂停态（`auto_start_paused`）。
    pub fn countdown_paused(&self) -> bool {
        self.countdown
            .as_ref()
            .is_some_and(|c| c.paused.is_some())
    }

    /// 是否处于“房主掉线冻结倒计时”期间（R201：拒绝新玩家加入、角色切换与观众加入/重新观战，返回 `host_unavailable`）。
    pub fn host_frozen(&self) -> bool {
        self.countdown
            .as_ref()
            .and_then(|c| c.paused)
            .is_some_and(|p| p.reason == AutoStartPauseReason::HostDisconnected)
    }

    /// 冻结暂停时的剩余毫秒数与原因。
    pub fn countdown_pause(&self) -> Option<CountdownPause> {
        self.countdown.as_ref().and_then(|c| c.paused)
    }

    /// 房主在倒计时期间打开“立即开始”二次确认弹窗（R202）：暂停倒计时并返回
    /// `AutoStartPaused { reason: HostConfirmDialog, remaining_ms }`；已有暂停态时幂等返回空。
    pub fn host_open_confirm_dialog(
        &mut self,
        actor_pid: u8,
        now_ms: u64,
    ) -> Result<Vec<LobbyEvent>, LobbyError> {
        if actor_pid != HOST_PID {
            return Err(LobbyError::NotHost);
        }
        if self.phase != RoomPhase::Lobby {
            return Err(LobbyError::NotInLobby);
        }
        let Some(c) = self.countdown.as_mut() else {
            return Err(LobbyError::NotInCountdown);
        };
        if c.paused.is_some() {
            return Ok(Vec::new());
        }
        let remaining_ms = c.start_at_ms.saturating_sub(now_ms);
        c.paused = Some(CountdownPause {
            reason: AutoStartPauseReason::HostConfirmDialog,
            remaining_ms,
        });
        Ok(vec![LobbyEvent::AutoStartPaused {
            reason: AutoStartPauseReason::HostConfirmDialog,
            remaining_ms,
        }])
    }

    /// 房主关闭/取消“立即开始”二次确认弹窗（R202）：从剩余毫秒数继续倒计时并返回
    /// `AutoStartResumed { remaining_ms }`；未处于确认弹窗暂停时幂等返回空。
    pub fn host_close_confirm_dialog(
        &mut self,
        actor_pid: u8,
        now_ms: u64,
    ) -> Result<Vec<LobbyEvent>, LobbyError> {
        if actor_pid != HOST_PID {
            return Err(LobbyError::NotHost);
        }
        if self.phase != RoomPhase::Lobby {
            return Err(LobbyError::NotInLobby);
        }
        let Some(c) = self.countdown.as_mut() else {
            return Err(LobbyError::NotInCountdown);
        };
        let Some(pause) = c.paused else {
            return Ok(Vec::new());
        };
        if pause.reason != AutoStartPauseReason::HostConfirmDialog {
            // 房主掉线冻结只能由房主重连恢复（player_reconnected）。
            return Ok(Vec::new());
        }
        let remaining_ms = pause.remaining_ms;
        c.paused = None;
        c.start_at_ms = now_ms.saturating_add(remaining_ms);
        Ok(vec![LobbyEvent::AutoStartResumed { remaining_ms }])
    }

    /// 房主手动开始。门禁不满足返回 `StartRequirementsUnmet`。
    pub fn start_manual(&mut self, actor_pid: u8, now_ms: u64) -> Result<Vec<LobbyEvent>, LobbyError> {
        let _ = now_ms;
        if actor_pid != HOST_PID {
            return Err(LobbyError::NotHost);
        }
        if self.phase != RoomPhase::Lobby {
            return Err(LobbyError::NotInLobby);
        }
        self.start_gate()?;
        self.countdown = None;
        let info = self.begin_match(StartSource::HostManual);
        Ok(vec![LobbyEvent::StartMatch { info }])
    }

    /// 倒计时期间房主“立即开始”（二次确认后调用，跳过剩余等待）。
    pub fn auto_start_skip(&mut self, actor_pid: u8) -> Result<Vec<LobbyEvent>, LobbyError> {
        if actor_pid != HOST_PID {
            return Err(LobbyError::NotHost);
        }
        if self.phase != RoomPhase::Lobby {
            return Err(LobbyError::NotInLobby);
        }
        if self.countdown.is_none() {
            return Err(LobbyError::NotInCountdown);
        }
        self.start_gate()?;
        let info = self.begin_match(StartSource::HostInstantStart);
        Ok(vec![LobbyEvent::StartMatch { info }])
    }

    /// 房主取消当前倒计时（按钮“取消”或打开邀请/更多菜单）。
    pub fn cancel_countdown(
        &mut self,
        actor_pid: u8,
        reason: AutoStartCancelReason,
        now_ms: u64,
    ) -> Result<Vec<LobbyEvent>, LobbyError> {
        let _ = now_ms;
        if actor_pid != HOST_PID {
            return Err(LobbyError::NotHost);
        }
        if self.countdown.is_none() {
            return Err(LobbyError::NotInCountdown);
        }
        self.countdown = None;
        Ok(vec![LobbyEvent::AutoStartCancelled { reason }])
    }

    /// 推进时间：到点且门禁仍满足则自动开始，否则取消倒计时。
    pub fn tick(&mut self, now_ms: u64) -> Vec<LobbyEvent> {
        // 冻结暂停期间不倒点、不开始，等待恢复（房主重连或关闭确认弹窗）。
        if self.countdown_paused() {
            return Vec::new();
        }
        let due = self
            .countdown
            .as_ref()
            .is_some_and(|c| now_ms >= c.start_at_ms);
        if !due {
            return Vec::new();
        }
        self.countdown = None;
        if self.phase != RoomPhase::Lobby {
            return Vec::new();
        }
        match self.start_gate() {
            Ok(()) => {
                let info = self.begin_match(StartSource::AutoCountdown);
                vec![LobbyEvent::StartMatch { info }]
            }
            Err(_) => vec![LobbyEvent::AutoStartCancelled {
                reason: AutoStartCancelReason::StartRequirementsUnmet,
            }],
        }
    }

    /// 结算后回到等待大厅：分数/存活清零由上层负责，这里重置就绪与倒计时。
    pub fn return_to_lobby(&mut self) {
        self.phase = RoomPhase::Lobby;
        self.countdown = None;
        for p in &mut self.players {
            if p.kind == PlayerKind::Ai {
                p.ready = true;
            } else if !p.is_host {
                p.ready = false;
            }
        }
    }

    // -----------------------------------------------------------------------
    // AI 补位
    // -----------------------------------------------------------------------

    fn find_restorable_ai(&self, difficulty: AiDifficulty) -> Option<WithdrawnAi> {
        self.withdrawn_ai
            .iter()
            .filter(|a| a.ai_difficulty == difficulty)
            .min_by_key(|a| a.ai_seq)
            .cloned()
    }

    fn create_new_ai(&mut self, difficulty: AiDifficulty) -> Result<u8, LobbyError> {
        if self.active_ai_count() >= MAX_AI {
            return Err(LobbyError::AiLimitReached);
        }
        if self.players.len() >= self.config.max_players as usize {
            return Err(LobbyError::RoomFull);
        }
        let diff_prefix = difficulty.as_str();
        let mut seq = 1u8;
        loop {
            let taken_active = self.players.iter().any(|p| {
                p.kind == PlayerKind::Ai && p.ai_difficulty == Some(difficulty) && p.ai_seq == Some(seq)
            });
            let taken_withdrawn = self
                .withdrawn_ai
                .iter()
                .any(|a| a.ai_difficulty == difficulty && a.ai_seq == seq);
            if !taken_active && !taken_withdrawn {
                break;
            }
            seq = seq.checked_add(1).ok_or(LobbyError::AiLimitReached)?;
        }
        let pid = self.alloc_pid();
        let join_seq = self.alloc_join_seq();
        let name = format!("AI-{diff_prefix}-{seq}");
        self.players.push(PlayerSlot {
            pid,
            name,
            join_seq,
            kind: PlayerKind::Ai,
            is_host: false,
            ai_difficulty: Some(difficulty),
            ai_seq: Some(seq),
            seat: SeatStatus::Active,
            online: true,
            ready: true,
            device_id: None,
        });
        Ok(pid)
    }

    /// 房主添加一个 AI（同难度同序号有 withdrawn 记录且当前系列赛进行中时恢复原 pid）。
    pub fn add_ai(
        &mut self,
        actor_pid: u8,
        difficulty: AiDifficulty,
        now_ms: u64,
    ) -> Result<(u8, Vec<LobbyEvent>), LobbyError> {
        if actor_pid != HOST_PID {
            return Err(LobbyError::NotHost);
        }
        if self.phase != RoomPhase::Lobby {
            return Err(LobbyError::NotInLobby);
        }
        if !self.config.allow_ai_backfill {
            return Err(LobbyError::AiDisabledByHost);
        }
        if self.active_ai_count() >= MAX_AI {
            return Err(LobbyError::AiLimitReached);
        }
        if self.players.len() >= self.config.max_players as usize {
            return Err(LobbyError::RoomFull);
        }
        let pid = self.insert_ai(difficulty)?;
        let mut events = vec![LobbyEvent::MembersUpdated];
        self.cancel_countdown_and_reevaluate(
            AutoStartCancelReason::AiRosterChanged,
            &mut events,
            now_ms,
        );
        Ok((pid, events))
    }

    /// 插入一个 AI 席位（优先恢复当前系列赛内同难度同序号的 withdrawn AI，否则新建）；
    /// 调用方需先完成权限/阶段/补位开关/上限校验。
    fn insert_ai(&mut self, difficulty: AiDifficulty) -> Result<u8, LobbyError> {
        if let Some(restored) = self.find_restorable_ai(difficulty) {
            self.withdrawn_ai.retain(|a| a.pid != restored.pid);
            self.players.push(PlayerSlot {
                pid: restored.pid,
                name: restored.name,
                join_seq: restored.join_seq,
                kind: PlayerKind::Ai,
                is_host: false,
                ai_difficulty: Some(restored.ai_difficulty),
                ai_seq: Some(restored.ai_seq),
                seat: SeatStatus::Active,
                online: true,
                ready: true,
                device_id: None,
            });
            Ok(restored.pid)
        } else {
            self.create_new_ai(difficulty)
        }
    }

    /// 房主一次添加 1~3 个 AI（`ai_add`，v5.3 Q1 A/Q2 A/Q3 A/Q6 A）：先整体校验（房主、等待大厅、
    /// 允许 AI 补位、新增后 AI 总数 ≤3、新增后玩家座位数 ≤ `max_players`），任一条件不满足则不改状态；
    /// 全部通过后逐个分配 pid 并只产生一次 `MembersUpdated` 与一次倒计时取消/重排（`AiRosterChanged`）。
    pub fn add_ai_batch(
        &mut self,
        actor_pid: u8,
        difficulties: &[AiDifficulty],
        now_ms: u64,
    ) -> Result<(Vec<u8>, Vec<LobbyEvent>), LobbyError> {
        if actor_pid != HOST_PID {
            return Err(LobbyError::NotHost);
        }
        if self.phase != RoomPhase::Lobby {
            return Err(LobbyError::NotInLobby);
        }
        if !self.config.allow_ai_backfill {
            return Err(LobbyError::AiDisabledByHost);
        }
        if difficulties.is_empty() {
            return Err(LobbyError::InvalidConfig {
                detail: "ai_add_count_invalid".into(),
            });
        }
        if self.active_ai_count() + difficulties.len() > MAX_AI {
            return Err(LobbyError::AiLimitReached);
        }
        if self.players.len() + difficulties.len() > self.config.max_players as usize {
            return Err(LobbyError::RoomFull);
        }
        let mut pids = Vec::with_capacity(difficulties.len());
        for difficulty in difficulties {
            pids.push(self.insert_ai(*difficulty)?);
        }
        let mut events = vec![LobbyEvent::MembersUpdated];
        self.cancel_countdown_and_reevaluate(
            AutoStartCancelReason::AiRosterChanged,
            &mut events,
            now_ms,
        );
        Ok((pids, events))
    }

    /// 房主移除一个 AI：释放席位；当前系列赛进行中时保留 withdrawn 记录用于恢复。
    pub fn remove_ai(
        &mut self,
        actor_pid: u8,
        target_pid: u8,
        now_ms: u64,
    ) -> Result<Vec<LobbyEvent>, LobbyError> {
        if actor_pid != HOST_PID {
            return Err(LobbyError::NotHost);
        }
        if self.phase != RoomPhase::Lobby {
            return Err(LobbyError::NotInLobby);
        }
        let idx = self
            .players
            .iter()
            .position(|p| p.pid == target_pid && p.kind == PlayerKind::Ai)
            .ok_or(LobbyError::NotAi)?;
        let slot = self.players.remove(idx);
        if self.series_active {
            if let (Some(ai_difficulty), Some(ai_seq)) = (slot.ai_difficulty, slot.ai_seq) {
                self.withdrawn_ai.push(WithdrawnAi {
                    pid: slot.pid,
                    name: slot.name,
                    ai_difficulty,
                    ai_seq,
                    join_seq: slot.join_seq,
                });
            }
        }
        let mut events = vec![LobbyEvent::MembersUpdated];
        self.cancel_countdown_and_reevaluate(
            AutoStartCancelReason::AiRosterChanged,
            &mut events,
            now_ms,
        );
        Ok(events)
    }

    /// 房主修改 AI 难度：视为新 AI（旧 AI 保留积分标 withdrawn，新 AI 新 pid）。
    pub fn change_ai_difficulty(
        &mut self,
        actor_pid: u8,
        target_pid: u8,
        new_difficulty: AiDifficulty,
        now_ms: u64,
    ) -> Result<(u8, Vec<LobbyEvent>), LobbyError> {
        if actor_pid != HOST_PID {
            return Err(LobbyError::NotHost);
        }
        if self.phase != RoomPhase::Lobby {
            return Err(LobbyError::NotInLobby);
        }
        if !self.config.allow_ai_backfill {
            return Err(LobbyError::AiDisabledByHost);
        }
        let idx = self
            .players
            .iter()
            .position(|p| p.pid == target_pid && p.kind == PlayerKind::Ai)
            .ok_or(LobbyError::NotAi)?;
        let old = self.players.remove(idx);
        if self.series_active {
            if let (Some(ai_difficulty), Some(ai_seq)) = (old.ai_difficulty, old.ai_seq) {
                self.withdrawn_ai.push(WithdrawnAi {
                    pid: old.pid,
                    name: old.name,
                    ai_difficulty,
                    ai_seq,
                    join_seq: old.join_seq,
                });
            }
        }
        let new_pid = self.create_new_ai(new_difficulty)?;
        let mut events = vec![LobbyEvent::MembersUpdated];
        self.cancel_countdown_and_reevaluate(
            AutoStartCancelReason::AiRosterChanged,
            &mut events,
            now_ms,
        );
        Ok((new_pid, events))
    }

    /// 结束/开启新系列赛时清理 withdrawn AI 记录（新系列赛/独立对局一律视为新 AI）。
    pub fn set_series_active(&mut self, active: bool) {
        self.series_active = active;
        if !active {
            self.withdrawn_ai.clear();
        }
    }

    // -----------------------------------------------------------------------
    // 观众转玩家、强制释放保留席位
    // -----------------------------------------------------------------------

    /// 等待大厅观众转为玩家（口令/票据校验由上层在调用前完成）。
    pub fn switch_spectator_to_player(
        &mut self,
        sid: u32,
        now_ms: u64,
    ) -> Result<(u8, Vec<LobbyEvent>), LobbyError> {
        let idx = self
            .spectators
            .iter()
            .position(|s| s.sid == sid)
            .ok_or(LobbyError::RoleNotSpectator)?;
        if self.phase != RoomPhase::Lobby {
            return Err(LobbyError::NotInLobby);
        }
        if self.host_frozen() {
            return Err(LobbyError::HostUnavailable);
        }
        let device_id = self.spectators[idx].device_id.clone();
        if let Some(dev) = device_id.as_deref() {
            // v6.0 Q4 A：该设备在本房持有任一玩家席位/身份（不限是否在线）都拒绝。
            if self
                .players
                .iter()
                .any(|p| p.kind == PlayerKind::Human && p.device_id.as_deref() == Some(dev))
            {
                return Err(LobbyError::RoleAlreadyActive);
            }
        }
        if self.series_locked {
            return Err(LobbyError::SeriesLocked);
        }
        if self.players.len() >= self.config.max_players as usize {
            return Err(LobbyError::RoomFull);
        }
        let spec = self.spectators.remove(idx);
        let pid = self.alloc_pid();
        let join_seq = self.alloc_join_seq();
        self.players.push(PlayerSlot {
            pid,
            name: spec.name.clone(),
            join_seq,
            kind: PlayerKind::Human,
            is_host: false,
            ai_difficulty: None,
            ai_seq: None,
            seat: SeatStatus::Active,
            online: true,
            ready: false,
            device_id,
        });
        let mut events = vec![
            LobbyEvent::MemberSwitched {
                sid,
                new_pid: pid,
                name: spec.name,
            },
            LobbyEvent::MembersUpdated,
        ];
        self.cancel_countdown_and_reevaluate(
            AutoStartCancelReason::MemberSwitched,
            &mut events,
            now_ms,
        );
        Ok((pid, events))
    }

    /// 房主在等待大厅强制释放保留席位（v6.1 Q5 B / v6.2 Q1 C / v6.3 Q6 B / v6.4 Q7–Q8）。
    pub fn force_release_seat(
        &mut self,
        actor_pid: u8,
        target_pid: u8,
        ack_same_device_spectator: bool,
        now_ms: u64,
    ) -> Result<Vec<LobbyEvent>, LobbyError> {
        if actor_pid != HOST_PID {
            return Err(LobbyError::NotHost);
        }
        if self.phase != RoomPhase::Lobby {
            return Err(LobbyError::NotInLobby);
        }
        let Some(idx) = self.players.iter().position(|p| p.pid == target_pid) else {
            return Err(LobbyError::SeatNotReleasable {
                reason: "seat_not_releasable".to_owned(),
            });
        };
        let target = &self.players[idx];
        if target.is_host {
            return Err(LobbyError::SeatNotReleasable {
                reason: "seat_not_releasable".to_owned(),
            });
        }
        // 仅可释放：掉线等待中的离线玩家 / 已退出或 withdrawn 且当前未在线的保留席位。
        let eligible = !target.online
            && (target.seat == SeatStatus::Reserved
                || target.seat == SeatStatus::Withdrawn
                || target.seat == SeatStatus::Active);
        if !eligible {
            let reason = if target.online {
                "target_online"
            } else {
                "seat_not_releasable"
            };
            return Err(LobbyError::SeatNotReleasable {
                reason: reason.to_owned(),
            });
        }
        // 释放后只剩房主一人（无其他真人/AI 席位）→ 拒绝。
        if self.players.len() == 2 {
            return Err(LobbyError::SeatNotReleasable {
                reason: "would_leave_only_host".to_owned(),
            });
        }
        // 同设备有活跃观众时，必须显式勾选“我已知晓”。
        if let Some(dev) = target.device_id.as_deref() {
            let has_same_device_spectator = self
                .spectators
                .iter()
                .any(|s| s.device_id.as_deref() == Some(dev));
            if has_same_device_spectator && !ack_same_device_spectator {
                return Err(LobbyError::SameDeviceAckRequired);
            }
        }
        let removed = self.players.remove(idx);
        self.standings.push(StandingRecord {
            pid: removed.pid,
            name: removed.name,
            withdrawn: true,
            force_released: true,
        });
        let mut events = vec![
            LobbyEvent::SeatReleased {
                target_pid: removed.pid,
                remaining_players: self.players.len(),
                seats_free: self.seats_free(),
            },
            LobbyEvent::MembersUpdated,
        ];
        self.cancel_countdown_and_reevaluate(
            AutoStartCancelReason::SeatReleased,
            &mut events,
            now_ms,
        );
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host_with(non_host_human: bool) -> Lobby {
        let mut l = Lobby::new(RoomConfig::default(), "room1", "房主", Some("dev-host".into())).unwrap();
        if non_host_human {
            let (pid, _) = l.join_human("玩家二", Some("dev-p2".into()), 0).unwrap();
            assert_eq!(pid, 2);
        }
        l
    }

    fn last_start(events: &[LobbyEvent]) -> Option<StartMatchInfo> {
        events.iter().rev().find_map(|e| match e {
            LobbyEvent::StartMatch { info } => Some(info.clone()),
            _ => None,
        })
    }

    #[test]
    fn config_validation() {
        assert!(RoomConfig::default().validate().is_ok());
        let mut c = RoomConfig::default();
        c.max_players = 1;
        assert_eq!(c.validate(), Err(ConfigError::MaxPlayersOutOfRange));
        c.max_players = 9;
        assert_eq!(c.validate(), Err(ConfigError::MaxPlayersOutOfRange));
        c.max_players = 4;
        c.max_spectators = 9;
        assert_eq!(c.validate(), Err(ConfigError::MaxSpectatorsOutOfRange));
        assert!(Lobby::new(c, "r", "房主", None).is_err());
    }

    #[test]
    fn r158_requires_two_players_and_one_human() {
        // 仅房主 1 人：不可开始
        let mut l = host_with(false);
        let err = l.start_manual(HOST_PID, 0).unwrap_err();
        assert!(matches!(
            err,
            LobbyError::StartRequirementsUnmet { need_more_players: 1, .. }
        ));
        // 房主 + 1 个 AI（AI 自动就绪，不需要非房主真人 ready）：可开始，且为 human_vs_ai
        let (pid, _) = l.add_ai(HOST_PID, AiDifficulty::Normal, 0).unwrap();
        assert_eq!(pid, 2);
        let events = l.start_manual(HOST_PID, 0).unwrap();
        let info = last_start(&events).unwrap();
        assert_eq!(info.room_kind, RoomKind::HumanVsAi);
        assert_eq!(info.started_by, StartSource::HostManual);
        assert_eq!(info.players.len(), 2);
        assert_eq!(info.round_no, 1);
    }

    #[test]
    fn r159_blocks_until_non_host_human_ready() {
        let mut l = host_with(true);
        // 房主 + 1 真人但未就绪
        let err = l.start_manual(HOST_PID, 0).unwrap_err();
        match err {
            LobbyError::StartRequirementsUnmet { unready_pids, .. } => assert_eq!(unready_pids, vec![2]),
            other => panic!("unexpected {other:?}"),
        }
        // 房主尝试就绪被拒（房主免就绪）
        assert_eq!(l.set_ready(HOST_PID, true, 0), Err(LobbyError::HostCannotReady));
        // 玩家 2 就绪后可以手动开始，此时 room_kind=multiplayer
        l.set_ready(2, true, 0).unwrap();
        let events = l.start_manual(HOST_PID, 0).unwrap();
        let info = last_start(&events).unwrap();
        assert_eq!(info.room_kind, RoomKind::Multiplayer);
        assert_eq!(info.players.iter().map(|p| p.pid).collect::<Vec<_>>(), vec![1, 2]);
    }

    #[test]
    fn offline_or_withdrawn_non_host_blocks_start() {
        let mut l = host_with(true);
        l.set_ready(2, true, 0).unwrap();
        // 掉线等待：原 ready 保留，但离线不算就绪 → 阻塞
        l.player_disconnected(2, 10).unwrap();
        let err = l.start_manual(HOST_PID, 10).unwrap_err();
        assert!(matches!(err, LobbyError::StartRequirementsUnmet { .. }));
        // 重连后恢复原 ready=true → 立即可以开始
        l.player_reconnected(2, 20).unwrap();
        assert!(l.players.iter().find(|p| p.pid == 2).unwrap().ready);
        assert!(l.start_manual(HOST_PID, 20).is_ok());

        // 保留席位/系列赛已退出同样阻塞开局
        let mut l = host_with(true);
        l.set_ready(2, true, 0).unwrap();
        l.withdraw_player(2, 10).unwrap();
        let err = l.start_manual(HOST_PID, 10).unwrap_err();
        match err {
            LobbyError::StartRequirementsUnmet { unready_pids, .. } => assert_eq!(unready_pids, vec![2]),
            other => panic!("unexpected {other:?}"),
        }
        // 系列赛进行中再次退出记 Withdrawn
        let mut l = host_with(true);
        l.series_active = true;
        l.withdraw_player(2, 0).unwrap();
        assert_eq!(l.players[1].seat, SeatStatus::Withdrawn);
    }

    #[test]
    fn auto_start_requires_non_host_human_and_counts_down() {
        let mut l = host_with(false);
        l.config.auto_start_on_ready = true;
        let (_, events) = l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        // R178：仅房主 + AI，即使 auto_start_on_ready=true 也不进入倒计时
        assert!(!events.iter().any(|e| matches!(e, LobbyEvent::AutoStartCountdown { .. })));
        assert!(l.countdown.is_none());
        // 房主仍可手动开始
        assert!(l.start_manual(HOST_PID, 0).is_ok());

        // 有非房主真人：未 ready 不倒数；ready 后进入 3 秒倒计时
        let mut l = host_with(true);
        l.config.auto_start_on_ready = true;
        assert!(l.set_ready(2, true, 1000).unwrap().iter().any(|e| matches!(
            e,
            LobbyEvent::AutoStartCountdown { seconds: 3, start_at_ms: 4000 }
        )));
        // 未到点不开始
        assert!(l.tick(3999).is_empty());
        assert_eq!(l.phase, RoomPhase::Lobby);
        // 到点自动开始
        let events = l.tick(4000);
        let info = last_start(&events).unwrap();
        assert_eq!(info.started_by, StartSource::AutoCountdown);
        assert_eq!(info.room_kind, RoomKind::Multiplayer);
        assert_eq!(l.phase, RoomPhase::Playing);
    }

    #[test]
    fn countdown_cancel_reasons_and_restart() {
        // 已就绪玩家掉线：倒计时取消 player_disconnected；重连恢复 ready 且重新倒数
        let mut l = host_with(true);
        l.config.auto_start_on_ready = true;
        l.set_ready(2, true, 1000).unwrap();
        assert!(l.countdown.is_some());
        let events = l.player_disconnected(2, 1500).unwrap();
        assert_eq!(
            events[0],
            LobbyEvent::AutoStartCancelled {
                reason: AutoStartCancelReason::PlayerDisconnected
            }
        );
        assert!(l.countdown.is_none());
        let events = l.player_reconnected(2, 2000).unwrap();
        assert!(events.iter().any(|e| matches!(e, LobbyEvent::AutoStartCountdown { start_at_ms: 5000, .. })));

        // 倒计时中观众加入/离开：取消 spectator_changed 后重新倒数
        let mut l = host_with(true);
        l.config.auto_start_on_ready = true;
        l.set_ready(2, true, 1000).unwrap();
        let sid = l.join_spectator("观众", Some("dev-s".into()), 1200).unwrap().0;
        assert!(l.countdown.is_some(), "观众变化后应重新倒计时");
        assert!(l.countdown.as_ref().unwrap().start_at_ms == 4200);
        let events = l.leave_spectator(sid, 1300).unwrap();
        assert!(events.contains(&LobbyEvent::AutoStartCancelled {
            reason: AutoStartCancelReason::SpectatorChanged
        }));
        assert!(l.countdown.is_some(), "观众离开后名单仍满足应重新倒计时");
        assert!(l.countdown.as_ref().unwrap().start_at_ms == 4300);

        // 倒计时中房主取消
        let events = l.cancel_countdown(HOST_PID, AutoStartCancelReason::HostCancelled, 2000).unwrap();
        assert_eq!(events, vec![LobbyEvent::AutoStartCancelled { reason: AutoStartCancelReason::HostCancelled }]);
        assert!(l.countdown.is_none());
        assert_eq!(
            l.cancel_countdown(HOST_PID, AutoStartCancelReason::HostCancelled, 2001),
            Err(LobbyError::NotInCountdown)
        );
    }

    #[test]
    fn countdown_ai_change_cancels_and_restarts_or_rejects_start() {
        let mut l = host_with(true);
        l.config.auto_start_on_ready = true;
        l.set_ready(2, true, 1000).unwrap();
        assert!(l.countdown.is_some());
        // 倒计时中加 AI：取消 ai_roster_changed；名单仍全就绪且非房主真人在场 → 重新倒计时
        let (ai_pid, events) = l.add_ai(HOST_PID, AiDifficulty::Hard, 1500).unwrap();
        assert!(events.contains(&LobbyEvent::AutoStartCancelled {
            reason: AutoStartCancelReason::AiRosterChanged
        }));
        assert!(l.countdown.is_some());
        assert_eq!(l.countdown.as_ref().unwrap().start_at_ms, 4500);
        // 倒计时中移除 AI 同样取消并重排
        let events = l.remove_ai(HOST_PID, ai_pid, 2000).unwrap();
        assert!(events.contains(&LobbyEvent::AutoStartCancelled {
            reason: AutoStartCancelReason::AiRosterChanged
        }));
        assert_eq!(l.countdown.as_ref().unwrap().start_at_ms, 5000);

        // 倒计时中房主“立即开始”跳过剩余等待
        let events = l.auto_start_skip(HOST_PID).unwrap();
        let info = last_start(&events).unwrap();
        assert_eq!(info.started_by, StartSource::HostInstantStart);
        assert_eq!(l.phase, RoomPhase::Playing);
        // 不在倒计时时发送 auto_start_skip
        assert_eq!(l.auto_start_skip(HOST_PID), Err(LobbyError::NotInLobby));
        l.return_to_lobby();
        assert_eq!(l.auto_start_skip(HOST_PID), Err(LobbyError::NotInCountdown));
    }

    #[test]
    fn joining_player_and_ready_toggle_cancel_countdown() {
        let mut l = host_with(true);
        l.config.auto_start_on_ready = true;
        l.set_ready(2, true, 1000).unwrap();
        let (pid3, events) = l.join_human("玩家三", Some("dev-p3".into()), 1500).unwrap();
        assert_eq!(pid3, 3);
        assert!(events.contains(&LobbyEvent::AutoStartCancelled {
            reason: AutoStartCancelReason::MemberJoined
        }));
        assert!(l.countdown.is_none());
        l.set_ready(3, true, 1600).unwrap();
        assert!(l.countdown.is_some());
        // 取消就绪：倒计时取消 roster_changed，不重排
        let events = l.set_ready(2, false, 1700).unwrap();
        assert!(events.contains(&LobbyEvent::AutoStartCancelled {
            reason: AutoStartCancelReason::RosterChanged
        }));
        assert!(l.countdown.is_none());
    }

    #[test]
    fn names_deduplicated_and_seats_limited() {
        let mut l = Lobby::new(RoomConfig::default(), "room1", "玩家", None).unwrap();
        let (pid, _) = l.join_human("玩家", None, 0).unwrap();
        assert_eq!(pid, 2);
        assert_eq!(l.players[1].name, "玩家#2");
        let (sid, _) = l.join_spectator("玩家", None, 0).unwrap();
        assert_eq!(l.spectators[0].name, "玩家#3");
        assert_eq!(sid, 1);
        let (pid3, _) = l.join_human("玩家", None, 0).unwrap();
        assert_eq!(l.players[2].name, "玩家#4");
        assert_eq!(pid3, 3);
        // 默认 4 人房：再进 1 人满员
        let (pid4, _) = l.join_human("玩家四", None, 0).unwrap();
        assert_eq!(pid4, 4);
        assert_eq!(l.join_human("玩家五", None, 0), Err(LobbyError::RoomFull));
        assert_eq!(l.seats_free(), 0);
        // 同设备同角色已有活跃会话
        let mut l = host_with(false);
        l.join_human("甲", Some("dev-x".into()), 0).unwrap();
        assert_eq!(
            l.join_human("乙", Some("dev-x".into()), 0),
            Err(LobbyError::RoleAlreadyActive)
        );
        // 同设备一个玩家 + 一个观众允许
        assert!(l.join_spectator("乙", Some("dev-x".into()), 0).is_ok());
        assert_eq!(
            l.join_spectator("丙", Some("dev-x".into()), 0),
            Err(LobbyError::RoleAlreadyActive)
        );
        // 首局进行中：拒绝新玩家；关闭中途观战后拒绝新观众
        let mut l = host_with(false);
        l.config.allow_midgame_spectate = false;
        l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        l.start_manual(HOST_PID, 0).unwrap();
        assert_eq!(l.join_human("迟到", None, 0), Err(LobbyError::NotInLobby));
        assert_eq!(l.join_spectator("迟到观众", None, 0), Err(LobbyError::SpectateDisabled));
        // 系列赛锁定期间拒绝新玩家
        let mut l = host_with(false);
        l.series_locked = true;
        assert_eq!(l.join_human("新人", None, 0), Err(LobbyError::SeriesLocked));
    }

    #[test]
    fn ai_roster_rules() {
        // allow_ai_backfill=false：创建时无 AI，不能添加/改难度
        let mut l = Lobby::new(
            RoomConfig { allow_ai_backfill: false, max_players: 8, ..RoomConfig::default() },
            "r", "房主", None,
        ).unwrap();
        assert_eq!(l.add_ai(HOST_PID, AiDifficulty::Easy, 0), Err(LobbyError::AiDisabledByHost));

        // 最多 3 个 AI，且总名额不超过 max_players
        let mut l = host_with(false);
        let (p1, _) = l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        let (p2, _) = l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        let (p3, _) = l.add_ai(HOST_PID, AiDifficulty::Normal, 0).unwrap();
        assert_ne!(p1, p2);
        assert_ne!(p2, p3);
        assert_eq!(l.players.iter().filter(|p| p.kind == PlayerKind::Ai).count(), 3);
        assert_eq!(l.players.iter().find(|p| p.pid == p1).unwrap().name, "AI-easy-1");
        assert_eq!(l.players.iter().find(|p| p.pid == p2).unwrap().name, "AI-easy-2");
        assert_eq!(l.players.iter().find(|p| p.pid == p3).unwrap().name, "AI-normal-1");
        assert_eq!(l.add_ai(HOST_PID, AiDifficulty::Hard, 0), Err(LobbyError::AiLimitReached));

        // 非房主不能增删 AI
        let mut l = host_with(true);
        assert_eq!(l.add_ai(2, AiDifficulty::Easy, 0), Err(LobbyError::NotHost));
        assert_eq!(l.remove_ai(2, 2, 0), Err(LobbyError::NotHost));

        // 移除 AI 后取该难度最小可用序号；系列赛内 withdrawn 序号保留，恢复原 pid
        let mut l = host_with(false);
        l.series_active = true;
        let (a1, _) = l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        let (a2, _) = l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        l.remove_ai(HOST_PID, a1, 0).unwrap();
        assert!(l.withdrawn_ai.iter().any(|w| w.pid == a1 && w.ai_seq == 1));
        // 再添加 easy：恢复 a1 而不是新建 easy-1
        let (restored, _) = l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        assert_eq!(restored, a1);
        assert!(l.withdrawn_ai.iter().all(|w| w.pid != a1));
        // 把 a1 改难度：旧 AI 进 withdrawn，新 AI 新 pid、0 分（本切片只体现 NEW pid）
        let (new_pid, _) = l.change_ai_difficulty(HOST_PID, a1, AiDifficulty::Hard, 0).unwrap();
        assert_ne!(new_pid, a1);
        assert_eq!(l.players.iter().find(|p| p.pid == new_pid).unwrap().name, "AI-hard-1");
        assert!(l.withdrawn_ai.iter().any(|w| w.pid == a1));
        // 新系列赛清理 withdrawn 记录：之后添加为全新 AI
        l.set_series_active(false);
        l.set_series_active(true);
        assert!(l.withdrawn_ai.is_empty());
        let (fresh, _) = l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        assert_ne!(fresh, a1);

        // 移除后 AI 数量变化
        l.remove_ai(HOST_PID, a2, 0).unwrap();
        assert_eq!(l.players.iter().filter(|p| p.kind == PlayerKind::Ai).count(), 2);
    }

    #[test]
    fn spectator_switch_role_rules() {
        let mut l = host_with(false);
        let (sid, _) = l.join_spectator("观众", Some("dev-s".into()), 0).unwrap();
        let (new_pid, events) = l.switch_spectator_to_player(sid, 0).unwrap();
        assert_eq!(new_pid, 2);
        assert!(events.iter().any(|e| matches!(e, LobbyEvent::MemberSwitched { sid: s, new_pid: p, .. } if *s == sid && *p == new_pid)));
        assert!(l.spectators.is_empty());
        assert_eq!(l.players[1].kind, PlayerKind::Human);
        assert!(!l.players[1].ready);

        // 同设备已持有玩家席位（即使已退出/保留/withdrawn）→ RoleAlreadyActive，不消耗观众席
        let mut l = host_with(true); // 玩家 2 占 dev-p2
        let (sid, _) = l.join_spectator("同设备观众", Some("dev-p2".into()), 0).unwrap();
        l.withdraw_player(2, 0).unwrap();
        assert_eq!(l.switch_spectator_to_player(sid, 0), Err(LobbyError::RoleAlreadyActive));
        assert_eq!(l.spectators.len(), 1);

        // 系列赛锁定
        let mut l = host_with(false);
        let (sid, _) = l.join_spectator("观众", None, 0).unwrap();
        l.series_locked = true;
        assert_eq!(l.switch_spectator_to_player(sid, 0), Err(LobbyError::SeriesLocked));

        // 对局中
        let mut l = host_with(false);
        let (sid, _) = l.join_spectator("观众", None, 0).unwrap();
        l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        l.start_manual(HOST_PID, 0).unwrap();
        assert_eq!(l.switch_spectator_to_player(sid, 0), Err(LobbyError::NotInLobby));

        // 满员
        let mut l = Lobby::new(RoomConfig { max_players: 2, ..RoomConfig::default() }, "r", "房主", None).unwrap();
        let (sid, _) = l.join_spectator("观众", None, 0).unwrap();
        l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        assert_eq!(l.switch_spectator_to_player(sid, 0), Err(LobbyError::RoomFull));

        // 观众转玩家在倒计时期间：取消 member_switched，新玩家未就绪不重排
        let mut l = host_with(true);
        l.config.auto_start_on_ready = true;
        let (sid, _) = l.join_spectator("观众", None, 0).unwrap();
        l.set_ready(2, true, 1000).unwrap();
        assert!(l.countdown.is_some());
        let (_, events) = l.switch_spectator_to_player(sid, 1500).unwrap();
        assert!(events.contains(&LobbyEvent::AutoStartCancelled {
            reason: AutoStartCancelReason::MemberSwitched
        }));
        assert!(l.countdown.is_none());
    }

    #[test]
    fn force_release_rules() {
        // 仅剩房主一人时拒绝
        let mut l = host_with(true);
        l.withdraw_player(2, 0).unwrap();
        assert_eq!(
            l.force_release_seat(HOST_PID, 2, false, 10),
            Err(LobbyError::SeatNotReleasable {
                reason: "would_leave_only_host".to_owned()
            })
        );
        assert_eq!(l.players.len(), 2);

        // 还有 AI 席位时允许释放；释放后不在成员列表，但积分榜留 force_released 记录
        l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        let events = l.force_release_seat(HOST_PID, 2, false, 10).unwrap();
        assert!(events.iter().any(|e| matches!(e, LobbyEvent::SeatReleased { target_pid: 2, remaining_players: 2, seats_free: 2 })));
        assert!(l.players.iter().all(|p| p.pid != 2));
        assert!(l.standings.iter().any(|s| s.pid == 2 && s.withdrawn && s.force_released));

        // 目标在线 → SeatNotReleasable(target_online)
        let mut l = host_with(true);
        l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        assert_eq!(
            l.force_release_seat(HOST_PID, 2, false, 0),
            Err(LobbyError::SeatNotReleasable { reason: "target_online".to_owned() })
        );

        // 同设备有活跃观众：未勾选 ack → SameDeviceAckRequired；勾选后可释放
        let mut l = host_with(true);
        l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        l.withdraw_player(2, 0).unwrap();
        l.join_spectator("同设备观众", Some("dev-p2".into()), 0).unwrap();
        assert_eq!(
            l.force_release_seat(HOST_PID, 2, false, 0),
            Err(LobbyError::SameDeviceAckRequired)
        );
        assert!(l.force_release_seat(HOST_PID, 2, true, 0).is_ok());
        assert_eq!(l.spectators.len(), 1, "释放玩家席位不影响同设备观众会话");
        assert_eq!(l.players.iter().filter(|p| p.pid == 2).count(), 0);

        // 非房主不可释放；对局中不可释放
        let mut l = host_with(true);
        l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        l.withdraw_player(2, 0).unwrap();
        assert_eq!(l.force_release_seat(2, 2, false, 0), Err(LobbyError::NotHost));

        // 倒计时中强释：取消 seat_released 并按新名单重排（若仍满足倒计时条件）
        let mut l = host_with(true);
        l.add_ai(HOST_PID, AiDifficulty::Easy, 0).unwrap();
        l.config.auto_start_on_ready = true;
        l.set_ready(2, true, 1000).unwrap();
        assert!(l.countdown.is_some());
        // 玩家 2 掉线（离线保留席位，原 ready 不变）；再模拟倒计时中房主强释该保留席位
        l.player_disconnected(2, 1150).unwrap();
        let (pid3, _) = l.join_human("玩家三", Some("dev-p3".into()), 1160).unwrap();
        l.withdraw_player(pid3, 1200).unwrap();
        l.countdown = Some(Countdown {
            start_at_ms: 9000,
            paused: None,
        });
        let events = l.force_release_seat(HOST_PID, 2, false, 1300).unwrap();
        assert!(events.contains(&LobbyEvent::AutoStartCancelled {
            reason: AutoStartCancelReason::SeatReleased
        }));
        assert!(l.players.iter().all(|p| p.pid != 2));
        // 玩家三仍是 withdrawn 保留席位且阻塞开局（R159）
        let err = l.start_manual(HOST_PID, 1300).unwrap_err();
        match err {
            LobbyError::StartRequirementsUnmet { unready_pids, .. } => {
                assert_eq!(unready_pids, vec![pid3])
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn spectator_offline_state_preserves_seat_and_cancels_countdown() {
        let mut l = host_with(true);
        l.config.auto_start_on_ready = true;
        l.set_ready(2, true, 1000).unwrap();
        let (sid, _) = l.join_spectator("观众", Some("dev-s".into()), 1100).unwrap();
        assert!(l.spectators[0].online);
        assert!(l.countdown.is_some());

        // 倒计时中观众掉线：取消并重排 spectator_changed，席位保留但离线。
        let events = l.spectator_disconnected(sid, 1200).unwrap();
        assert!(events.contains(&LobbyEvent::AutoStartCancelled {
            reason: AutoStartCancelReason::SpectatorChanged
        }));
        assert!(!l.spectators[0].online);
        assert_eq!(l.spectators.len(), 1);
        assert!(l.countdown.is_some(), "观众掉线不影响玩家开局门禁，取消后应重新倒计时");
        assert_eq!(
            l.spectator_disconnected(sid, 1300),
            Err(LobbyError::SpectatorNotOnline)
        );
        // 离线观战席仍占用同设备同角色名额。
        assert_eq!(
            l.join_spectator("观众二号", Some("dev-s".into()), 1400),
            Err(LobbyError::RoleAlreadyActive)
        );

        l.spectator_reconnected(sid, 1500).unwrap();
        assert!(l.spectators[0].online);
        assert_eq!(l.spectators[0].sid, sid);
        assert_eq!(
            l.spectator_reconnected(999, 1600),
            Err(LobbyError::SpectatorNotFound)
        );
    }

    #[test]
    fn events_and_errors_serialize_with_protocol_shape() {
        let mut l = host_with(true);
        l.set_ready(2, true, 0).unwrap();
        let events = l.start_manual(HOST_PID, 0).unwrap();
        let json = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(json["type"], "start_match");
        assert_eq!(json["info"]["room_kind"], "multiplayer");
        assert_eq!(json["info"]["started_by"], "host_manual");
        let back: LobbyEvent = serde_json::from_value(json).unwrap();
        assert_eq!(back, events[0]);

        let err_json = serde_json::to_value(l.set_ready(2, true, 0).unwrap_err()).unwrap();
        assert_eq!(err_json["code"], "not_in_lobby");
        let cancelled = serde_json::to_value(LobbyEvent::AutoStartCancelled {
            reason: AutoStartCancelReason::PlayerDisconnected,
        })
        .unwrap();
        assert_eq!(cancelled["type"], "auto_start_cancelled");
        assert_eq!(cancelled["reason"], "player_disconnected");
    }

    #[test]
    fn return_lobby_resets_ready_and_allows_next_round() {
        let mut l = host_with(true);
        l.set_ready(2, true, 0).unwrap();
        let events = l.start_manual(HOST_PID, 0).unwrap();
        assert_eq!(last_start(&events).unwrap().round_no, 1);
        assert_eq!(l.phase, RoomPhase::Playing);
        l.return_to_lobby();
        assert_eq!(l.phase, RoomPhase::Lobby);
        assert!(!l.players[1].ready, "回到等待大厅后非房主 ready 清零");
        let err = l.start_manual(HOST_PID, 0).unwrap_err();
        assert!(matches!(err, LobbyError::StartRequirementsUnmet { .. }));
        l.set_ready(2, true, 0).unwrap();
        let events = l.start_manual(HOST_PID, 0).unwrap();
        let info = last_start(&events).unwrap();
        assert_eq!(info.round_no, 2);
        assert_ne!(info.match_id, "room1-m1");
    }
}
