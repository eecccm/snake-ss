//! 房间会话层：把 `RoomAdmission` 接入握手产出的已认证身份与 `Lobby` 入房/转职流程。
//!
//! 对应方案 §6.2 / §6.3 / §10.1 的 `hello`、`welcome`、`switch_role`、`invite_request`：
//! - 本模块不解析 JSON、不做网络 IO、不验签 PoP、不校验口令（`psk_proof`）；
//!   调用方必须先完成 [`crate::handshake::Handshake::handle_hello`] 或 `switch_role` 的口令校验，
//!   再将以 [`AuthenticatedIdentity`] 表示的认证结果交给本模块；
//! - `admit_hello`：先尝试 `rejoin_token` 原席恢复（同设备玩家令牌命中 → `player_reconnected`
//!   恢复原 `pid`/昵称/席位；同设备观众令牌命中 → `spectator_reconnected` 恢复原 `sid`/昵称/席位，
//!   关闭中途观战时原在房观众掉线后也可在本局结束前凭令牌恢复）；掉线等待/保留席位均可回来，不消耗新票据；
//!   令牌无效/指向的席位已不存在则按新成员处理（过期令牌同时作废）。新成员按房间阶段/系列赛锁/
//!   同设备同角色/席位容量预检 → 准入层校验 6 位码与邀请票据 → 提交票据（玩家一次性票据此时才置为已用）
//!   → 写入 `Lobby`，返回 `JoinGrant`（新玩家/新观众均签发 `rejoin_token`）；被拒时票据不被消耗；
//! - `switch_spectator_to_player`：先查同设备在本房是否已持有任一玩家席位（命中直接
//!   `role_already_active`，不消耗票据）→ 阶段/系列赛锁/席位 → 隐藏房一次性玩家票据 →
//!   消耗票据并转职；普通房无票据直接通过；
//! - `issue_invite` / `issue_invite_for`：从 `Lobby` 当前阶段推导是否对局中，并委托给
//!   `RoomAdmission` 做权限、5 秒频控与签名；
//! - **尚未覆盖**：`welcome`/`room_config` 消息体生成与 `spectator_restored` 线协议消息、房主提前释放
//!   观众的令牌保留/等待队列、对局中掉线投票、聊天与传输层。

use crate::admission::{AdmissionError, InviteRequester, RoomAdmission, Visibility};
use crate::crypto::DeviceIdentity;
use crate::handshake::{AuthenticatedIdentity, JoinRejectReason};
use crate::invite::IssuedInvite;
use crate::lobby::{Lobby, LobbyError, LobbyEvent, PlayerKind, RoomPhase, SeatStatus};
use crate::rejoin::{RejoinBook, RejoinSeat};
use crate::{Role, SigAlgo};

/// 一次成功入房的结果（主机据此发送 `welcome`；此时玩家一次性票据已消耗）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinGrant {
    pub role: Role,
    /// 新玩家的 `pid`（观众入房时为 `None`）。
    pub pid: Option<u8>,
    /// 新观众的 `sid`（玩家入房时为 `None`）。
    pub sid: Option<u32>,
    pub name: String,
    pub visibility: Visibility,
    pub events: Vec<LobbyEvent>,
    /// 重连令牌（新玩家/新观众入房时签发，原席重连时沿用原令牌）。
    pub rejoin_token: Option<String>,
    /// 是否为同一设备同一身份因网络掉线恢复原席（用于等待大厅最近 40 条补发判断）；
    /// 新加入、主动退出/判负保留席位后凭令牌回归均为 `false`。
    pub network_reconnect: bool,
}

/// `switch_role` 被拒原因（与方案 §10.1 `switch_rejected.reason` 对齐）。
///
/// `bad_psk` 由连接层口令复核后返回（[`RoomSession::switch_spectator_to_player`] 不返回该值）；
/// `host_unavailable` 为 3 秒倒计时期间房主掉线冻结时的拒绝（R201，v6.3 Q4 A）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchRejectReason {
    BadPsk,
    RoomFull,
    InviteRequired,
    InviteUsed,
    NotInLobby,
    SeriesLocked,
    RoleNotSpectator,
    RoleAlreadyActive,
    HostUnavailable,
}

impl SwitchRejectReason {
    /// 线协议 `switch_rejected.reason` 取值。
    pub const fn code(self) -> &'static str {
        match self {
            SwitchRejectReason::BadPsk => "bad_psk",
            SwitchRejectReason::RoomFull => "room_full",
            SwitchRejectReason::InviteRequired => "invite_required",
            SwitchRejectReason::InviteUsed => "invite_used",
            SwitchRejectReason::NotInLobby => "not_in_lobby",
            SwitchRejectReason::SeriesLocked => "series_locked",
            SwitchRejectReason::RoleNotSpectator => "role_not_spectator",
            SwitchRejectReason::RoleAlreadyActive => "role_already_active",
            SwitchRejectReason::HostUnavailable => "host_unavailable",
        }
    }

    /// 面向用户的中文说明。
    pub const fn message_text(self) -> &'static str {
        match self {
            SwitchRejectReason::BadPsk => "口令错误",
            SwitchRejectReason::RoomFull => "玩家席位已满",
            SwitchRejectReason::InviteRequired => "隐藏房间转为玩家需要有效的玩家邀请票据",
            SwitchRejectReason::InviteUsed => "玩家邀请票据已使用",
            SwitchRejectReason::NotInLobby => "仅等待大厅可转为玩家",
            SwitchRejectReason::SeriesLocked => "系列赛进行期间玩家席位已锁定",
            SwitchRejectReason::RoleNotSpectator => "当前连接不是本房间的观众",
            SwitchRejectReason::RoleAlreadyActive => {
                "本设备在本房已有玩家身份或席位，需先彻底退出原玩家或换设备"
            }
            SwitchRejectReason::HostUnavailable => "房主掉线，等待房主重连后再试",
        }
    }
}

/// 一次成功转职的结果（主机据此广播 `member_switched` 并向本人发送 `welcome`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchGrant {
    pub pid: u8,
    pub name: String,
    pub visibility: Visibility,
    pub events: Vec<LobbyEvent>,
    /// 转职后的玩家重连令牌（原观战令牌同时作废）。
    pub rejoin_token: Option<String>,
}

/// 房间会话：持有等待大厅状态机、准入控制器与房间套件参数。
#[derive(Debug)]
pub struct RoomSession {
    lobby: Lobby,
    admission: RoomAdmission,
    sig_algo: SigAlgo,
    host_pubkey_hex: String,
    rejoin: RejoinBook,
}

impl RoomSession {
    /// `host_pubkey_hex` 为主机在房间套件（`sig_algo`）下的长期公钥十六进制，用于验证邀请票据签名。
    pub fn new(
        lobby: Lobby,
        admission: RoomAdmission,
        sig_algo: SigAlgo,
        host_pubkey_hex: impl Into<String>,
    ) -> Self {
        Self {
            lobby,
            admission,
            sig_algo,
            host_pubkey_hex: host_pubkey_hex.into(),
            rejoin: RejoinBook::new(),
        }
    }

    pub fn lobby(&self) -> &Lobby {
        &self.lobby
    }

    /// 供测试或后续模块推进大厅阶段（例如开局/结算）；调用方负责维持状态一致。
    pub fn lobby_mut(&mut self) -> &mut Lobby {
        &mut self.lobby
    }

    pub fn admission(&self) -> &RoomAdmission {
        &self.admission
    }

    pub fn visibility(&self) -> Visibility {
        self.admission.config().visibility
    }

    pub fn sig_algo(&self) -> SigAlgo {
        self.sig_algo
    }

    pub fn rejoin(&self) -> &RejoinBook {
        &self.rejoin
    }

    /// 房间不可变配置摘要（可见性/6 位码/邀请开关/票据 TTL/大厅配置与口令均参与；规则同
    /// [`crate::messages::compute_config_digest`]）。
    pub fn config_digest(&self, psk: &str) -> String {
        crate::messages::compute_config_digest(&self.lobby.config, self.admission.config(), psk)
    }

    /// 观众离开（主动退出/被踢等）：移除观战席并同时作废其观战重连令牌。
    pub fn leave_spectator(
        &mut self,
        sid: u32,
        now_ms: u64,
    ) -> Result<Vec<LobbyEvent>, LobbyError> {
        let events = self.lobby.leave_spectator(sid, now_ms)?;
        self.rejoin.revoke(RejoinSeat::Spectator { sid });
        Ok(events)
    }

    /// 处理握手认证通过后的 `hello` 加入请求。
    ///
    /// 调用前必须已完成 PoP、TOFU、PSK 确认值校验（`AuthenticatedIdentity` 即其产物）。
    /// 若 `identity.rejoin_token` 是本房签发给同一设备的同角色席位令牌且原席位仍在，则直接恢复原席；
    /// 否则按新成员处理（`from_lobby_card=true` 仅公开房有效且可省略 `code6`；其余情况按
    /// `identity.code6` / `identity.invite_ticket` 走准入校验）。口令错误等失败尝试不会进入本方法，
    /// 也不会消耗票据。
    pub fn admit_hello(
        &mut self,
        identity: &AuthenticatedIdentity,
        from_lobby_card: bool,
        now_ms: u64,
    ) -> Result<JoinGrant, JoinRejectReason> {
        if identity.sig_algo != self.sig_algo {
            return Err(JoinRejectReason::PopInvalid);
        }
        if let Some(token) = identity.rejoin_token.as_deref()
            && let Some(seat) = self.rejoin.resolve(token, identity.device_id.as_str())
            && seat.role() == identity.role
        {
            match seat {
                RejoinSeat::Player { pid } => {
                    let valid_seat = self
                        .lobby
                        .players
                        .iter()
                        .find(|p| p.pid == pid)
                        .is_some_and(|p| {
                            p.kind == PlayerKind::Human
                                && p.device_id.as_deref() == Some(identity.device_id.as_str())
                        });
                    if !valid_seat {
                        // 原席位已被强制释放或移除：作废过期令牌并按新成员处理。
                        self.rejoin.revoke_token(token);
                    } else {
                        let (online, seat_status) = self
                            .lobby
                            .players
                            .iter()
                            .find(|p| p.pid == pid)
                            .map(|p| (p.online, p.seat))
                            .unwrap_or((false, SeatStatus::Reserved));
                        if online {
                            return Err(JoinRejectReason::RoleAlreadyActive);
                        }
                        // 仅“在座（Active）但因网络掉线离线”的回归算掉线重连；
                        // 主动退出/判负/被踢后的保留席位或 withdrawn 回归不算。
                        let network_reconnect = seat_status == SeatStatus::Active;
                        let events = self
                            .lobby
                            .player_reconnected(pid, now_ms)
                            .map_err(map_lobby_join_error)?;
                        let name = self
                            .lobby
                            .players
                            .iter()
                            .find(|p| p.pid == pid)
                            .map(|p| p.name.clone())
                            .unwrap_or_else(|| identity.name.clone());
                        return Ok(JoinGrant {
                            role: Role::Player,
                            pid: Some(pid),
                            sid: None,
                            name,
                            visibility: self.visibility(),
                            events,
                            rejoin_token: Some(token.to_owned()),
                            network_reconnect,
                        });
                    }
                }
                RejoinSeat::Spectator { sid } => {
                    let valid_seat = self
                        .lobby
                        .spectators
                        .iter()
                        .find(|s| s.sid == sid)
                        .is_some_and(|s| {
                            s.device_id.as_deref() == Some(identity.device_id.as_str())
                        });
                    if !valid_seat {
                        // 观众已主动退出/被移除：作废令牌并按新成员流程处理。
                        self.rejoin.revoke_token(token);
                    } else {
                        let online = self
                            .lobby
                            .spectators
                            .iter()
                            .find(|s| s.sid == sid)
                            .is_some_and(|s| s.online);
                        if online {
                            return Err(JoinRejectReason::RoleAlreadyActive);
                        }
                        // 原在房观众掉线重连：即使对局进行中且关闭中途观战，也恢复原 sid 与席位。
                        let events = self
                            .lobby
                            .spectator_reconnected(sid, now_ms)
                            .map_err(map_lobby_join_error)?;
                        let name = self
                            .lobby
                            .spectators
                            .iter()
                            .find(|s| s.sid == sid)
                            .map(|s| s.name.clone())
                            .unwrap_or_else(|| identity.name.clone());
                        return Ok(JoinGrant {
                            role: Role::Spectator,
                            pid: None,
                            sid: Some(sid),
                            name,
                            visibility: self.visibility(),
                            events,
                            rejoin_token: Some(token.to_owned()),
                            // 观众席位仅在网络掉线时保留且令牌有效（主动退出/被移除会作废令牌）。
                            network_reconnect: true,
                        });
                    }
                }
            }
        }
        self.join_new_member(identity, from_lobby_card, now_ms)
    }

    fn join_new_member(
        &mut self,
        identity: &AuthenticatedIdentity,
        from_lobby_card: bool,
        now_ms: u64,
    ) -> Result<JoinGrant, JoinRejectReason> {
        let role = identity.role;
        let device_id = identity.device_id.as_str();
        match role {
            Role::Player => {
                if self.lobby.phase != RoomPhase::Lobby {
                    return Err(JoinRejectReason::GameInProgress);
                }
                if self.lobby.series_locked {
                    return Err(JoinRejectReason::SeriesLocked);
                }
                if self.lobby.players.iter().any(|p| {
                    p.kind == PlayerKind::Human && p.device_id.as_deref() == Some(device_id)
                }) {
                    return Err(JoinRejectReason::RoleAlreadyActive);
                }
                if self.lobby.players.len() >= self.lobby.config.max_players as usize {
                    return Err(JoinRejectReason::RoomFull);
                }
            }
            Role::Spectator => {
                if self.lobby.phase == RoomPhase::Playing
                    && !self.lobby.config.allow_midgame_spectate
                {
                    return Err(JoinRejectReason::SpectateDisabled);
                }
                if self
                    .lobby
                    .spectators
                    .iter()
                    .any(|s| s.device_id.as_deref() == Some(device_id))
                {
                    return Err(JoinRejectReason::RoleAlreadyActive);
                }
                if self.lobby.spectators.len() >= self.lobby.config.max_spectators as usize {
                    return Err(JoinRejectReason::RoomFull);
                }
            }
        }

        let admission = self
            .admission
            .verify_join(
                role,
                identity.code6.as_deref(),
                identity.invite_ticket.as_deref(),
                from_lobby_card,
                now_ms,
                self.sig_algo,
                &self.host_pubkey_hex,
            )
            .map_err(|e| e.to_join_reject_reason())?;

        // 所有预检通过，入房必然成功；对应“成功发出 welcome”，此时才消耗玩家一次性票据。
        self.admission
            .commit_join(&admission, now_ms)
            .map_err(|e| e.to_join_reject_reason())?;

        let mut grant = match role {
            Role::Player => self
                .lobby
                .join_human(&identity.name, Some(identity.device_id.clone()), now_ms)
                .map(|(pid, events)| JoinGrant {
                    role,
                    pid: Some(pid),
                    sid: None,
                    name: self
                        .lobby
                        .players
                        .iter()
                        .find(|p| p.pid == pid)
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| identity.name.clone()),
                    visibility: self.visibility(),
                    events,
                    rejoin_token: None,
                    network_reconnect: false,
                }),
            Role::Spectator => self
                .lobby
                .join_spectator(&identity.name, Some(identity.device_id.clone()), now_ms)
                .map(|(sid, events)| JoinGrant {
                    role,
                    pid: None,
                    sid: Some(sid),
                    name: self
                        .lobby
                        .spectators
                        .iter()
                        .find(|s| s.sid == sid)
                        .map(|s| s.name.clone())
                        .unwrap_or_else(|| identity.name.clone()),
                    visibility: self.visibility(),
                    events,
                    rejoin_token: None,
                    network_reconnect: false,
                }),
        }
        .map_err(map_lobby_join_error)?;

        // 玩家与观众入房均签发绑定各自席位的重连令牌。
        let seat = match (grant.pid, grant.sid) {
            (Some(pid), _) => Some(RejoinSeat::Player { pid }),
            (_, Some(sid)) => Some(RejoinSeat::Spectator { sid }),
            _ => None,
        };
        if let Some(seat) = seat
            && let Ok(token) = self.rejoin.issue(seat, identity.device_id.clone())
        {
            grant.rejoin_token = Some(token);
        }
        Ok(grant)
    }

    /// 处理已认证观众的 `switch_role`（转为玩家）。
    ///
    /// 调用前须沿用当前连接完成 PoP/PSK 认证并校验 `switch_role.psk_proof`。
    /// 顺序按方案 v5.9 Q5 / v6.0 Q4：先查同设备在本房是否已持任一玩家席位，命中直接
    /// `role_already_active` 且不消耗票据；再查阶段、系列赛锁、席位与隐藏房一次性玩家票据。
    pub fn switch_spectator_to_player(
        &mut self,
        identity: &AuthenticatedIdentity,
        invite_ticket: Option<&str>,
        now_ms: u64,
    ) -> Result<SwitchGrant, SwitchRejectReason> {
        if identity.role != Role::Spectator {
            return Err(SwitchRejectReason::RoleNotSpectator);
        }
        let device_id = identity.device_id.as_str();
        let Some(sid) = self
            .lobby
            .spectators
            .iter()
            .find(|s| s.device_id.as_deref() == Some(device_id))
            .map(|s| s.sid)
        else {
            return Err(SwitchRejectReason::RoleNotSpectator);
        };
        if self
            .lobby
            .players
            .iter()
            .any(|p| p.kind == PlayerKind::Human && p.device_id.as_deref() == Some(device_id))
        {
            return Err(SwitchRejectReason::RoleAlreadyActive);
        }
        if self.lobby.phase != RoomPhase::Lobby {
            return Err(SwitchRejectReason::NotInLobby);
        }
        if self.lobby.host_frozen() {
            return Err(SwitchRejectReason::HostUnavailable);
        }
        if self.lobby.series_locked {
            return Err(SwitchRejectReason::SeriesLocked);
        }
        if self.lobby.players.len() >= self.lobby.config.max_players as usize {
            return Err(SwitchRejectReason::RoomFull);
        }

        let claim = self
            .admission
            .verify_switch_to_player(invite_ticket, now_ms, self.sig_algo, &self.host_pubkey_hex)
            .map_err(map_switch_admission_error)?;
        if let Some(claim) = &claim {
            // 全部校验已通过，转职必然成功，此处消耗一次性玩家票据。
            self.admission
                .consume_claim(claim, now_ms)
                .map_err(map_switch_admission_error)?;
        }
        let (pid, events) = self
            .lobby
            .switch_spectator_to_player(sid, now_ms)
            .map_err(map_lobby_switch_error)?;
        // 转职成功：原观战令牌立即失效，为新玩家席位签发新的重连令牌。
        self.rejoin.revoke(RejoinSeat::Spectator { sid });
        let rejoin_token = self
            .rejoin
            .issue(RejoinSeat::Player { pid }, identity.device_id.clone())
            .ok();
        let name = self
            .lobby
            .players
            .iter()
            .find(|p| p.pid == pid)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| identity.name.clone());
        Ok(SwitchGrant {
            pid,
            name,
            visibility: self.visibility(),
            events,
            rejoin_token,
        })
    }

    /// 由已认证连接身份推导邀请请求者视图（按 `device_id` 在房成员/房主判定）。
    pub fn requester_for(&self, identity: &AuthenticatedIdentity) -> InviteRequester {
        let device_id = identity.device_id.as_str();
        let is_host = self.lobby.players.iter().any(|p| {
            p.is_host && p.kind == PlayerKind::Human && p.device_id.as_deref() == Some(device_id)
        });
        let is_member = self
            .lobby
            .players
            .iter()
            .any(|p| p.kind == PlayerKind::Human && p.device_id.as_deref() == Some(device_id))
            || self
                .lobby
                .spectators
                .iter()
                .any(|s| s.device_id.as_deref() == Some(device_id));
        InviteRequester {
            member_key: identity.device_id.clone(),
            is_host,
            is_member,
        }
    }

    /// 签发邀请（使用房主长期身份签名；权限、5 秒频控与“对局中”判定均在此统一处理）。
    pub fn issue_invite(
        &mut self,
        host_identity: &DeviceIdentity,
        requester: &InviteRequester,
        target_role: Role,
        psk: &str,
        now_ms: u64,
    ) -> Result<IssuedInvite, AdmissionError> {
        let playing = self.lobby.phase == RoomPhase::Playing;
        self.admission.issue_invite(
            host_identity,
            self.sig_algo,
            requester,
            target_role,
            psk,
            playing,
            now_ms,
        )
    }

    /// 以已认证请求者身份签发邀请（先由 [`Self::requester_for`] 判定在房成员/房主）。
    pub fn issue_invite_for(
        &mut self,
        host_identity: &DeviceIdentity,
        requester_identity: &AuthenticatedIdentity,
        target_role: Role,
        psk: &str,
        now_ms: u64,
    ) -> Result<IssuedInvite, AdmissionError> {
        let requester = self.requester_for(requester_identity);
        self.issue_invite(host_identity, &requester, target_role, psk, now_ms)
    }
}

fn map_lobby_join_error(err: LobbyError) -> JoinRejectReason {
    match err {
        LobbyError::NotInLobby => JoinRejectReason::GameInProgress,
        LobbyError::SeriesLocked => JoinRejectReason::SeriesLocked,
        LobbyError::RoomFull => JoinRejectReason::RoomFull,
        LobbyError::SpectateDisabled => JoinRejectReason::SpectateDisabled,
        LobbyError::RoleAlreadyActive => JoinRejectReason::RoleAlreadyActive,
        // 以下分支已由 admit_hello 的预检拦截，保留防御性映射。
        _ => JoinRejectReason::BadCode,
    }
}

fn map_switch_admission_error(err: AdmissionError) -> SwitchRejectReason {
    match err {
        AdmissionError::InviteUsed | AdmissionError::Invite(crate::invite::InviteError::Used) => {
            SwitchRejectReason::InviteUsed
        }
        _ => SwitchRejectReason::InviteRequired,
    }
}

fn map_lobby_switch_error(err: LobbyError) -> SwitchRejectReason {
    match err {
        LobbyError::NotInLobby => SwitchRejectReason::NotInLobby,
        LobbyError::HostUnavailable => SwitchRejectReason::HostUnavailable,
        LobbyError::SeriesLocked => SwitchRejectReason::SeriesLocked,
        LobbyError::RoomFull => SwitchRejectReason::RoomFull,
        LobbyError::RoleAlreadyActive => SwitchRejectReason::RoleAlreadyActive,
        // 观众不存在/不是观众及已被预检拦截的异常。
        _ => SwitchRejectReason::RoleNotSpectator,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admission::RoomAdmissionConfig;
    use crate::lobby::{RoomConfig, SeatStatus};

    const NOW: u64 = 3_000_000;
    const ROOM: &str = "ABCDEF";
    const SPEC: &str = "GHJKLM";
    const PSK: &str = "AB12CD";

    fn host_pubkey_hex(identity: &DeviceIdentity) -> String {
        identity
            .public_keys()
            .ed25519
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn host_requester() -> InviteRequester {
        InviteRequester {
            member_key: "host-device".to_owned(),
            is_host: true,
            is_member: true,
        }
    }

    fn session_with(
        admission_cfg: RoomAdmissionConfig,
        room_cfg: RoomConfig,
    ) -> (DeviceIdentity, RoomSession) {
        let host = DeviceIdentity::generate().unwrap();
        let lobby = Lobby::new(room_cfg, "room-1", "房主", Some(host.device_id())).unwrap();
        let admission = RoomAdmission::new(admission_cfg).unwrap();
        let pk = host_pubkey_hex(&host);
        let session = RoomSession::new(lobby, admission, SigAlgo::Ed25519, pk);
        (host, session)
    }

    fn session(visibility: Visibility, room_cfg: RoomConfig) -> (DeviceIdentity, RoomSession) {
        session_with(RoomAdmissionConfig::new(visibility, ROOM, SPEC), room_cfg)
    }

    fn identity(
        device: &DeviceIdentity,
        role: Role,
        name: &str,
        code6: Option<&str>,
        invite_ticket: Option<&str>,
    ) -> AuthenticatedIdentity {
        AuthenticatedIdentity {
            role,
            name: name.to_owned(),
            device_id: device.device_id(),
            sig_algo: SigAlgo::Ed25519,
            device_pubkey: device.public_keys().ed25519.to_vec(),
            code6: code6.map(str::to_owned),
            invite_ticket: invite_ticket.map(str::to_owned),
            rejoin_token: None,
        }
    }

    #[test]
    fn public_and_private_join_paths() {
        let (_host, mut public) = session(Visibility::Public, RoomConfig::default());
        let guest = DeviceIdentity::generate().unwrap();
        let grant = public
            .admit_hello(
                &identity(&guest, Role::Player, "甲", Some(ROOM), None),
                false,
                NOW,
            )
            .unwrap();
        assert_eq!(grant.pid, Some(2));
        assert_eq!(grant.role, Role::Player);
        assert_eq!(grant.visibility, Visibility::Public);
        assert_eq!(grant.name, "甲");
        assert!(matches!(
            grant.events.first(),
            Some(LobbyEvent::MemberJoined { pid: 2, .. })
        ));

        // 公开房大厅卡片可省略 6 位码（仅需已通过口令认证）。
        let card_guest = DeviceIdentity::generate().unwrap();
        let card = public
            .admit_hello(
                &identity(&card_guest, Role::Spectator, "乙", None, None),
                true,
                NOW + 1,
            )
            .unwrap();
        assert_eq!(card.sid, Some(1));

        // 普通远程加入填错码。
        let wrong = DeviceIdentity::generate().unwrap();
        assert_eq!(
            public.admit_hello(
                &identity(&wrong, Role::Player, "丙", Some(SPEC), None),
                false,
                NOW + 2
            ),
            Err(JoinRejectReason::BadCode)
        );
        assert_eq!(public.lobby().players.len(), 2);

        let (_host2, mut private) = session(Visibility::Private, RoomConfig::default());
        let guest2 = DeviceIdentity::generate().unwrap();
        let ok = private
            .admit_hello(
                &identity(&guest2, Role::Player, "丁", Some(ROOM), None),
                false,
                NOW,
            )
            .unwrap();
        assert_eq!(ok.pid, Some(2));

        let card_guest2 = DeviceIdentity::generate().unwrap();
        assert_eq!(
            private.admit_hello(
                &identity(&card_guest2, Role::Player, "戊", None, None),
                true,
                NOW + 1
            ),
            Err(JoinRejectReason::InviteRequired)
        );
        let no_code = DeviceIdentity::generate().unwrap();
        assert_eq!(
            private.admit_hello(
                &identity(&no_code, Role::Player, "己", None, None),
                false,
                NOW + 2
            ),
            Err(JoinRejectReason::BadCode)
        );
    }

    #[test]
    fn hidden_invite_ticket_is_consumed_only_on_success() {
        let (host, mut room) = session(Visibility::Hidden, RoomConfig::default());
        let guest = DeviceIdentity::generate().unwrap();
        // 隐藏房直接输入房间号被拒。
        assert_eq!(
            room.admit_hello(
                &identity(&guest, Role::Player, "甲", Some(ROOM), None),
                false,
                NOW
            ),
            Err(JoinRejectReason::InviteRequired)
        );

        let issued = room
            .issue_invite(&host, &host_requester(), Role::Player, PSK, NOW + 10)
            .unwrap();
        let token = issued.token();

        // 码填错：失败且不消耗玩家一次性票据、不改大厅。
        assert_eq!(
            room.admit_hello(
                &identity(&guest, Role::Player, "甲", Some(SPEC), Some(&token)),
                false,
                NOW + 20
            ),
            Err(JoinRejectReason::BadCode)
        );
        assert_eq!(room.lobby().players.len(), 1);

        // 正确持票（链接省略 6 位码，由票据补全）。
        let grant = room
            .admit_hello(
                &identity(&guest, Role::Player, "甲", None, Some(&token)),
                false,
                NOW + 30,
            )
            .unwrap();
        assert_eq!(grant.pid, Some(2));
        assert_eq!(grant.visibility, Visibility::Hidden);
        assert_eq!(room.lobby().players.len(), 2);

        // 同一张玩家票据再次使用被拒。
        let guest2 = DeviceIdentity::generate().unwrap();
        assert_eq!(
            room.admit_hello(
                &identity(&guest2, Role::Player, "乙", None, Some(&token)),
                false,
                NOW + 40
            ),
            Err(JoinRejectReason::InviteUsed)
        );
        assert_eq!(room.lobby().players.len(), 2);
    }

    #[test]
    fn hidden_spectator_ticket_reusable_and_switch_requires_player_ticket() {
        let (host, mut room) = session(Visibility::Hidden, RoomConfig::default());
        let spec_issued = room
            .issue_invite(&host, &host_requester(), Role::Spectator, PSK, NOW)
            .unwrap();
        let spec_token = spec_issued.token();

        let watcher_a = DeviceIdentity::generate().unwrap();
        let watcher_b = DeviceIdentity::generate().unwrap();
        let a = room
            .admit_hello(
                &identity(&watcher_a, Role::Spectator, "观1", None, Some(&spec_token)),
                false,
                NOW + 10,
            )
            .unwrap();
        assert_eq!(a.sid, Some(1));
        // 观战票据有效期内可复用。
        let b = room
            .admit_hello(
                &identity(&watcher_b, Role::Spectator, "观2", None, Some(&spec_token)),
                false,
                NOW + 11,
            )
            .unwrap();
        assert_eq!(b.sid, Some(2));

        let spectator_identity = identity(&watcher_a, Role::Spectator, "观1", None, None);
        assert_eq!(
            room.switch_spectator_to_player(&spectator_identity, None, NOW + 20),
            Err(SwitchRejectReason::InviteRequired)
        );
        assert_eq!(room.lobby().spectators.len(), 2);

        let player_issued = room
            .issue_invite(&host, &host_requester(), Role::Player, PSK, NOW + 5_000)
            .unwrap();
        let player_token = player_issued.token();
        let switched = room
            .switch_spectator_to_player(&spectator_identity, Some(&player_token), NOW + 5_010)
            .unwrap();
        assert_eq!(switched.pid, 2);
        assert!(matches!(
            switched.events.first(),
            Some(LobbyEvent::MemberSwitched {
                sid: 1,
                new_pid: 2,
                ..
            })
        ));
        assert_eq!(room.lobby().spectators.len(), 1);
        assert_eq!(room.lobby().spectators[0].sid, 2);

        // 已消耗的玩家票据不能给另一名观众转职。
        let spectator_b = identity(&watcher_b, Role::Spectator, "观2", None, None);
        assert_eq!(
            room.switch_spectator_to_player(&spectator_b, Some(&player_token), NOW + 5_020),
            Err(SwitchRejectReason::InviteUsed)
        );
        assert_eq!(room.lobby().spectators.len(), 1);
    }

    #[test]
    fn private_room_spectator_switches_without_ticket() {
        let (_host, mut room) = session(Visibility::Private, RoomConfig::default());
        let guest = DeviceIdentity::generate().unwrap();
        let joined = room
            .admit_hello(
                &identity(&guest, Role::Spectator, "观", Some(SPEC), None),
                false,
                NOW,
            )
            .unwrap();
        assert_eq!(joined.sid, Some(1));

        let spectator_identity = identity(&guest, Role::Spectator, "观", None, None);
        let switched = room
            .switch_spectator_to_player(&spectator_identity, None, NOW + 1)
            .unwrap();
        assert_eq!(switched.pid, 2);
        assert!(room.lobby().spectators.is_empty());
        assert_eq!(room.lobby().players.len(), 2);

        // 不在房观众身份。
        let outsider = DeviceIdentity::generate().unwrap();
        assert_eq!(
            room.switch_spectator_to_player(
                &identity(&outsider, Role::Spectator, "路人", None, None),
                None,
                NOW + 2
            ),
            Err(SwitchRejectReason::RoleNotSpectator)
        );
    }

    #[test]
    fn switch_checks_same_device_player_before_consuming_ticket() {
        let (host, mut room) = session(Visibility::Hidden, RoomConfig::default());
        let guest = DeviceIdentity::generate().unwrap();

        let player_issued = room
            .issue_invite(&host, &host_requester(), Role::Player, PSK, NOW)
            .unwrap();
        let played = room
            .admit_hello(
                &identity(
                    &guest,
                    Role::Player,
                    "双身份",
                    None,
                    Some(&player_issued.token()),
                ),
                false,
                NOW + 1,
            )
            .unwrap();
        assert_eq!(played.pid, Some(2));

        // 同一设备还能有一个观众身份（同设备最多一玩家 + 一观众）。
        let spec_issued = room
            .issue_invite(&host, &host_requester(), Role::Spectator, PSK, NOW + 5_000)
            .unwrap();
        let watched = room
            .admit_hello(
                &identity(
                    &guest,
                    Role::Spectator,
                    "双身份",
                    None,
                    Some(&spec_issued.token()),
                ),
                false,
                NOW + 5_010,
            )
            .unwrap();
        assert_eq!(watched.sid, Some(1));

        let fresh = room
            .issue_invite(&host, &host_requester(), Role::Player, PSK, NOW + 10_000)
            .unwrap();
        let fresh_token = fresh.token();
        let spectator_identity = identity(&guest, Role::Spectator, "双身份", None, None);
        assert_eq!(
            room.switch_spectator_to_player(&spectator_identity, Some(&fresh_token), NOW + 10_010),
            Err(SwitchRejectReason::RoleAlreadyActive)
        );
        // 冲突失败不消耗票据：另一台设备仍可用同一票据入房。
        let other = DeviceIdentity::generate().unwrap();
        let joined = room
            .admit_hello(
                &identity(&other, Role::Player, "新玩家", None, Some(&fresh_token)),
                false,
                NOW + 10_020,
            )
            .unwrap();
        assert_eq!(joined.pid, Some(3));
        assert_eq!(room.lobby().spectators.len(), 1);
    }

    #[test]
    fn join_gate_phase_series_capacity_and_duplicate_role() {
        let cfg = RoomConfig {
            max_players: 2,
            max_spectators: 1,
            allow_midgame_spectate: false,
            ..RoomConfig::default()
        };
        let (_host, mut room) = session(Visibility::Public, cfg);
        let guest_a = DeviceIdentity::generate().unwrap();
        let guest_b = DeviceIdentity::generate().unwrap();
        let watcher = DeviceIdentity::generate().unwrap();
        let watcher_b = DeviceIdentity::generate().unwrap();

        room.admit_hello(
            &identity(&guest_a, Role::Player, "甲", Some(ROOM), None),
            false,
            NOW,
        )
        .unwrap();
        assert_eq!(
            room.admit_hello(
                &identity(&guest_b, Role::Player, "乙", Some(ROOM), None),
                false,
                NOW + 1
            ),
            Err(JoinRejectReason::RoomFull)
        );
        let watcher_joined = room
            .admit_hello(
                &identity(&watcher, Role::Spectator, "观", Some(SPEC), None),
                false,
                NOW + 2,
            )
            .unwrap();
        assert_eq!(watcher_joined.sid, Some(1));
        assert_eq!(
            room.admit_hello(
                &identity(&watcher_b, Role::Spectator, "观2", Some(SPEC), None),
                false,
                NOW + 3
            ),
            Err(JoinRejectReason::RoomFull)
        );

        // 同设备同角色重复认证入房。
        assert_eq!(
            room.admit_hello(
                &identity(&guest_a, Role::Player, "甲", Some(ROOM), None),
                false,
                NOW + 4
            ),
            Err(JoinRejectReason::RoleAlreadyActive)
        );
        assert_eq!(
            room.admit_hello(
                &identity(&watcher, Role::Spectator, "观", Some(SPEC), None),
                false,
                NOW + 5
            ),
            Err(JoinRejectReason::RoleAlreadyActive)
        );

        // 对局中：新玩家 game_in_progress；关闭中途观战时新观众 spectate_disabled。
        room.lobby_mut().phase = RoomPhase::Playing;
        let late_player = DeviceIdentity::generate().unwrap();
        assert_eq!(
            room.admit_hello(
                &identity(&late_player, Role::Player, "迟", Some(ROOM), None),
                false,
                NOW + 6
            ),
            Err(JoinRejectReason::GameInProgress)
        );
        let late_watcher = DeviceIdentity::generate().unwrap();
        assert_eq!(
            room.admit_hello(
                &identity(&late_watcher, Role::Spectator, "迟观", Some(SPEC), None),
                false,
                NOW + 7
            ),
            Err(JoinRejectReason::SpectateDisabled)
        );

        // 等待大厅但系列赛锁定：新玩家 series_locked。
        room.lobby_mut().phase = RoomPhase::Lobby;
        room.lobby_mut().series_locked = true;
        assert_eq!(
            room.admit_hello(
                &identity(&guest_b, Role::Player, "乙", Some(ROOM), None),
                false,
                NOW + 8
            ),
            Err(JoinRejectReason::SeriesLocked)
        );
    }

    #[test]
    fn invite_permissions_rate_limit_and_playing_phase() {
        let (host, mut room) = session(Visibility::Public, RoomConfig::default());
        let member = DeviceIdentity::generate().unwrap();
        room.admit_hello(
            &identity(&member, Role::Player, "成员", Some(ROOM), None),
            false,
            NOW,
        )
        .unwrap();
        let member_identity = identity(&member, Role::Player, "成员", None, None);

        let first = room
            .issue_invite_for(&host, &member_identity, Role::Player, PSK, NOW + 100)
            .unwrap();
        assert_eq!(first.role(), Role::Player);
        assert_eq!(first.code6(), ROOM);

        // 5 秒频控（玩家/观战合并计数）。
        assert_eq!(
            room.issue_invite_for(&host, &member_identity, Role::Spectator, PSK, NOW + 600),
            Err(AdmissionError::InviteRateLimited {
                retry_after_ms: 4_500
            })
        );
        let second = room
            .issue_invite_for(&host, &member_identity, Role::Spectator, PSK, NOW + 5_100)
            .unwrap();
        assert_eq!(second.role(), Role::Spectator);
        assert_eq!(second.code6(), SPEC);

        // 非在房成员不能签发。
        let outsider = DeviceIdentity::generate().unwrap();
        assert_eq!(
            room.issue_invite_for(
                &host,
                &identity(&outsider, Role::Player, "外人", None, None),
                Role::Player,
                PSK,
                NOW + 10_200
            ),
            Err(AdmissionError::InviteNotPermitted)
        );

        // 对局中：非房主不能发任何邀请，房主只能发观战邀请。
        room.lobby_mut().phase = RoomPhase::Playing;
        assert_eq!(
            room.issue_invite_for(&host, &member_identity, Role::Spectator, PSK, NOW + 11_000),
            Err(AdmissionError::InviteNotPermitted)
        );
        assert_eq!(
            room.issue_invite_for(&host, &member_identity, Role::Player, PSK, NOW + 12_000),
            Err(AdmissionError::InviteNotPermitted)
        );
        let host_identity = identity(&host, Role::Player, "房主", None, None);
        let host_spec = room
            .issue_invite_for(&host, &host_identity, Role::Spectator, PSK, NOW + 13_000)
            .unwrap();
        assert_eq!(host_spec.role(), Role::Spectator);
        assert_eq!(
            room.issue_invite_for(&host, &host_identity, Role::Player, PSK, NOW + 19_000),
            Err(AdmissionError::InviteNotPermitted)
        );
    }

    #[test]
    fn member_invite_disabled_leaves_only_host_able_to_invite() {
        let mut admission_cfg = RoomAdmissionConfig::new(Visibility::Private, ROOM, SPEC);
        admission_cfg.allow_member_invite = false;
        let (host, mut room) = session_with(admission_cfg, RoomConfig::default());
        let member = DeviceIdentity::generate().unwrap();
        room.admit_hello(
            &identity(&member, Role::Player, "成员", Some(ROOM), None),
            false,
            NOW,
        )
        .unwrap();
        let member_identity = identity(&member, Role::Player, "成员", None, None);
        assert_eq!(
            room.issue_invite_for(&host, &member_identity, Role::Player, PSK, NOW + 100),
            Err(AdmissionError::InviteNotPermitted)
        );
        let host_identity = identity(&host, Role::Player, "房主", None, None);
        assert!(
            room.issue_invite_for(&host, &host_identity, Role::Player, PSK, NOW + 100)
                .is_ok()
        );
    }

    #[test]
    fn new_player_gets_rejoin_token_and_recovers_seat_in_hidden_room() {
        let (host, mut room) = session(Visibility::Hidden, RoomConfig::default());
        let guest = DeviceIdentity::generate().unwrap();
        let issued = room
            .issue_invite(&host, &host_requester(), Role::Player, PSK, NOW)
            .unwrap();
        let joined = room
            .admit_hello(
                &identity(&guest, Role::Player, "甲", None, Some(&issued.token())),
                false,
                NOW + 1,
            )
            .unwrap();
        let token = joined.rejoin_token.clone().expect("玩家入房应签发重连令牌");
        assert!(crate::rejoin::rejoin_token_format_ok(&token));
        assert_eq!(
            room.rejoin().resolve(&token, &guest.device_id()),
            Some(RejoinSeat::Player { pid: 2 })
        );

        // 网络掉线进入离线等待；系列赛锁定期间仍可凭原令牌回原席，且不需要新的隐藏房邀请。
        room.lobby_mut().player_disconnected(2, NOW + 10).unwrap();
        room.lobby_mut().series_locked = true;
        let mut rejoin_identity = identity(&guest, Role::Player, "改名无效", None, None);
        rejoin_identity.rejoin_token = Some(token.clone());
        let rejoined = room.admit_hello(&rejoin_identity, false, NOW + 20).unwrap();
        assert_eq!(rejoined.pid, Some(2));
        assert_eq!(rejoined.name, "甲");
        assert_eq!(rejoined.rejoin_token.as_deref(), Some(token.as_str()));
        let seat = room.lobby().players.iter().find(|p| p.pid == 2).unwrap();
        assert!(seat.online);
        assert_eq!(seat.seat, SeatStatus::Active);
        assert_eq!(room.lobby().players.len(), 2);

        // 主动退出后为保留席位（ready 清零）；凭同一令牌回来恢复原 pid，需重新 ready。
        room.lobby_mut().series_locked = false;
        room.lobby_mut().withdraw_player(2, NOW + 30).unwrap();
        let restored = room.admit_hello(&rejoin_identity, false, NOW + 40).unwrap();
        assert_eq!(restored.pid, Some(2));
        let seat = room.lobby().players.iter().find(|p| p.pid == 2).unwrap();
        assert!(seat.online);
        assert_eq!(seat.seat, SeatStatus::Active);
        assert!(!seat.ready);
        assert_eq!(restored.rejoin_token.as_deref(), Some(token.as_str()));
        // 令牌重连成功后继续保留，可再次使用。
        assert_eq!(
            room.rejoin().resolve(&token, &guest.device_id()),
            Some(RejoinSeat::Player { pid: 2 })
        );
    }

    #[test]
    fn invalid_or_other_device_rejoin_token_falls_back_to_new_member() {
        let (_host, mut room) = session(Visibility::Public, RoomConfig::default());
        let victim = DeviceIdentity::generate().unwrap();
        let joined = room
            .admit_hello(
                &identity(&victim, Role::Player, "原玩家", Some(ROOM), None),
                false,
                NOW,
            )
            .unwrap();
        let victim_pid = joined.pid.unwrap();
        let victim_token = joined.rejoin_token.clone().unwrap();
        room.lobby_mut()
            .player_disconnected(victim_pid, NOW + 10)
            .unwrap();

        // 另一台设备拿到同一令牌也不能恢复原席，按新玩家入房并拿到自己的新令牌。
        let attacker = DeviceIdentity::generate().unwrap();
        let mut attacker_identity = identity(&attacker, Role::Player, "新玩家", Some(ROOM), None);
        attacker_identity.rejoin_token = Some(victim_token.clone());
        let attacker_grant = room
            .admit_hello(&attacker_identity, false, NOW + 20)
            .unwrap();
        assert_eq!(attacker_grant.pid, Some(3));
        assert_ne!(
            attacker_grant.rejoin_token.as_deref(),
            Some(victim_token.as_str())
        );

        // 原设备仍可用自己的令牌回原席。
        let mut victim_identity = identity(&victim, Role::Player, "原玩家", None, None);
        victim_identity.rejoin_token = Some(victim_token.clone());
        let restored = room.admit_hello(&victim_identity, false, NOW + 30).unwrap();
        assert_eq!(restored.pid, Some(victim_pid));
        assert!(
            room.lobby()
                .players
                .iter()
                .find(|p| p.pid == victim_pid)
                .unwrap()
                .online
        );

        // 伪造令牌在隐藏房按新玩家处理：没有新邀请返回 invite_required。
        let (_host2, mut hidden) = session(Visibility::Hidden, RoomConfig::default());
        let guest = DeviceIdentity::generate().unwrap();
        let mut forged = identity(&guest, Role::Player, "伪造", None, None);
        forged.rejoin_token = Some(format!("rj1:{}", "0".repeat(64)));
        assert_eq!(
            hidden.admit_hello(&forged, false, NOW),
            Err(JoinRejectReason::InviteRequired)
        );
        assert_eq!(hidden.lobby().players.len(), 1);
    }

    #[test]
    fn valid_rejoin_token_while_player_online_is_rejected_without_duplicate() {
        let (_host, mut room) = session(Visibility::Public, RoomConfig::default());
        let guest = DeviceIdentity::generate().unwrap();
        let joined = room
            .admit_hello(
                &identity(&guest, Role::Player, "甲", Some(ROOM), None),
                false,
                NOW,
            )
            .unwrap();
        let token = joined.rejoin_token.unwrap();
        let mut again = identity(&guest, Role::Player, "甲", Some(ROOM), None);
        again.rejoin_token = Some(token);
        assert_eq!(
            room.admit_hello(&again, false, NOW + 1),
            Err(JoinRejectReason::RoleAlreadyActive)
        );
        assert_eq!(room.lobby().players.len(), 2);
        assert!(
            room.lobby()
                .players
                .iter()
                .find(|p| p.pid == 2)
                .unwrap()
                .online
        );
    }

    #[test]
    fn stale_rejoin_token_after_force_release_is_revoked_and_new_join_gets_new_token() {
        let (_host, mut room) = session(Visibility::Public, RoomConfig::default());
        let guest = DeviceIdentity::generate().unwrap();
        let other = DeviceIdentity::generate().unwrap();
        let joined = room
            .admit_hello(
                &identity(&guest, Role::Player, "甲", Some(ROOM), None),
                false,
                NOW,
            )
            .unwrap();
        let old_pid = joined.pid.unwrap();
        let old_token = joined.rejoin_token.clone().unwrap();
        room.admit_hello(
            &identity(&other, Role::Player, "乙", Some(ROOM), None),
            false,
            NOW + 1,
        )
        .unwrap();
        room.lobby_mut()
            .player_disconnected(old_pid, NOW + 2)
            .unwrap();
        room.lobby_mut()
            .force_release_seat(1, old_pid, false, NOW + 3)
            .unwrap();

        let mut identity_with_old = identity(&guest, Role::Player, "甲", Some(ROOM), None);
        identity_with_old.rejoin_token = Some(old_token.clone());
        assert_eq!(
            room.rejoin().resolve(&old_token, &guest.device_id()),
            Some(RejoinSeat::Player { pid: old_pid })
        );
        let new_grant = room
            .admit_hello(&identity_with_old, false, NOW + 4)
            .unwrap();
        assert_ne!(new_grant.pid, Some(old_pid));
        let new_token = new_grant.rejoin_token.clone().unwrap();
        assert_ne!(new_token, old_token);
        assert_eq!(room.rejoin().resolve(&old_token, &guest.device_id()), None);
        assert_eq!(
            room.rejoin().resolve(&new_token, &guest.device_id()),
            Some(RejoinSeat::Player {
                pid: new_grant.pid.unwrap()
            })
        );
    }

    #[test]
    fn spectator_gets_token_and_recovers_seat_when_midgame_spectate_disabled() {
        let cfg = RoomConfig {
            allow_midgame_spectate: false,
            ..RoomConfig::default()
        };
        let (_host, mut room) = session(Visibility::Public, cfg);
        let guest = DeviceIdentity::generate().unwrap();
        let joined = room
            .admit_hello(
                &identity(&guest, Role::Spectator, "观", Some(SPEC), None),
                false,
                NOW,
            )
            .unwrap();
        let sid = joined.sid.expect("观众入房应分配 sid");
        let token = joined.rejoin_token.clone().expect("观众入房应签发重连令牌");
        assert!(crate::rejoin::rejoin_token_format_ok(&token));
        assert_eq!(
            room.rejoin().resolve(&token, &guest.device_id()),
            Some(RejoinSeat::Spectator { sid })
        );

        // 观众掉线：保留席位但标记离线。
        room.lobby_mut()
            .spectator_disconnected(sid, NOW + 10)
            .unwrap();
        assert!(!room.lobby().spectators[0].online);
        // 不带令牌按新观众处理，同设备同角色被拒。
        assert_eq!(
            room.admit_hello(
                &identity(&guest, Role::Spectator, "观", Some(SPEC), None),
                false,
                NOW + 11
            ),
            Err(JoinRejectReason::RoleAlreadyActive)
        );

        // 开局且关闭中途观战：原在房观众仍可凭令牌恢复原 sid 与昵称。
        room.lobby_mut()
            .add_ai(
                crate::lobby::HOST_PID,
                crate::lobby::AiDifficulty::Easy,
                NOW + 20,
            )
            .unwrap();
        room.lobby_mut()
            .start_manual(crate::lobby::HOST_PID, NOW + 21)
            .unwrap();
        assert_eq!(room.lobby().phase, RoomPhase::Playing);
        let mut again = identity(&guest, Role::Spectator, "改名无效", Some(SPEC), None);
        again.rejoin_token = Some(token.clone());
        let restored = room.admit_hello(&again, false, NOW + 30).unwrap();
        assert_eq!(restored.role, Role::Spectator);
        assert_eq!(restored.sid, Some(sid));
        assert_eq!(restored.pid, None);
        assert_eq!(restored.name, "观");
        assert_eq!(restored.rejoin_token.as_deref(), Some(token.as_str()));
        assert!(room.lobby().spectators[0].online);
        assert_eq!(room.lobby().spectators.len(), 1);

        // 新观众在对局中且关闭中途观战时仍被拒。
        let late = DeviceIdentity::generate().unwrap();
        assert_eq!(
            room.admit_hello(
                &identity(&late, Role::Spectator, "迟到", Some(SPEC), None),
                false,
                NOW + 31
            ),
            Err(JoinRejectReason::SpectateDisabled)
        );
    }

    #[test]
    fn spectator_online_token_rejected_and_leave_revokes_token() {
        let (_host, mut room) = session(Visibility::Public, RoomConfig::default());
        let guest = DeviceIdentity::generate().unwrap();
        let joined = room
            .admit_hello(
                &identity(&guest, Role::Spectator, "观", Some(SPEC), None),
                false,
                NOW,
            )
            .unwrap();
        let sid = joined.sid.unwrap();
        let old_token = joined.rejoin_token.clone().unwrap();

        // 观众仍在线：携带自己的令牌重连返回 role_already_active，不产生重复席位。
        let mut online_again = identity(&guest, Role::Spectator, "观", Some(SPEC), None);
        online_again.rejoin_token = Some(old_token.clone());
        assert_eq!(
            room.admit_hello(&online_again, false, NOW + 1),
            Err(JoinRejectReason::RoleAlreadyActive)
        );
        assert_eq!(room.lobby().spectators.len(), 1);

        // 主动退出：移除席位并作废旧令牌；旧令牌再入按新观众分配新 sid 与新令牌。
        room.leave_spectator(sid, NOW + 2).unwrap();
        assert!(room.lobby().spectators.is_empty());
        assert_eq!(room.rejoin().resolve(&old_token, &guest.device_id()), None);

        let mut stale = identity(&guest, Role::Spectator, "观", Some(SPEC), None);
        stale.rejoin_token = Some(old_token.clone());
        let new_grant = room.admit_hello(&stale, false, NOW + 3).unwrap();
        let new_sid = new_grant.sid.unwrap();
        assert_ne!(new_sid, sid);
        let new_token = new_grant.rejoin_token.clone().unwrap();
        assert_ne!(new_token, old_token);
        assert_eq!(
            room.rejoin().resolve(&new_token, &guest.device_id()),
            Some(RejoinSeat::Spectator { sid: new_sid })
        );
    }

    #[test]
    fn switch_spectator_to_player_rotates_rejoin_token() {
        let (_host, mut room) = session(Visibility::Private, RoomConfig::default());
        let guest = DeviceIdentity::generate().unwrap();
        let joined = room
            .admit_hello(
                &identity(&guest, Role::Spectator, "观", Some(SPEC), None),
                false,
                NOW,
            )
            .unwrap();
        let sid = joined.sid.unwrap();
        let old_token = joined.rejoin_token.clone().unwrap();

        let spectator_identity = identity(&guest, Role::Spectator, "观", None, None);
        let switched = room
            .switch_spectator_to_player(&spectator_identity, None, NOW + 1)
            .unwrap();
        let pid = switched.pid;
        let new_token = switched
            .rejoin_token
            .clone()
            .expect("转职后应签发玩家重连令牌");
        assert_ne!(new_token, old_token);
        assert_eq!(room.rejoin().resolve(&old_token, &guest.device_id()), None);
        assert_eq!(
            room.rejoin().resolve(&new_token, &guest.device_id()),
            Some(RejoinSeat::Player { pid })
        );
        assert!(room.lobby().spectators.is_empty());
        assert_eq!(room.rejoin().token_for(RejoinSeat::Spectator { sid }), None);
    }

    #[test]
    fn join_grant_marks_network_reconnect_only_for_disconnect_recovery() {
        let (_host, mut room) = session(Visibility::Public, RoomConfig::default());

        let guest = DeviceIdentity::generate().unwrap();
        let mut player_id = identity(&guest, Role::Player, "甲", Some(ROOM), None);
        let joined = room.admit_hello(&player_id, false, NOW).unwrap();
        assert!(!joined.network_reconnect);
        let pid = joined.pid.unwrap();
        let token = joined.rejoin_token.clone().unwrap();

        // 在座玩家网络掉线后凭原令牌恢复：标记为掉线重连（可补发大厅最近 40 条）。
        room.lobby_mut().player_disconnected(pid, NOW + 1).unwrap();
        player_id.rejoin_token = Some(token.clone());
        let reconnected = room.admit_hello(&player_id, false, NOW + 2).unwrap();
        assert!(reconnected.network_reconnect);
        assert_eq!(reconnected.pid, Some(pid));

        // 主动退出/判负后保留席位（离线）凭原令牌回原席：不算掉线重连，不补发。
        room.lobby_mut().player_disconnected(pid, NOW + 3).unwrap();
        room.lobby_mut().withdraw_player(pid, NOW + 4).unwrap();
        let reserved_back = room.admit_hello(&player_id, false, NOW + 5).unwrap();
        assert!(!reserved_back.network_reconnect);
        assert_eq!(reserved_back.pid, Some(pid));

        // 观众网络掉线后凭原令牌恢复：标记为掉线重连。
        let guest2 = DeviceIdentity::generate().unwrap();
        let mut spectator_id = identity(&guest2, Role::Spectator, "观", Some(SPEC), None);
        let joined_spec = room.admit_hello(&spectator_id, false, NOW + 6).unwrap();
        assert!(!joined_spec.network_reconnect);
        let sid = joined_spec.sid.unwrap();
        room.lobby_mut()
            .spectator_disconnected(sid, NOW + 7)
            .unwrap();
        spectator_id.rejoin_token = joined_spec.rejoin_token.clone();
        let spec_back = room.admit_hello(&spectator_id, false, NOW + 8).unwrap();
        assert!(spec_back.network_reconnect);
        assert_eq!(spec_back.sid, Some(sid));
    }
}
