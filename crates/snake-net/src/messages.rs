//! 房间协议消息结构（`welcome` / `room_config` 与 v6.4 观战恢复线协议消息，纯离线）。
//!
//! 本模块只负责把 `Lobby`/`RoomSession` 的状态组装成带 `type` 标签、可 JSON 往返的消息，
//! 不进行签名、加密、传输或网络 IO；`tick_ms`、`seed`、`match_id`、`board`、`cipher` 与
//! 系列赛快照由调用方通过 [`WelcomeContext`] 注入（本层尚未维护对局动态状态与系列赛账本）。

use crate::admission::{RoomAdmissionConfig, Visibility};
use crate::chat::{ChatAck, ChatThrottled};
use crate::chat_log::ChatLogFull;
use crate::chat_room::{ChatMsg, LobbyChatMsg, LobbyChatRecent};
use crate::lobby_discover::{LobbyAnnounce, LobbyQuery};
use crate::lobby::{
    AiDifficulty, Lobby, PlayerKind, RoomConfig, RoomKind, RoomPhase, SeatStatus, SpectatorSlot,
    StandingRecord,
};
use crate::session::{JoinGrant, SwitchGrant, SwitchRejectReason};
use crate::vote::{VoteChoice, VoteEligibleUpdate, VoteResult, VoteStart};
use crate::{MIN_CLIENT_VERSION, PROTOCOL_VERSION, Role};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// 默认掉线重连等待上限（秒），对应方案 v6.3 的 45 秒默认值。
pub const DEFAULT_RECONNECT_WINDOW_SEC: u32 = 45;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    pub w: u16,
    pub h: u16,
}

impl Default for Board {
    fn default() -> Self {
        Self { w: 32, h: 24 }
    }
}

/// 房间加密套件（`welcome.cipher` 与 `room_config.cipher` 的取值口径，见方案 §7.2/附录 schema）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CipherSuite {
    #[default]
    #[serde(rename = "chacha20-poly1305")]
    ChaCha20Poly1305,
    #[serde(rename = "aes256-gcm")]
    Aes256Gcm,
    #[serde(rename = "aes128-gcm")]
    Aes128Gcm,
    #[serde(rename = "aes256-gcm-pq")]
    Aes256GcmPq,
    #[serde(rename = "chacha20-poly1305-pq")]
    ChaCha20Poly1305Pq,
    #[serde(rename = "sm2-sm4-gcm")]
    Sm2Sm4Gcm,
    #[serde(rename = "gm-tlcp")]
    GmTlcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeriesMode {
    Casual,
    FirstToN,
    FixedRounds,
    #[default]
    Standalone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeriesStatus {
    #[default]
    Active,
    Completed,
    Aborted,
}

/// `welcome`/系列赛消息中的系列赛快照；本层不含系列赛计分器，全部由调用方提供。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesSnapshot {
    pub series_id: Option<String>,
    pub series_mode: SeriesMode,
    pub series_target_n: Option<u32>,
    pub series_rounds: Option<u32>,
    pub series_round_no: u32,
    pub series_locked: bool,
    /// 按 pid 升序（pid=1 在索引 0）的系列赛积分；非系列赛可为空。
    pub series_score: Vec<u32>,
    pub series_status: SeriesStatus,
}

impl Default for SeriesSnapshot {
    fn default() -> Self {
        Self {
            series_id: None,
            series_mode: SeriesMode::Standalone,
            series_target_n: None,
            series_rounds: None,
            series_round_no: 0,
            series_locked: false,
            series_score: Vec::new(),
            series_status: SeriesStatus::Active,
        }
    }
}

/// `welcome` 中由大厅立即态之外注入的房间/对局参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WelcomeContext {
    pub tick_ms: u32,
    pub match_id: Option<String>,
    pub seed: Option<u64>,
    pub board: Board,
    pub cipher: CipherSuite,
    pub config_digest: String,
    pub series: SeriesSnapshot,
}

impl Default for WelcomeContext {
    fn default() -> Self {
        Self {
            tick_ms: 100,
            match_id: None,
            seed: None,
            board: Board::default(),
            cipher: CipherSuite::default(),
            config_digest: String::new(),
            series: SeriesSnapshot::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WelcomePlayer {
    pub pid: u8,
    pub name: String,
    pub join_seq: u32,
    pub is_ai: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_difficulty: Option<AiDifficulty>,
    #[serde(default)]
    pub withdrawn: bool,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub reserved: bool,
}

impl WelcomePlayer {
    pub(crate) fn from_slot(slot: &crate::lobby::PlayerSlot) -> Self {
        Self {
            pid: slot.pid,
            name: slot.name.clone(),
            join_seq: slot.join_seq,
            is_ai: slot.kind == PlayerKind::Ai,
            ai_difficulty: slot.ai_difficulty,
            withdrawn: slot.seat == SeatStatus::Withdrawn,
            online: slot.online,
            ready: slot.ready,
            reserved: slot.seat == SeatStatus::Reserved,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WelcomeSpectator {
    pub sid: u32,
    pub name: String,
    pub join_seq: u32,
    #[serde(default = "default_true")]
    pub online: bool,
}

impl WelcomeSpectator {
    pub(crate) fn from_slot(slot: &SpectatorSlot) -> Self {
        Self {
            sid: slot.sid,
            name: slot.name.clone(),
            join_seq: slot.join_seq,
            online: slot.online,
        }
    }
}

/// `welcome` 消息体（无 `type` 字段；由 [`ProtocolMessage::Welcome`] 加上 `"type":"welcome"`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WelcomeMessage {
    pub proto: u32,
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<u32>,
    pub name: String,
    pub room_id: String,
    pub room_phase: RoomPhase,
    pub round_no: u32,
    #[serde(default)]
    pub match_id: Option<String>,
    pub tick_ms: u32,
    #[serde(default)]
    pub seed: Option<u64>,
    pub board: Board,
    pub cipher: CipherSuite,
    pub visibility: Visibility,
    pub players: Vec<WelcomePlayer>,
    pub spectators: Vec<WelcomeSpectator>,
    pub config_digest: String,
    #[serde(default)]
    pub series_id: Option<String>,
    pub series_mode: SeriesMode,
    #[serde(default)]
    pub series_target_n: Option<u32>,
    #[serde(default)]
    pub series_rounds: Option<u32>,
    pub series_round_no: u32,
    pub series_locked: bool,
    #[serde(default)]
    pub series_score: Vec<u32>,
    pub series_status: SeriesStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejoin_token: Option<String>,
    /// v6.4 观战等待态：是否占本局观战席并收实时帧；普通观战为 `true`（默认，序列化时省略）。
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub spectating: bool,
    /// v6.4 观战等待态：是否只等本局结束回等待大厅后自动恢复；普通观战为 `false`。
    #[serde(default, skip_serializing_if = "is_false")]
    pub waiting_next_lobby: bool,
}

impl WelcomeMessage {
    /// 按 `JoinGrant` 生成 `welcome`（新成员/原席重连通用）。
    pub fn for_grant(lobby: &Lobby, grant: &JoinGrant, ctx: &WelcomeContext) -> Self {
        Self::build(
            lobby,
            grant.role,
            grant.pid,
            grant.sid,
            &grant.name,
            grant.visibility,
            grant.rejoin_token.clone(),
            ctx,
        )
    }

    /// 按 `SwitchGrant` 生成转职后的 `welcome`（新玩家 pid、新玩家 `rejoin_token`）。
    pub fn for_switch_grant(lobby: &Lobby, grant: &SwitchGrant, ctx: &WelcomeContext) -> Self {
        Self::build(
            lobby,
            Role::Player,
            Some(grant.pid),
            None,
            &grant.name,
            grant.visibility,
            grant.rejoin_token.clone(),
            ctx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        lobby: &Lobby,
        role: Role,
        pid: Option<u8>,
        sid: Option<u32>,
        name: &str,
        visibility: Visibility,
        rejoin_token: Option<String>,
        ctx: &WelcomeContext,
    ) -> Self {
        Self {
            proto: PROTOCOL_VERSION,
            role,
            pid,
            sid,
            name: name.to_owned(),
            room_id: lobby.room_id.clone(),
            room_phase: lobby.phase,
            round_no: lobby.round_no,
            match_id: ctx.match_id.clone(),
            tick_ms: ctx.tick_ms,
            seed: ctx.seed,
            board: ctx.board,
            cipher: ctx.cipher,
            visibility,
            players: lobby.players.iter().map(WelcomePlayer::from_slot).collect(),
            spectators: lobby
                .spectators
                .iter()
                .map(WelcomeSpectator::from_slot)
                .collect(),
            config_digest: ctx.config_digest.clone(),
            series_id: ctx.series.series_id.clone(),
            series_mode: ctx.series.series_mode,
            series_target_n: ctx.series.series_target_n,
            series_rounds: ctx.series.series_rounds,
            series_round_no: ctx.series.series_round_no,
            series_locked: lobby.series_locked,
            series_score: ctx.series.series_score.clone(),
            series_status: ctx.series.series_status,
            rejoin_token,
            spectating: true,
            waiting_next_lobby: false,
        }
    }

    /// 转为 v6.4 观战等待态：不占本局观战席、不收实时帧，只等本局结束回大厅自动恢复。
    pub fn into_waiting_next_lobby(mut self) -> Self {
        self.spectating = false;
        self.waiting_next_lobby = true;
        self
    }
}

/// `room_config` 消息体（完整锁定配置 + 说明版本；不含明文口令，摘要覆盖全部锁定项）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomConfigMessage {
    pub config_version: String,
    pub proto: u32,
    pub cipher: CipherSuite,
    pub visibility: Visibility,
    pub max_players: u8,
    pub max_spectators: u8,
    pub allow_ai_backfill: bool,
    pub allow_midgame_spectate: bool,
    pub auto_start_on_ready: bool,
    pub allow_chat: bool,
    pub lobby_channel: bool,
    pub allow_member_invite: bool,
    pub allow_hotspot_mixed: bool,
    pub invite_ticket_ttl_sec: u64,
    pub reconnect_window_sec: u32,
    pub config_digest: String,
}

impl RoomConfigMessage {
    pub fn from_configs(
        lobby: &RoomConfig,
        admission: &RoomAdmissionConfig,
        cipher: CipherSuite,
        config_digest: impl Into<String>,
    ) -> Self {
        Self {
            config_version: MIN_CLIENT_VERSION.to_owned(),
            proto: PROTOCOL_VERSION,
            cipher,
            visibility: admission.visibility,
            max_players: lobby.max_players,
            max_spectators: lobby.max_spectators,
            allow_ai_backfill: lobby.allow_ai_backfill,
            allow_midgame_spectate: lobby.allow_midgame_spectate,
            auto_start_on_ready: lobby.auto_start_on_ready,
            allow_chat: lobby.allow_chat,
            lobby_channel: lobby.lobby_channel,
            allow_member_invite: admission.allow_member_invite,
            allow_hotspot_mixed: admission.allow_hotspot_mixed,
            invite_ticket_ttl_sec: admission.invite_ticket_ttl_sec,
            reconnect_window_sec: DEFAULT_RECONNECT_WINDOW_SEC,
            config_digest: config_digest.into(),
        }
    }
}

/// 计算房间不可变配置摘要（`sha256:<64 位小写 hex>`）。
///
/// 覆盖 `RoomConfig`、`RoomAdmissionConfig`（可见性/6 位码/邀请开关/票据 TTL）与口令；
/// 口令只以域分离哈希参与，不写入摘要或消息明文。
pub fn compute_config_digest(
    lobby: &RoomConfig,
    admission: &RoomAdmissionConfig,
    psk: &str,
) -> String {
    #[derive(Serialize)]
    struct DigestInput<'a> {
        schema: &'static str,
        proto: u32,
        lobby: &'a RoomConfig,
        admission: &'a RoomAdmissionConfig,
        psk_sha256: String,
    }
    let mut hasher = Sha256::new();
    hasher.update(b"snake-config-psk-v1\0");
    hasher.update(psk.as_bytes());
    let psk_sha256 = hex_lower(&hasher.finalize());
    let input = DigestInput {
        schema: "snake-room-config/1",
        proto: PROTOCOL_VERSION,
        lobby,
        admission,
        psk_sha256,
    };
    let bytes = serde_json::to_vec(&input).expect("room config digest input is serializable");
    let digest = Sha256::digest(&bytes);
    format!("sha256:{}", hex_lower(&digest))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpectatorRestoreReason {
    Rejoin,
    WaitQueue,
    NextLobby,
}

/// `spectator_restored`：原 `sid` 恢复为正式观战席。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpectatorRestored {
    pub sid: u32,
    pub name: String,
    pub original_sid: u32,
    pub reason: SpectatorRestoreReason,
    pub lobby_backfilled: bool,
}

impl SpectatorRestored {
    pub fn rejoin(slot: &SpectatorSlot, lobby_backfilled: bool) -> Self {
        Self {
            sid: slot.sid,
            name: slot.name.clone(),
            original_sid: slot.sid,
            reason: SpectatorRestoreReason::Rejoin,
            lobby_backfilled,
        }
    }

    pub fn new(
        sid: u32,
        name: impl Into<String>,
        original_sid: u32,
        reason: SpectatorRestoreReason,
        lobby_backfilled: bool,
    ) -> Self {
        Self {
            sid,
            name: name.into(),
            original_sid,
            reason,
            lobby_backfilled,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpectatorQueueReason {
    SeatFull,
}

/// `spectator_queued`：提前释放的观战令牌重连时原席已满/禁中途观战，进入优先等待队列。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpectatorQueued {
    pub sid: u32,
    pub position: u32,
    pub token_expires_at: u64,
    pub reason: SpectatorQueueReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_next_lobby: Option<bool>,
}

impl SpectatorQueued {
    pub fn new(sid: u32, position: u32, token_expires_at: u64, waiting_next_lobby: bool) -> Self {
        Self {
            sid,
            position,
            token_expires_at,
            reason: SpectatorQueueReason::SeatFull,
            waiting_next_lobby: waiting_next_lobby.then_some(true),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpectatorWaitCancelReason {
    TokenExpired,
    Cancelled,
    Left,
}

/// `spectator_wait_cancelled`：离开优先等待队列（token 到期/主动取消/退出）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpectatorWaitCancelled {
    pub sid: u32,
    pub reason: SpectatorWaitCancelReason,
}

impl SpectatorWaitCancelled {
    pub fn new(sid: u32, reason: SpectatorWaitCancelReason) -> Self {
        Self { sid, reason }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseReason {
    Disconnect,
    MultiDisconnect,
}

/// `paused.pending[]` 单项：每个掉线事项独立计时与投票状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PausedPending {
    pub target_pid: u8,
    /// 等待重连截止（按中继同意暂停冻结顺延后的墙钟毫秒）。
    pub deadline_ms: u64,
    pub vote_round: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vote_deadline_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayPauseReason {
    RelayConsent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayConsentResult {
    Accepted,
    Rejected,
    Timeout,
}

/// `relay_consent_req`：主机向单个候选中继玩家弹窗请求同意。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayConsentReq {
    pub room_id: String,
    pub host_pubkey: String,
    pub expires_ms: u64,
    pub request_id: u32,
}

/// `relay_consent`：候选回应 `request_id` 对应的请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayConsent {
    pub request_id: u32,
    pub accept: bool,
}

/// `relay_consent_pause`：对局中弹窗期间全房间冻结所有计时（最多 30 秒）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayConsentPause {
    pub room_id: String,
    pub request_id: u32,
    pub candidate_pid: u8,
    pub expires_ms: u64,
    pub reason: RelayPauseReason,
}

/// `relay_consent_resume`：回应/超时后移除本次 `relay_consent` 暂停原因。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayConsentResume {
    pub room_id: String,
    pub request_id: u32,
    pub result: RelayConsentResult,
    pub next_candidate: bool,
}

/// `relay_elected`：中继选举结果（`auto=true` 表示候选显式开启自动同意，无需弹窗）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayElected {
    pub peer_id: u8,
    pub addr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<bool>,
}

/// `paused`：掉线暂停/暂停事项更新广播。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paused {
    pub reason: PauseReason,
    pub who: u8,
    pub deadline_ms: u64,
    pub frame: u64,
    pub pending: Vec<PausedPending>,
}

/// `resumed`：全部未决掉线事项关闭后自动恢复 tick 的广播。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resumed {
    pub frame: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpectatorLeftReason {
    HostReleasedDisconnected,
    LobbyTimeout,
    RoundEndUnreconnected,
}

/// `spectator_left`：观众席位释放/移出成员列表广播（等待大厅事件，不写单局录像）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpectatorLeft {
    pub sid: u32,
    pub reason: SpectatorLeftReason,
}

/// 踢人/拉黑相关消息里的成员角色（`player` / `spectator`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KickRole {
    Player,
    Spectator,
}

/// 踢人原因（`kicked.reason`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KickReason {
    HostKick,
}

/// 同设备其他身份的状态（踢人确认框与 `member_kicked.same_device_roles[]` 共用，R166/R172）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SameDeviceRoleState {
    /// 玩家在线活跃会话。
    Online,
    /// 玩家处于掉线等待重连/投票/冷却流程。
    DisconnectWaiting,
    /// 玩家仅有保留席位（离线，占名额）。
    Reserved,
    /// 系列赛已退出（`withdrawn`，占名额、保留积分）。
    Withdrawn,
    /// 观众在线会话。
    SpectatorOnline,
    /// 观众掉线重连倒计时中。
    SpectatorDisconnectWaiting,
}

/// 同设备在本房的其他身份条目（踢人确认框 / `member_kicked.same_device_roles[]`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SameDeviceRole {
    pub role: KickRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<u32>,
    pub name: String,
    pub state: SameDeviceRoleState,
}

/// `kicked`：房主踢出通知（H→被踢者，收到后立即断开并进入本房间拉黑名单）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kicked {
    pub role: KickRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<u32>,
    pub reason: KickReason,
}

/// `member_kicked`：踢人广播（含同设备其他身份清单 `same_device_roles[]`，不写录像）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberKicked {
    pub role: KickRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<u32>,
    /// 设备指纹（不可逆，不暴露 `device_id` 原文；用于界面刷新拉黑名单）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_fp: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub same_device_roles: Vec<SameDeviceRole>,
}

/// `session_evicted.reason`：同设备另一会话被联动断开的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEvictReason {
    SameDeviceKick,
}

/// `session_evicted.treatment`：联动断开会话的处置口径（直接按主动退出，不进入掉线等待/投票）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvictTreatment {
    ImmediateForfeit,
}

/// `session_evicted`：同设备另一会话被联动断开的通知。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEvicted {
    pub role: KickRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<u32>,
    pub reason: SessionEvictReason,
    pub treatment: EvictTreatment,
}

/// `member_unbanned.reason`：解除拉黑后暂不能立即重入的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnbanBlockReason {
    /// 观战席已满（`spectator_full`），须等有观众离开腾出空位。
    SpectatorFull,
    /// 对局中关闭中途观战，须等本局结束回等待大厅。
    MidgameSpectateDisabled,
    /// 对局进行中解除玩家拉黑，须等本局结束回等待大厅再加入。
    RoundInProgress,
}

/// `member_unbanned`：拉黑名单移除广播（`by="host"`，仅房主可解除）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberUnbanned {
    pub role: KickRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<u32>,
    pub by: String,
    pub can_rejoin_now: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<UnbanBlockReason>,
    pub seat_reserved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preserved_pid: Option<u8>,
    /// 原系列赛积分；由系列赛账本提供，若 `series_generation` 已变则为 0（调用方填）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preserved_series_score: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_generation: Option<u32>,
}

/// `player_forfeit.reason`：主动退出（`voluntary_forfeit`）或掉线投票/联动判负（`disconnect_forfeit`/同设备联动）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForfeitReason {
    VoluntaryForfeit,
    DisconnectForfeit,
}

/// `player_forfeit`：非房主玩家对局中判负离房广播（主动退出/被投票判负/同设备踢出联动）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerForfeit {
    pub pid: u8,
    pub reason: ForfeitReason,
    /// 其余玩家是否继续对局；只剩 1 名在房玩家时为 `false`（立即停止 tick 进入结算）。
    pub continued: bool,
    pub frame: u64,
    /// 判负前的当前系列赛积分（由系列赛账本提供，可缺省）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_score_before: Option<u32>,
    /// 判负后仍在房的玩家（升序，含已死亡但在房者，不含已退出/判负者）。
    pub remaining_players: Vec<u8>,
    /// 始终为 `true`：判负者原席位与 `rejoin_token` 保留（占玩家名额，v5.0 Q5 A）。
    pub reserved_seat: bool,
    /// 仅同设备踢出联动判负时出现 `Some(true)`（v5.9 Q4 B）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_same_device_kick: Option<bool>,
    /// 仅 `continued=false` 且恰好剩 1 名在房玩家时为 `Some(true)`（`reason=last_player_remaining` 结算）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_player_remaining: Option<bool>,
}

/// `end.reason`：单局结束原因（`normal` 同时涵盖“存活蛇变 0 的同 tick 全灭并判平”）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    Normal,
    TimeUp,
    BoardFull,
    DisconnectForfeit,
    VoluntaryForfeit,
    HostDisbanded,
    LastPlayerRemaining,
    Aborted,
}

/// `end.outcome`：`win`（唯一胜者见 `winner`）/ `draw` / `aborted`（不计胜负）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndOutcome {
    Win,
    Draw,
    Aborted,
}

/// `end`：单局结算广播（含比分、判负名单、系列赛进度与聊天记录完整性哈希）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndMessage {
    pub match_id: String,
    pub round_no: u32,
    /// 非系列赛（`casual`/`standalone`）为 `null`。
    pub series_id: Option<String>,
    pub series_round_no: u32,
    pub outcome: EndOutcome,
    /// 唯一胜者 pid；平局/中止为 `null`。
    pub winner: Option<u8>,
    /// 按 pid 升序（pid=1 在索引 0）的本局得分，含已死亡与判负玩家。
    pub scores: Vec<u32>,
    pub reason: EndReason,
    /// 本局判负者 pid（主动退出者、掉线投票判负者、`host_disbanded` 的房主），升序去重。
    pub forfeited_by: Vec<u8>,
    pub series_complete: bool,
    pub series_status: SeriesStatus,
    /// 系列赛中止原因（仅 `series_status=aborted` 时出现，如 `host_disbanded`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_aborted_reason: Option<String>,
    /// 系列赛冠军 pid；系列赛平局/中止/无有资格者/非系列赛为 `null`。
    pub series_winner: Option<u8>,
    /// 按 pid 升序的系列赛累计积分/胜场；非系列赛为空数组。
    pub series_score: Vec<u32>,
    /// 本系列赛已主动退出且尚未回归的玩家 pid（升序）。
    pub withdrawn: Vec<u8>,
    pub total_frames: u64,
    pub chat_log_sha256: String,
}

/// `room_closing.reason`：房间真正销毁/关闭的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomClosingReason {
    HostClosed,
    HostDisbanded,
    Aborted,
    HostDisconnectForfeit,
    HostLobbyTimeout,
}

/// `room_closing`：房间销毁前通知全部成员与中继停止（单局正常结算不发此消息）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomClosing {
    pub reason: RoomClosingReason,
    pub room_id: String,
    pub nonce: String,
}

impl RoomClosing {
    pub fn new(
        reason: RoomClosingReason,
        room_id: impl Into<String>,
        nonce: impl Into<String>,
    ) -> Self {
        Self {
            reason,
            room_id: room_id.into(),
            nonce: nonce.into(),
        }
    }

    /// 等待大厅房主“结束房间”（不判负，系列赛未完成记中止）。
    pub fn host_closed(room_id: impl Into<String>, nonce: impl Into<String>) -> Self {
        Self::new(RoomClosingReason::HostClosed, room_id, nonce)
    }

    /// 对局中房主“退出并解散房间”（`end(host_disbanded)` 之后立即广播）。
    pub fn host_disbanded(room_id: impl Into<String>, nonce: impl Into<String>) -> Self {
        Self::new(RoomClosingReason::HostDisbanded, room_id, nonce)
    }

    /// 房主本地中止/解散（`aborted`）。
    pub fn aborted(room_id: impl Into<String>, nonce: impl Into<String>) -> Self {
        Self::new(RoomClosingReason::Aborted, room_id, nonce)
    }

    /// 房主对局中掉线超时（各端本地生成一致结算后本地销毁，不发也不等 `room_closing`）。
    pub fn host_disconnect_forfeit(room_id: impl Into<String>, nonce: impl Into<String>) -> Self {
        Self::new(RoomClosingReason::HostDisconnectForfeit, room_id, nonce)
    }

    /// 等待大厅房主掉线超时（无单局 `end`，直接销毁）。
    pub fn host_lobby_timeout(room_id: impl Into<String>, nonce: impl Into<String>) -> Self {
        Self::new(RoomClosingReason::HostLobbyTimeout, room_id, nonce)
    }
}

/// `start`：开局广播（含出生槽位分配 `spawn_assignments[]`、`room_kind` 与系列赛进度）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartMessage {
    pub match_id: String,
    pub round_no: u32,
    /// 新局初始帧号，固定 0。
    pub frame: u64,
    pub frame_seed: u64,
    /// 非系列赛/独立对局为 `null`。
    pub series_id: Option<String>,
    pub series_mode: SeriesMode,
    pub series_round_no: u32,
    /// 按 pid 升序的系列赛累计积分/胜场；非系列赛为空数组。
    pub series_score: Vec<u32>,
    pub series_locked: bool,
    /// 本局按真人数量动态固化的房间类型（≥2 真人 `multiplayer`；1 真人 + ≥1 AI `human_vs_ai`）。
    pub room_kind: RoomKind,
    /// §9.4.3：按 `join_seq + pid` 基础顺序与 `spawn_seed` 洗牌后的每名参赛者槽位分配。
    pub spawn_assignments: Vec<snake_core::SpawnAssignment>,
}

/// `return_lobby`：`end` 之后公告回到等待大厅（分数/存活清零、`ready` 重置、系列赛进度下发）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnLobbyMessage {
    pub after_match_id: String,
    pub room_phase: RoomPhase,
    pub players: Vec<WelcomePlayer>,
    pub spectators: Vec<WelcomeSpectator>,
    pub standings: Vec<StandingRecord>,
    pub series_id: Option<String>,
    pub series_mode: SeriesMode,
    pub series_round_no: u32,
    pub series_score: Vec<u32>,
    pub series_complete: bool,
    pub series_status: SeriesStatus,
    pub series_locked: bool,
    pub series_winner: Option<u8>,
    /// 本系列赛已主动退出且尚未回归的玩家 pid（升序）。
    pub withdrawn: Vec<u8>,
    pub allow_spectator_to_player: bool,
    pub can_start_new_series: bool,
    pub can_start_standalone: bool,
}

/// `new_series`：房主在等待大厅开启新系列赛（新 `series_id`、积分清零、席位重新锁定）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSeriesMessage {
    pub series_id: String,
    pub series_mode: SeriesMode,
    /// 仅 `first_to_n` 时出现（1~7）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_target_n: Option<u8>,
    /// 仅 `fixed_rounds` 时出现（2~9）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_rounds: Option<u8>,
    pub series_round_no: u32,
    pub series_score: Vec<u32>,
    pub series_status: SeriesStatus,
    pub series_locked: bool,
}

/// `seat_released.reason`：强制释放保留席位的原因（当前仅房主主动强释）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatReleaseReason {
    HostForceRelease,
}

/// `seat_released`：房主强制释放保留席位广播（等待大厅事件，不写 `forfeited_by[]`，不拉黑设备）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatReleased {
    pub target_pid: u8,
    pub reason: SeatReleaseReason,
    /// 释放后在房玩家数（含房主与 AI）。
    pub remaining_players: usize,
    /// 释放后空余玩家名额（`max_players - 在座与保留席位`）。
    pub seats_free: u8,
}

/// `input`：玩家方向意图（C→H；观众无此消息，死亡玩家被拒 `player_dead`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputMessage {
    pub pid: u8,
    /// 单调递增的输入序号（回退/异常计入违规，累计 5 次断开）。
    pub seq: u64,
    pub dir: snake_core::Dir,
}

/// `state.status`：对局进行中（`running`）或已结束（`ended`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateStatus {
    Running,
    Ended,
}

/// `state.snakes[]` 条目：每名参赛者的公开状态（坐标均为 `[x, y]`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateSnake {
    pub pid: u8,
    pub alive: bool,
    /// 蛇头坐标（`body[0]`）。
    pub head: [i32; 2],
    pub body: Vec<[i32; 2]>,
    pub dir: snake_core::Dir,
    pub score: u32,
}

/// `state.applied_inputs[]` 条目：本帧实际生效的方向输入。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateInput {
    pub pid: u8,
    pub dir: snake_core::Dir,
}

/// `state`：每 tick 全量状态广播（H→广播，按方案 §10.1 示例形状）。
///
/// 方案示例只列 `frame/status/snakes/foods/applied_inputs`；`corpse_foods`（尸体食物）与
/// `obstacles`（障碍）为本实现的无损扩展：为空时不序列化，故无尸体/无障碍时与示例逐字段一致。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateMessage {
    pub frame: u64,
    pub status: StateStatus,
    pub snakes: Vec<StateSnake>,
    /// 普通食物坐标（补足名额只统计普通食物）。
    pub foods: Vec<[i32; 2]>,
    /// 尸体食物坐标（扩展字段，空时不序列化）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corpse_foods: Vec<[i32; 2]>,
    /// 障碍坐标（扩展字段，空时不序列化）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub obstacles: Vec<[i32; 2]>,
    pub applied_inputs: Vec<StateInput>,
}

/// `series_last_choice_req`：主机向唯一有冠军资格玩家发出的 30 秒选择请求（仅等待大厅，H→该玩家）。
///
/// `options` 固定为 `["finish_now", "continue"]`；`deadline_ms = now_ms + 30000`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesLastChoiceReq {
    pub series_id: String,
    pub target_pid: u8,
    pub options: Vec<crate::series::LastChoice>,
    pub deadline_ms: u64,
}

/// `series_last_choice`：唯一有冠军资格玩家提交的选择（C→H，仅该玩家）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesLastChoiceMessage {
    pub series_id: String,
    pub choice: crate::series::LastChoice,
}

/// `series_last_choice_result`：选择 `continue` 后的广播（H→广播）。
///
/// 方案未列出字段，本实现取最小必要集：`series_id`、`target_pid`（选择者）、`choice`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesLastChoiceResult {
    pub series_id: String,
    pub target_pid: u8,
    pub choice: crate::series::LastChoice,
}

/// `series_finished`：唯一有资格者选 `finish_now`、30 秒超时自动 `finish_now` 或唯一有资格者为 AI
/// 直接夺冠时的系列赛结束广播（H→广播）。
///
/// `series_status` 沿用既有 `SeriesStatus` 口径：方案文字中的 `"normal"` 对应
/// `SeriesStatus::Completed`（与 `end.series_status` 一致）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesFinished {
    pub series_id: String,
    pub series_status: SeriesStatus,
    pub series_complete: bool,
    pub series_winner: Option<u8>,
}

/// `auto_start_countdown`：等待大厅就绪自动开始倒计时（H→广播，`seconds=3`，`start_at_ms` 为到点时刻）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoStartCountdown {
    pub seconds: u8,
    pub start_at_ms: u64,
}

/// `auto_start_cancelled`：倒计时被取消（H→广播），`reason` 取 `AutoStartCancelReason`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoStartCancelled {
    pub reason: crate::lobby::AutoStartCancelReason,
}

/// `auto_start_paused`：倒计时冻结（H→广播）。`reason` 为 `host_disconnected`（房主掉线，R188）
/// 或 `host_confirm_dialog`（房主打开“立即开始”二次确认弹窗，R202）；`remaining_ms` 为冻结的剩余毫秒数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoStartPaused {
    pub reason: crate::lobby::AutoStartPauseReason,
    pub remaining_ms: u64,
}

/// `auto_start_resumed`：冻结解除，从 `remaining_ms` 继续倒计时（H→广播）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoStartResumed {
    pub remaining_ms: u64,
}

/// `auto_start_skip.reason`：房主二次确认“立即开始将跳过剩余等待时间”（当前仅此原因）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoStartSkipReason {
    HostSkipCountdown,
}

/// `auto_start_skip`：房主在倒计时期间点击“立即开始”并二次确认后发送（C→H，仅房主，仅倒计时期间）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoStartSkip {
    pub reason: AutoStartSkipReason,
}

/// `ready`：玩家就绪/取消就绪（C→H）。房主不发送/不参与 ready（v6.1 Q1 B）；每局结算回等待大厅清零。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyMessage {
    pub pid: u8,
    pub ready: bool,
}

/// `members_updated`：等待大厅名册变更广播（H→广播；`ready` 变化、成员入房/离房、AI 增删改难度等）。
///
/// 方案 §10.1 的 `ai_remove`/`ai_change_difficulty` 行要求成功后广播 `members_updated`，但未列出字段；
/// 本实现取最小必要集并复用 `welcome` 名册槽位：`players[]`（`WelcomePlayer`，含 `pid/name/join_seq/
/// is_ai/ai_difficulty/withdrawn/online/ready/reserved`）、`spectators[]`（`WelcomeSpectator`）、
/// `round_no`（已完成局数）与 `series_locked`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MembersUpdated {
    pub players: Vec<WelcomePlayer>,
    pub spectators: Vec<WelcomeSpectator>,
    pub round_no: u32,
    pub series_locked: bool,
}

/// `member_switched`：观众转玩家后的全员广播（H→广播，所有在房成员）。
///
/// `at_round_no` 为该成员以玩家身份参赛的局号：当前在等待大厅，取下一局局号（`lobby.round_no + 1`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberSwitched {
    pub sid: u32,
    pub new_pid: u8,
    pub name: String,
    pub at_round_no: u32,
}

/// `ai_add`：房主在等待大厅添加 AI（C→H，仅房主，仅等待大厅，`allow_ai_backfill=true`）。
///
/// 方案字段为 `count(1~3)` 与“每个 AI 各自 difficulty”，本实现合并为 `difficulties[]`（长度即 `count`，
/// 1~3）；`count` 与 `difficulties.len()` 不一致或 `count=0` 返回 `invalid_config`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiAdd {
    pub count: u8,
    pub difficulties: Vec<AiDifficulty>,
}

/// `ai_remove`：房主在等待大厅移除 AI（C→H，`pid` 必须为 AI）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiRemove {
    pub pid: u8,
}

/// `ai_change_difficulty`：房主在等待大厅修改 AI 难度（C→H，`pid` 必须为 AI）。
/// 视为新 AI：旧 AI 释放席位、保留积分并标 `withdrawn`，新 AI 分配新 pid、积分 0。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiChangeDifficulty {
    pub pid: u8,
    pub new_difficulty: AiDifficulty,
}

/// `invite_issued.code_kind`：玩家邀请用 6 位房间号（`room_code`），观战邀请用独立 6 位观战码（`spectator_code`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InviteCodeKind {
    RoomCode,
    SpectatorCode,
}

/// `invite_issued.ticket_uses`：玩家邀请为 `1`（一次性），观战邀请为 `"reusable"`（有效期内可重复使用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteTicketUses {
    One,
    Reusable,
}

impl Serialize for InviteTicketUses {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            InviteTicketUses::One => serializer.serialize_u32(1),
            InviteTicketUses::Reusable => serializer.serialize_str("reusable"),
        }
    }
}

impl<'de> Deserialize<'de> for InviteTicketUses {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UsesVisitor;

        impl serde::de::Visitor<'_> for UsesVisitor {
            type Value = InviteTicketUses;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("1 或 \"reusable\"")
            }

            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
                match value {
                    1 => Ok(InviteTicketUses::One),
                    other => Err(E::custom(format!(
                        "未知的 invite_issued.ticket_uses 数字: {other}"
                    ))),
                }
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                match value {
                    "reusable" => Ok(InviteTicketUses::Reusable),
                    other => Err(E::custom(format!(
                        "未知的 invite_issued.ticket_uses: {other}"
                    ))),
                }
            }
        }

        deserializer.deserialize_any(UsesVisitor)
    }
}

/// `invite_request`：在房成员请求主机签发邀请（C→H）。`kind` 为 `player` 或 `spectator`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteRequest {
    pub kind: Role,
}

/// `invite_issued`：主机向请求者签发邀请（H→玩家）。
///
/// 字段按方案 §10.1：`code_kind, code6, psk, role, visibility, short_ticket, ticket_uses,
/// oneclick_url, pw_enc?, expires_at`；所有可见性都同时返回一键链接与手动短串所需材料。
/// `pw_enc`（口令密文）本层不生成，保留可选字段供后续口令加密通道填充。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteIssued {
    pub code_kind: InviteCodeKind,
    pub code6: String,
    pub psk: String,
    pub role: Role,
    pub visibility: Visibility,
    pub short_ticket: String,
    pub ticket_uses: InviteTicketUses,
    pub oneclick_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pw_enc: Option<String>,
    pub expires_at: u64,
}

/// `error`：主机发送给单个连接的错误（H→C）。`code` 为协议错误码（如 `invite_rate_limited`），
/// `msg` 为可读说明；`retry_after_ms` 为限流重试等待毫秒数（方案在 `invite_rate_limited(retry_after_ms)`
/// 处要求返回，作可选扩展字段，为空时不序列化）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorMessage {
    pub code: String,
    pub msg: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
}

/// `decide`：掉线超时后其余真人玩家对掉线者的裁决投票（真人玩家→H，含已死亡真人；AI 不发，
/// 房主掉线不适用 `decide`）。字段按方案 §10.1：`choice`（`forfeit` 判负 / `keep_waiting` 继续等待）、
/// `target_pid`（被裁决的掉线玩家）、`vote_round`（客户端所投轮次，过期/轮次不符回 `vote_closed`）。
/// 投票人身份由连接层（已认证的玩家席位）确定，不写入消息体。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecideMessage {
    pub choice: VoteChoice,
    pub target_pid: u8,
    pub vote_round: u32,
}

/// `switch_role`：等待大厅观众转为玩家（C→H，仅观众本人已认证连接发送）。
///
/// 对应方案 §10.1 `switch_role` 行与 R181（v6.2 Q6 A）：沿用当前连接已通过设备 PoP 与 PSK 的认证，
/// 不重新下发 `auth_challenge`、不重新提交 `pop_sig`。`proto`/`client_ver` 为客户端声明的协议版本与
/// 版本号（握手时已校验，随消息携带）；`role` 固定为 `"player"`；`psk_proof` 为口令复核值，由连接层
/// 复核后把结果交给 [`crate::switch_flow::handle_switch_role`]；`invite_ticket` 仅隐藏房需要（房主经
/// `invite_issued(kind="player")` 签发的一次性玩家票据，转职成功后消耗）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchRoleMessage {
    pub proto: u32,
    pub role: Role,
    pub psk_proof: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_ticket: Option<String>,
    pub client_ver: String,
}

/// `switch_rejected`：观众转玩家被拒（H→本人）。`reason` 取值见 [`SwitchRejectReason`]
/// （`bad_psk` / `room_full` / `invite_required` / `invite_used` / `not_in_lobby` / `series_locked` /
/// `role_not_spectator` / `role_already_active` / `host_unavailable`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchRejected {
    pub reason: SwitchRejectReason,
}

/// `ping`：连接保活心跳请求（双向，约 1 秒 1 次；`t` 为发送方单调毫秒时间戳）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ping {
    pub t: u64,
}

/// `pong`：心跳回显（双向，`t` 原样回显对应 `ping.t`，供发送方计算往返时延）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pong {
    pub t: u64,
}

/// `bye.reason` 取值（方案 §10.1 `bye` 行与 R35/R44）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ByeReason {
    /// 等待大厅“退出房间”：不判负。
    LeaveLobby,
    /// 非房主玩家对局中“退出房间”：主动退出 = 判负离房（`voluntary_forfeit`），其余玩家继续。
    ActiveQuit,
    /// 连接断开通知：按掉线等待/暂停流程处理，不等于主动退出。
    Disconnect,
}

impl ByeReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            ByeReason::LeaveLobby => "leave_lobby",
            ByeReason::ActiveQuit => "active_quit",
            ByeReason::Disconnect => "disconnect",
        }
    }
}

/// `bye`：主动退出/断开通知（双向，`reason` 决定语义，见 [`crate::heartbeat::classify_bye`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bye {
    pub reason: ByeReason,
}

/// 线协议消息总枚举：序列化为 `{"type": "...", ...字段}`（与 `handshake`/`lobby` 的标签风格一致）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ProtocolMessage {
    Welcome(WelcomeMessage),
    RoomConfig(RoomConfigMessage),
    SpectatorRestored(SpectatorRestored),
    SpectatorQueued(SpectatorQueued),
    SpectatorWaitCancelled(SpectatorWaitCancelled),
    ChatAck(ChatAck),
    ChatThrottled(ChatThrottled),
    ChatMsg(ChatMsg),
    LobbyChatMsg(LobbyChatMsg),
    LobbyChatRecent(LobbyChatRecent),
    ChatLogFull(ChatLogFull),
    VoteStart(VoteStart),
    VoteEligibleUpdate(VoteEligibleUpdate),
    VoteResult(VoteResult),
    Paused(Paused),
    Resumed(Resumed),
    RelayConsentReq(RelayConsentReq),
    RelayConsent(RelayConsent),
    RelayConsentPause(RelayConsentPause),
    RelayConsentResume(RelayConsentResume),
    RelayElected(RelayElected),
    SpectatorLeft(SpectatorLeft),
    Kicked(Kicked),
    MemberKicked(MemberKicked),
    SessionEvicted(SessionEvicted),
    MemberUnbanned(MemberUnbanned),
    PlayerForfeit(PlayerForfeit),
    End(EndMessage),
    RoomClosing(RoomClosing),
    Start(StartMessage),
    ReturnLobby(ReturnLobbyMessage),
    NewSeries(NewSeriesMessage),
    SeatReleased(SeatReleased),
    Input(InputMessage),
    State(StateMessage),
    SeriesLastChoiceReq(SeriesLastChoiceReq),
    SeriesLastChoice(SeriesLastChoiceMessage),
    SeriesLastChoiceResult(SeriesLastChoiceResult),
    SeriesFinished(SeriesFinished),
    AutoStartCountdown(AutoStartCountdown),
    AutoStartCancelled(AutoStartCancelled),
    AutoStartPaused(AutoStartPaused),
    AutoStartResumed(AutoStartResumed),
    AutoStartSkip(AutoStartSkip),
    Ready(ReadyMessage),
    MembersUpdated(MembersUpdated),
    MemberSwitched(MemberSwitched),
    AiAdd(AiAdd),
    AiRemove(AiRemove),
    AiChangeDifficulty(AiChangeDifficulty),
    InviteRequest(InviteRequest),
    InviteIssued(InviteIssued),
    SwitchRole(SwitchRoleMessage),
    SwitchRejected(SwitchRejected),
    Decide(DecideMessage),
    LobbyQuery(LobbyQuery),
    LobbyAnnounce(LobbyAnnounce),
    Ping(Ping),
    Pong(Pong),
    Bye(Bye),
    Error(ErrorMessage),
}

fn default_true() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SigAlgo;
    use crate::admission::RoomAdmission;
    use crate::lobby::{HOST_PID, Lobby};
    use crate::session::RoomSession;

    const ROOM: &str = "ABCDEF";
    const SPEC: &str = "GHJKLM";

    fn lobby_with_members() -> Lobby {
        let mut lobby = Lobby::new(
            RoomConfig::default(),
            "room-test",
            "房主",
            Some("dev-host".into()),
        )
        .unwrap();
        lobby
            .join_human("玩家二", Some("dev-p2".into()), 100)
            .unwrap();
        lobby
            .join_spectator("观众甲", Some("dev-s1".into()), 101)
            .unwrap();
        lobby.add_ai(HOST_PID, AiDifficulty::Hard, 102).unwrap();
        lobby
    }

    fn sample_grant() -> JoinGrant {
        JoinGrant {
            role: Role::Player,
            pid: Some(2),
            sid: None,
            name: "玩家二".into(),
            visibility: Visibility::Private,
            events: vec![],
            rejoin_token: Some(format!("rj1:{}", "ab".repeat(32))),
            network_reconnect: false,
        }
    }

    fn sample_context() -> WelcomeContext {
        WelcomeContext {
            tick_ms: 100,
            match_id: Some("m1".into()),
            seed: Some(42),
            board: Board { w: 32, h: 24 },
            cipher: CipherSuite::ChaCha20Poly1305,
            config_digest: "sha256:test".into(),
            series: SeriesSnapshot {
                series_id: Some("s-1".into()),
                series_mode: SeriesMode::FirstToN,
                series_target_n: Some(3),
                series_rounds: None,
                series_round_no: 1,
                series_locked: true,
                series_score: vec![1, 0, 0],
                series_status: SeriesStatus::Active,
            },
        }
    }

    #[test]
    fn welcome_for_join_grant_serializes_full_contract() {
        let mut lobby = lobby_with_members();
        lobby.series_locked = true;
        let ctx = sample_context();
        let welcome = WelcomeMessage::for_grant(&lobby, &sample_grant(), &ctx);
        assert_eq!(welcome.proto, PROTOCOL_VERSION);
        assert_eq!(welcome.role, Role::Player);
        assert_eq!(welcome.pid, Some(2));
        assert_eq!(welcome.sid, None);
        assert_eq!(welcome.name, "玩家二");
        assert_eq!(welcome.room_id, "room-test");
        assert_eq!(welcome.room_phase, RoomPhase::Lobby);
        assert_eq!(welcome.visibility, Visibility::Private);
        assert_eq!(welcome.players.len(), 3);
        assert_eq!(welcome.players[1].join_seq, 2);
        assert!(!welcome.players[1].is_ai);
        assert_eq!(welcome.players[2].ai_difficulty, Some(AiDifficulty::Hard));
        assert!(welcome.players[2].is_ai);
        assert_eq!(welcome.spectators.len(), 1);
        assert!(welcome.spectators[0].online);
        assert_eq!(welcome.rejoin_token, sample_grant().rejoin_token);
        assert!(welcome.series_locked);
        assert_eq!(welcome.series_id.as_deref(), Some("s-1"));
        assert_eq!(welcome.series_score, vec![1, 0, 0]);
        assert!(welcome.spectating);
        assert!(!welcome.waiting_next_lobby);

        let msg = ProtocolMessage::Welcome(welcome);
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["type"], "welcome");
        assert_eq!(json["proto"], 3);
        assert_eq!(json["pid"], 2);
        assert!(json.get("sid").is_none());
        assert_eq!(json["room_id"], "room-test");
        assert_eq!(json["players"][0]["pid"], 1);
        assert_eq!(json["players"][0]["is_ai"], false);
        assert_eq!(json["players"][2]["ai_difficulty"], "hard");
        assert_eq!(json["spectators"][0]["sid"], 1);
        assert_eq!(json["spectators"][0]["online"], true);
        assert_eq!(json["cipher"], "chacha20-poly1305");
        assert_eq!(json["visibility"], "private");
        assert_eq!(json["series_mode"], "first_to_n");
        assert_eq!(json["series_status"], "active");
        assert_eq!(json["rejoin_token"], format!("rj1:{}", "ab".repeat(32)));
        assert!(
            json.get("spectating").is_none(),
            "默认 true 时省略 spectating"
        );
        assert!(json.get("waiting_next_lobby").is_none());

        let back: ProtocolMessage = serde_json::from_value(json).unwrap();
        assert_eq!(back, msg);
    }

    #[test]
    fn welcome_supports_spectator_waiting_state_and_switch_grant() {
        let lobby = lobby_with_members();
        let ctx = sample_context();
        let spectate_grant = JoinGrant {
            role: Role::Spectator,
            pid: None,
            sid: Some(1),
            name: "观众甲".into(),
            visibility: Visibility::Public,
            events: vec![],
            rejoin_token: Some(format!("rj1:{}", "cd".repeat(32))),
            network_reconnect: false,
        };
        let welcome =
            WelcomeMessage::for_grant(&lobby, &spectate_grant, &ctx).into_waiting_next_lobby();
        assert_eq!(welcome.role, Role::Spectator);
        assert_eq!(welcome.sid, Some(1));
        assert_eq!(welcome.pid, None);
        assert!(!welcome.spectating);
        assert!(welcome.waiting_next_lobby);
        let json = serde_json::to_value(ProtocolMessage::Welcome(welcome.clone())).unwrap();
        assert_eq!(json["type"], "welcome");
        assert_eq!(json["role"], "spectator");
        assert_eq!(json["spectating"], false);
        assert_eq!(json["waiting_next_lobby"], true);
        let back: ProtocolMessage = serde_json::from_value(json).unwrap();
        assert_eq!(back, ProtocolMessage::Welcome(welcome));

        let switch = SwitchGrant {
            pid: 3,
            name: "观众甲".into(),
            visibility: Visibility::Public,
            events: vec![],
            rejoin_token: Some(format!("rj1:{}", "ef".repeat(32))),
        };
        let switched = WelcomeMessage::for_switch_grant(&lobby, &switch, &ctx);
        assert_eq!(switched.role, Role::Player);
        assert_eq!(switched.pid, Some(3));
        assert_eq!(switched.sid, None);
        assert_eq!(switched.name, "观众甲");
        assert_eq!(switched.rejoin_token, switch.rejoin_token);
    }

    #[test]
    fn config_digest_and_room_config_message_are_stable_and_sensitive() {
        let lobby_cfg = RoomConfig::default();
        let mut admission = RoomAdmissionConfig::new(Visibility::Private, ROOM, SPEC);
        let d1 = compute_config_digest(&lobby_cfg, &admission, "AB12CD");
        assert!(d1.starts_with("sha256:"));
        assert_eq!(d1.len(), "sha256:".len() + 64);
        assert_eq!(d1, compute_config_digest(&lobby_cfg, &admission, "AB12CD"));
        assert_ne!(d1, compute_config_digest(&lobby_cfg, &admission, "AB12CE"));
        admission.allow_member_invite = false;
        let d2 = compute_config_digest(&lobby_cfg, &admission, "AB12CD");
        assert_ne!(d1, d2);
        let lobby_cfg2 = RoomConfig {
            max_spectators: 5,
            ..RoomConfig::default()
        };
        assert_ne!(d2, compute_config_digest(&lobby_cfg2, &admission, "AB12CD"));

        let msg = ProtocolMessage::RoomConfig(RoomConfigMessage::from_configs(
            &lobby_cfg,
            &admission,
            CipherSuite::Aes256Gcm,
            d2.clone(),
        ));
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["type"], "room_config");
        assert_eq!(json["config_version"], MIN_CLIENT_VERSION);
        assert_eq!(json["proto"], 3);
        assert_eq!(json["cipher"], "aes256-gcm");
        assert_eq!(json["visibility"], "private");
        assert_eq!(json["max_players"], 4);
        assert_eq!(json["max_spectators"], 6);
        assert_eq!(json["allow_member_invite"], false);
        assert_eq!(json["invite_ticket_ttl_sec"], 600);
        assert_eq!(json["reconnect_window_sec"], 45);
        assert_eq!(json["config_digest"], d2);
        let back: ProtocolMessage = serde_json::from_value(json).unwrap();
        assert_eq!(back, msg);

        // RoomSession 便捷入口与独立函数使用同一摘要口径。
        let lobby = Lobby::new(lobby_cfg.clone(), "room-test", "房主", None).unwrap();
        let admission_obj = RoomAdmission::new(admission).unwrap();
        let session = RoomSession::new(lobby, admission_obj, SigAlgo::Ed25519, "00".repeat(32));
        assert_eq!(session.config_digest("AB12CD"), d2);
        assert_eq!(session.rejoin().resolve("rj1:", "dev"), None);
    }

    #[test]
    fn spectator_wire_messages_match_protocol_shapes() {
        let lobby = lobby_with_members();
        let restored = SpectatorRestored::rejoin(&lobby.spectators[0], true);
        let queued = SpectatorQueued::new(3, 1, 1_800_000_000_000, true);
        let cancelled = SpectatorWaitCancelled::new(3, SpectatorWaitCancelReason::TokenExpired);
        let messages = vec![
            (
                ProtocolMessage::SpectatorRestored(restored),
                "spectator_restored",
            ),
            (ProtocolMessage::SpectatorQueued(queued), "spectator_queued"),
            (
                ProtocolMessage::SpectatorWaitCancelled(cancelled),
                "spectator_wait_cancelled",
            ),
        ];
        let values: Vec<_> = messages
            .iter()
            .map(|(m, _)| serde_json::to_value(m).unwrap())
            .collect();
        assert_eq!(values[0]["type"], "spectator_restored");
        assert_eq!(values[0]["sid"], 1);
        assert_eq!(values[0]["name"], "观众甲");
        assert_eq!(values[0]["original_sid"], 1);
        assert_eq!(values[0]["reason"], "rejoin");
        assert_eq!(values[0]["lobby_backfilled"], true);
        assert_eq!(values[1]["type"], "spectator_queued");
        assert_eq!(values[1]["sid"], 3);
        assert_eq!(values[1]["position"], 1);
        assert_eq!(values[1]["token_expires_at"], 1_800_000_000_000u64);
        assert_eq!(values[1]["reason"], "seat_full");
        assert_eq!(values[1]["waiting_next_lobby"], true);
        assert_eq!(values[2]["type"], "spectator_wait_cancelled");
        assert_eq!(values[2]["sid"], 3);
        assert_eq!(values[2]["reason"], "token_expired");

        for ((msg, _), value) in messages.into_iter().zip(values) {
            let back: ProtocolMessage = serde_json::from_value(value).unwrap();
            assert_eq!(back, msg);
        }
        // 非 waiting_next_lobby 时该字段省略；其它取消原因枚举值正确。
        assert!(
            serde_json::to_value(ProtocolMessage::SpectatorQueued(SpectatorQueued::new(
                2, 2, 1, false
            )))
            .unwrap()
            .get("waiting_next_lobby")
            .is_none()
        );
        assert_eq!(
            serde_json::to_value(SpectatorWaitCancelReason::Cancelled).unwrap(),
            "cancelled"
        );
        assert_eq!(
            serde_json::to_value(SpectatorWaitCancelReason::Left).unwrap(),
            "left"
        );
        assert_eq!(
            serde_json::to_value(SpectatorRestoreReason::WaitQueue).unwrap(),
            "wait_queue"
        );
        assert_eq!(
            serde_json::to_value(SpectatorRestoreReason::NextLobby).unwrap(),
            "next_lobby"
        );
    }

    #[test]
    fn chat_ack_and_throttled_wire_shapes_round_trip() {
        let ack = ChatAck {
            channel: crate::chat::ChatChannel::Lobby,
            client_msg_id: "cid-1".into(),
            msg_id: 7,
            ts: 1_800_000_000_000,
            duplicate: false,
        };
        let throttled = ChatThrottled {
            retry_after_ms: 120,
            limit_state: crate::chat::ChatLimitState::Throttled,
            burst_count: 3,
            reset_after_ms: 2800,
        };
        let messages = vec![
            (ProtocolMessage::ChatAck(ack), "chat_ack"),
            (ProtocolMessage::ChatThrottled(throttled), "chat_throttled"),
        ];
        let values: Vec<_> = messages
            .iter()
            .map(|(m, _)| serde_json::to_value(m).unwrap())
            .collect();
        assert_eq!(values[0]["type"], "chat_ack");
        assert_eq!(values[0]["channel"], "lobby");
        assert_eq!(values[0]["client_msg_id"], "cid-1");
        assert_eq!(values[0]["msg_id"], 7);
        assert_eq!(values[0]["ts"], 1_800_000_000_000u64);
        assert_eq!(values[0]["duplicate"], false);
        assert_eq!(values[1]["type"], "chat_throttled");
        assert_eq!(values[1]["retry_after_ms"], 120);
        assert_eq!(values[1]["limit_state"], "throttled");
        assert_eq!(values[1]["burst_count"], 3);
        assert_eq!(values[1]["reset_after_ms"], 2800);
        for ((msg, _), value) in messages.into_iter().zip(values) {
            let back: ProtocolMessage = serde_json::from_value(value).unwrap();
            assert_eq!(back, msg);
        }
    }

    #[test]
    fn chat_delivery_wire_messages_match_protocol_shapes() {
        let chat = ChatMsg {
            msg_id: 11,
            client_msg_id: "cid-11".into(),
            from_role: crate::chat_room::ChatFromRole::Player,
            from_id: 2,
            name: "玩家二".into(),
            channel: crate::chat::ChatChannel::Player,
            text: "加油".into(),
            ts: 1_800_000_000_000,
            frame: 37,
        };
        let lobby_msg = LobbyChatMsg {
            msg_id: 12,
            msg_seq: 3,
            client_msg_id: "cid-12".into(),
            from_role: crate::chat_room::ChatFromRole::Host,
            from_id: 1,
            name: "房主".into(),
            text: "大厅消息".into(),
            ts: 1_800_000_000_100,
        };
        let recent = LobbyChatRecent {
            msgs: vec![lobby_msg.clone()],
            truncated: true,
        };
        let messages = vec![
            (ProtocolMessage::ChatMsg(chat), "chat_msg"),
            (ProtocolMessage::LobbyChatMsg(lobby_msg), "lobby_chat_msg"),
            (
                ProtocolMessage::LobbyChatRecent(recent),
                "lobby_chat_recent",
            ),
        ];
        let values: Vec<_> = messages
            .iter()
            .map(|(m, _)| serde_json::to_value(m).unwrap())
            .collect();
        assert_eq!(values[0]["type"], "chat_msg");
        assert_eq!(values[0]["msg_id"], 11);
        assert_eq!(values[0]["client_msg_id"], "cid-11");
        assert_eq!(values[0]["from_role"], "player");
        assert_eq!(values[0]["from_id"], 2);
        assert_eq!(values[0]["name"], "玩家二");
        assert_eq!(values[0]["channel"], "player");
        assert_eq!(values[0]["text"], "加油");
        assert_eq!(values[0]["ts"], 1_800_000_000_000u64);
        assert_eq!(values[0]["frame"], 37);
        assert_eq!(values[1]["type"], "lobby_chat_msg");
        assert_eq!(values[1]["msg_id"], 12);
        assert_eq!(values[1]["msg_seq"], 3);
        assert_eq!(values[1]["from_role"], "host");
        assert_eq!(values[1]["from_id"], 1);
        assert_eq!(values[1]["text"], "大厅消息");
        assert!(values[1].get("channel").is_none());
        assert!(values[1].get("frame").is_none());
        assert_eq!(values[2]["type"], "lobby_chat_recent");
        assert_eq!(values[2]["msgs"][0]["msg_id"], 12);
        assert_eq!(values[2]["msgs"][0]["msg_seq"], 3);
        assert_eq!(values[2]["msgs"][0]["text"], "大厅消息");
        assert!(values[2]["msgs"][0].get("channel").is_none());
        assert_eq!(values[2]["truncated"], true);
        for ((msg, _), value) in messages.into_iter().zip(values) {
            let back: ProtocolMessage = serde_json::from_value(value).unwrap();
            assert_eq!(back, msg);
        }
    }

    #[test]
    fn chat_log_full_wire_is_typed_and_roundtrips_without_identity_secrets() {
        use crate::chat::ChatChannel;
        use crate::chat_log::{ChatLogEntry, ChatLogFull, MatchChatLog};
        use crate::chat_room::ChatFromRole;

        let entry = ChatLogEntry {
            msg_id: 21,
            client_msg_id: "cid-21".into(),
            from_role: ChatFromRole::Spectator,
            from_id: 3,
            name: "观众甲".into(),
            channel: ChatChannel::Spectator,
            text: "好看".into(),
            ts: 1_800_000_000_000u64,
            frame: 9,
        };
        let mut log = MatchChatLog::new();
        // 通过完整日志构造同内容消息并验证线协议字段。
        let full = ChatLogFull {
            messages: vec![entry.clone()],
        };
        let msg = ProtocolMessage::ChatLogFull(full.clone());
        let value = serde_json::to_value(&msg).unwrap();
        assert_eq!(value["type"], "chat_log_full");
        assert_eq!(value["messages"][0]["msg_id"], 21);
        assert_eq!(value["messages"][0]["client_msg_id"], "cid-21");
        assert_eq!(value["messages"][0]["from_role"], "spectator");
        assert_eq!(value["messages"][0]["from_id"], 3);
        assert_eq!(value["messages"][0]["name"], "观众甲");
        assert_eq!(value["messages"][0]["channel"], "spectator");
        assert_eq!(value["messages"][0]["text"], "好看");
        assert_eq!(value["messages"][0]["ts"], 1_800_000_000_000u64);
        assert_eq!(value["messages"][0]["frame"], 9);
        // 录像/摘要不记录 device_id 与双公钥（v6.4 Q14 A）。
        let serialized = serde_json::to_string(&msg).unwrap();
        assert!(!serialized.contains("device_id"));
        assert!(!serialized.contains("pubkey"));
        let back: ProtocolMessage = serde_json::from_value(value).unwrap();
        assert_eq!(back, msg);
        assert_eq!(full.chat_sha256().len(), 64);

        // 空日志也可合法往返，哈希稳定。
        let empty = ProtocolMessage::ChatLogFull(ChatLogFull::default());
        let empty_value = serde_json::to_value(&empty).unwrap();
        assert_eq!(empty_value["type"], "chat_log_full");
        assert_eq!(empty_value["messages"].as_array().unwrap().len(), 0);
        let back_empty: ProtocolMessage = serde_json::from_value(empty_value).unwrap();
        assert_eq!(back_empty, empty);
        log.clear();
        assert_eq!(log.chat_sha256(), ChatLogFull::default().chat_sha256());
    }

    #[test]
    fn vote_messages_wire_shapes_and_roundtrip() {
        use crate::vote::{
            VoteBallot, VoteChoice, VoteEarlyCloseReason, VoteEligibleUpdate, VoteRemovalReason,
            VoteResult, VoteStart,
        };

        let start = ProtocolMessage::VoteStart(VoteStart {
            target_pid: 2,
            vote_round: 1,
            eligible: vec![1, 3],
            eligible_count: 2,
            deadline_ms: 65_000,
            frame: 42,
            auto: false,
        });
        let v = serde_json::to_value(&start).unwrap();
        assert_eq!(v["type"], "vote_start");
        assert_eq!(v["target_pid"], 2);
        assert_eq!(v["vote_round"], 1);
        assert_eq!(v["eligible"], serde_json::json!([1, 3]));
        assert_eq!(v["eligible_count"], 2);
        assert_eq!(v["deadline_ms"], 65_000);
        assert_eq!(v["frame"], 42);
        assert_eq!(v["auto"], false);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), start);

        let update = ProtocolMessage::VoteEligibleUpdate(VoteEligibleUpdate {
            target_pid: 2,
            vote_round: 1,
            eligible: vec![3],
            eligible_count: 1,
            votes_received: 0,
            removed_pid: 1,
            reason: VoteRemovalReason::VoterDisconnected,
            vote_deadline_ms: 65_000,
        });
        let v = serde_json::to_value(&update).unwrap();
        assert_eq!(v["type"], "vote_eligible_update");
        assert_eq!(v["removed_pid"], 1);
        assert_eq!(v["reason"], "voter_disconnected");
        assert_eq!(v["vote_deadline_ms"], 65_000);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), update);

        let result = ProtocolMessage::VoteResult(VoteResult {
            target_pid: 2,
            vote_round: 1,
            votes: vec![
                VoteBallot {
                    voter_pid: 1,
                    alive: true,
                    choice: VoteChoice::Forfeit,
                    voted: true,
                },
                VoteBallot {
                    voter_pid: 3,
                    alive: false,
                    choice: VoteChoice::KeepWaiting,
                    voted: false,
                },
            ],
            eligible: vec![1, 3],
            eligible_count: 2,
            removed_voters: vec![],
            forfeit: false,
            timed_out: true,
            early_closed_reason: None,
            cooldown_until_ms: Some(95_000),
        });
        let v = serde_json::to_value(&result).unwrap();
        assert_eq!(v["type"], "vote_result");
        assert_eq!(v["votes"][0]["choice"], "forfeit");
        assert_eq!(v["votes"][0]["voted"], true);
        assert_eq!(v["votes"][1]["choice"], "keep_waiting");
        assert_eq!(v["votes"][1]["voted"], false);
        assert_eq!(v["votes"][1]["alive"], false);
        assert_eq!(v["forfeit"], false);
        assert_eq!(v["timed_out"], true);
        assert!(v.get("early_closed_reason").is_none());
        assert_eq!(v["cooldown_until_ms"], 95_000);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), result);

        let no_voter = ProtocolMessage::VoteResult(VoteResult {
            target_pid: 2,
            vote_round: 2,
            votes: vec![],
            eligible: vec![],
            eligible_count: 0,
            removed_voters: vec![1],
            forfeit: false,
            timed_out: false,
            early_closed_reason: Some(VoteEarlyCloseReason::NoValidVoter),
            cooldown_until_ms: None,
        });
        let v = serde_json::to_value(&no_voter).unwrap();
        assert_eq!(v["early_closed_reason"], "no_valid_voter");
        assert_eq!(v["removed_voters"], serde_json::json!([1]));
        assert!(v.get("cooldown_until_ms").is_none());
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), no_voter);
    }

    #[test]
    fn paused_and_resumed_wire_shapes_and_roundtrip() {
        let paused = ProtocolMessage::Paused(Paused {
            reason: PauseReason::MultiDisconnect,
            who: 3,
            deadline_ms: 92_000,
            frame: 44,
            pending: vec![
                PausedPending {
                    target_pid: 2,
                    deadline_ms: 46_000,
                    vote_round: 1,
                    vote_deadline_ms: Some(65_000),
                    cooldown_until_ms: None,
                },
                PausedPending {
                    target_pid: 3,
                    deadline_ms: 92_000,
                    vote_round: 0,
                    vote_deadline_ms: None,
                    cooldown_until_ms: None,
                },
            ],
        });
        let v = serde_json::to_value(&paused).unwrap();
        assert_eq!(v["type"], "paused");
        assert_eq!(v["reason"], "multi_disconnect");
        assert_eq!(v["who"], 3);
        assert_eq!(v["deadline_ms"], 92_000);
        assert_eq!(v["frame"], 44);
        assert_eq!(v["pending"][0]["target_pid"], 2);
        assert_eq!(v["pending"][0]["vote_round"], 1);
        assert_eq!(v["pending"][0]["vote_deadline_ms"], 65_000);
        assert!(v["pending"][0].get("cooldown_until_ms").is_none());
        assert_eq!(v["pending"][1]["vote_round"], 0);
        assert!(v["pending"][1].get("vote_deadline_ms").is_none());
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), paused);

        let resumed = ProtocolMessage::Resumed(Resumed { frame: 45 });
        let v = serde_json::to_value(&resumed).unwrap();
        assert_eq!(v["type"], "resumed");
        assert_eq!(v["frame"], 45);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), resumed);
    }

    #[test]
    fn relay_consent_messages_wire_shapes_and_roundtrip() {
        let req = ProtocolMessage::RelayConsentReq(RelayConsentReq {
            room_id: "room-1".into(),
            host_pubkey: "host-pub".into(),
            expires_ms: 31_000,
            request_id: 1,
        });
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["type"], "relay_consent_req");
        assert_eq!(v["room_id"], "room-1");
        assert_eq!(v["host_pubkey"], "host-pub");
        assert_eq!(v["expires_ms"], 31_000);
        assert_eq!(v["request_id"], 1);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), req);

        let consent = ProtocolMessage::RelayConsent(RelayConsent {
            request_id: 1,
            accept: false,
        });
        let v = serde_json::to_value(&consent).unwrap();
        assert_eq!(v["type"], "relay_consent");
        assert_eq!(v["accept"], false);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), consent);

        let pause = ProtocolMessage::RelayConsentPause(RelayConsentPause {
            room_id: "room-1".into(),
            request_id: 1,
            candidate_pid: 2,
            expires_ms: 31_000,
            reason: RelayPauseReason::RelayConsent,
        });
        let v = serde_json::to_value(&pause).unwrap();
        assert_eq!(v["type"], "relay_consent_pause");
        assert_eq!(v["candidate_pid"], 2);
        assert_eq!(v["reason"], "relay_consent");
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), pause);

        let resume = ProtocolMessage::RelayConsentResume(RelayConsentResume {
            room_id: "room-1".into(),
            request_id: 1,
            result: RelayConsentResult::Timeout,
            next_candidate: true,
        });
        let v = serde_json::to_value(&resume).unwrap();
        assert_eq!(v["type"], "relay_consent_resume");
        assert_eq!(v["result"], "timeout");
        assert_eq!(v["next_candidate"], true);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), resume);

        let elected = ProtocolMessage::RelayElected(RelayElected {
            peer_id: 3,
            addr: "10.0.0.3:41000".into(),
            auto: Some(true),
        });
        let v = serde_json::to_value(&elected).unwrap();
        assert_eq!(v["type"], "relay_elected");
        assert_eq!(v["peer_id"], 3);
        assert_eq!(v["addr"], "10.0.0.3:41000");
        assert_eq!(v["auto"], true);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), elected);
        let manual = ProtocolMessage::RelayElected(RelayElected {
            peer_id: 2,
            addr: "10.0.0.2:41000".into(),
            auto: None,
        });
        let v = serde_json::to_value(&manual).unwrap();
        assert!(v.get("auto").is_none());
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), manual);
    }

    #[test]
    fn spectator_left_wire_shape_and_roundtrip() {
        for (reason, wire) in [
            (
                SpectatorLeftReason::HostReleasedDisconnected,
                "host_released_disconnected",
            ),
            (SpectatorLeftReason::LobbyTimeout, "lobby_timeout"),
            (
                SpectatorLeftReason::RoundEndUnreconnected,
                "round_end_unreconnected",
            ),
        ] {
            let msg = ProtocolMessage::SpectatorLeft(SpectatorLeft { sid: 7, reason });
            let v = serde_json::to_value(&msg).unwrap();
            assert_eq!(v["type"], "spectator_left");
            assert_eq!(v["sid"], 7);
            assert_eq!(v["reason"], wire);
            assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), msg);
        }
    }

    #[test]
    fn kick_ban_messages_wire_shapes_and_roundtrip() {
        let kicked = ProtocolMessage::Kicked(Kicked {
            role: KickRole::Player,
            pid: Some(3),
            sid: None,
            reason: KickReason::HostKick,
        });
        let v = serde_json::to_value(&kicked).unwrap();
        assert_eq!(v["type"], "kicked");
        assert_eq!(v["role"], "player");
        assert_eq!(v["pid"], 3);
        assert!(v.get("sid").is_none());
        assert_eq!(v["reason"], "host_kick");
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), kicked);

        let member_kicked = ProtocolMessage::MemberKicked(MemberKicked {
            role: KickRole::Spectator,
            pid: None,
            sid: Some(5),
            device_fp: Some("0123456789abcdef".into()),
            same_device_roles: vec![
                SameDeviceRole {
                    role: KickRole::Player,
                    pid: Some(2),
                    sid: None,
                    name: "玩家二".into(),
                    state: SameDeviceRoleState::DisconnectWaiting,
                },
                SameDeviceRole {
                    role: KickRole::Player,
                    pid: Some(4),
                    sid: None,
                    name: "玩家四".into(),
                    state: SameDeviceRoleState::Reserved,
                },
            ],
        });
        let v = serde_json::to_value(&member_kicked).unwrap();
        assert_eq!(v["type"], "member_kicked");
        assert_eq!(v["role"], "spectator");
        assert_eq!(v["sid"], 5);
        assert!(v.get("pid").is_none());
        assert_eq!(v["device_fp"], "0123456789abcdef");
        assert_eq!(v["same_device_roles"][0]["state"], "disconnect_waiting");
        assert_eq!(v["same_device_roles"][1]["state"], "reserved");
        assert_eq!(
            serde_json::from_value::<ProtocolMessage>(v).unwrap(),
            member_kicked
        );

        let evicted = ProtocolMessage::SessionEvicted(SessionEvicted {
            role: KickRole::Player,
            pid: Some(2),
            sid: None,
            reason: SessionEvictReason::SameDeviceKick,
            treatment: EvictTreatment::ImmediateForfeit,
        });
        let v = serde_json::to_value(&evicted).unwrap();
        assert_eq!(v["type"], "session_evicted");
        assert_eq!(v["reason"], "same_device_kick");
        assert_eq!(v["treatment"], "immediate_forfeit");
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), evicted);

        let unbanned = ProtocolMessage::MemberUnbanned(MemberUnbanned {
            role: KickRole::Spectator,
            pid: None,
            sid: Some(5),
            by: "host".into(),
            can_rejoin_now: false,
            reason: Some(UnbanBlockReason::SpectatorFull),
            seat_reserved: false,
            preserved_pid: None,
            preserved_series_score: None,
            series_generation: Some(2),
        });
        let v = serde_json::to_value(&unbanned).unwrap();
        assert_eq!(v["type"], "member_unbanned");
        assert_eq!(v["by"], "host");
        assert_eq!(v["can_rejoin_now"], false);
        assert_eq!(v["reason"], "spectator_full");
        assert_eq!(v["seat_reserved"], false);
        assert_eq!(v["series_generation"], 2);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), unbanned);

        let player_unbanned = MemberUnbanned {
            role: KickRole::Player,
            pid: Some(3),
            sid: None,
            by: "host".into(),
            can_rejoin_now: false,
            reason: Some(UnbanBlockReason::RoundInProgress),
            seat_reserved: true,
            preserved_pid: Some(3),
            preserved_series_score: Some(4),
            series_generation: Some(1),
        };
        let v = serde_json::to_value(ProtocolMessage::MemberUnbanned(player_unbanned)).unwrap();
        assert_eq!(v["reason"], "round_in_progress");
        assert_eq!(v["seat_reserved"], true);
        assert_eq!(v["preserved_pid"], 3);
        assert_eq!(v["preserved_series_score"], 4);
        assert_eq!(UnbanBlockReason::MidgameSpectateDisabled, UnbanBlockReason::MidgameSpectateDisabled);
        assert_eq!(
            serde_json::to_value(UnbanBlockReason::MidgameSpectateDisabled).unwrap(),
            "midgame_spectate_disabled"
        );
    }

    #[test]
    fn player_forfeit_wire_shapes_and_roundtrip() {
        let voluntary = ProtocolMessage::PlayerForfeit(PlayerForfeit {
            pid: 2,
            reason: ForfeitReason::VoluntaryForfeit,
            continued: true,
            frame: 120,
            series_score_before: Some(1),
            remaining_players: vec![1, 3, 4],
            reserved_seat: true,
            via_same_device_kick: None,
            last_player_remaining: None,
        });
        let v = serde_json::to_value(&voluntary).unwrap();
        assert_eq!(v["type"], "player_forfeit");
        assert_eq!(v["pid"], 2);
        assert_eq!(v["reason"], "voluntary_forfeit");
        assert_eq!(v["continued"], true);
        assert_eq!(v["frame"], 120);
        assert_eq!(v["series_score_before"], 1);
        assert_eq!(v["remaining_players"], serde_json::json!([1, 3, 4]));
        assert_eq!(v["reserved_seat"], true);
        assert!(v.get("via_same_device_kick").is_none());
        assert!(v.get("last_player_remaining").is_none());
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), voluntary);

        let disconnect = ProtocolMessage::PlayerForfeit(PlayerForfeit {
            pid: 3,
            reason: ForfeitReason::DisconnectForfeit,
            continued: false,
            frame: 300,
            series_score_before: None,
            remaining_players: vec![1],
            reserved_seat: true,
            via_same_device_kick: None,
            last_player_remaining: Some(true),
        });
        let v = serde_json::to_value(&disconnect).unwrap();
        assert_eq!(v["reason"], "disconnect_forfeit");
        assert_eq!(v["continued"], false);
        assert!(v.get("series_score_before").is_none());
        assert_eq!(v["last_player_remaining"], true);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), disconnect);

        let kicked = ProtocolMessage::PlayerForfeit(PlayerForfeit {
            pid: 4,
            reason: ForfeitReason::VoluntaryForfeit,
            continued: true,
            frame: 50,
            series_score_before: Some(3),
            remaining_players: vec![1, 2, 3],
            reserved_seat: true,
            via_same_device_kick: Some(true),
            last_player_remaining: None,
        });
        let v = serde_json::to_value(&kicked).unwrap();
        assert_eq!(v["via_same_device_kick"], true);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), kicked);
    }

    #[test]
    fn end_and_room_closing_wire_shapes_and_roundtrip() {
        let end = ProtocolMessage::End(EndMessage {
            match_id: "m-1".into(),
            round_no: 2,
            series_id: Some("s-1".into()),
            series_round_no: 2,
            outcome: EndOutcome::Win,
            winner: Some(1),
            scores: vec![7, 5, 6],
            reason: EndReason::LastPlayerRemaining,
            forfeited_by: vec![3],
            series_complete: false,
            series_status: SeriesStatus::Active,
            series_aborted_reason: None,
            series_winner: None,
            series_score: vec![2, 1, 0],
            withdrawn: vec![],
            total_frames: 213,
            chat_log_sha256: "ab".repeat(32),
        });
        let v = serde_json::to_value(&end).unwrap();
        assert_eq!(v["type"], "end");
        assert_eq!(v["match_id"], "m-1");
        assert_eq!(v["round_no"], 2);
        assert_eq!(v["series_id"], "s-1");
        assert_eq!(v["series_round_no"], 2);
        assert_eq!(v["outcome"], "win");
        assert_eq!(v["winner"], 1);
        assert_eq!(v["scores"], serde_json::json!([7, 5, 6]));
        assert_eq!(v["reason"], "last_player_remaining");
        assert_eq!(v["forfeited_by"], serde_json::json!([3]));
        assert_eq!(v["series_complete"], false);
        assert_eq!(v["series_status"], "active");
        assert!(v.get("series_aborted_reason").is_none());
        assert!(v.get("series_winner").is_some_and(|x| x.is_null()));
        assert_eq!(v["series_score"], serde_json::json!([2, 1, 0]));
        assert_eq!(v["withdrawn"], serde_json::json!([]));
        assert_eq!(v["total_frames"], 213);
        assert_eq!(v["chat_log_sha256"], "ab".repeat(32));
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), end);

        let disbanded = ProtocolMessage::End(EndMessage {
            match_id: "m-1".into(),
            round_no: 3,
            series_id: Some("s-1".into()),
            series_round_no: 3,
            outcome: EndOutcome::Draw,
            winner: None,
            scores: vec![4, 4],
            reason: EndReason::HostDisbanded,
            forfeited_by: vec![1],
            series_complete: false,
            series_status: SeriesStatus::Aborted,
            series_aborted_reason: Some("host_disbanded".into()),
            series_winner: None,
            series_score: vec![1, 3],
            withdrawn: vec![2],
            total_frames: 90,
            chat_log_sha256: "cd".repeat(32),
        });
        let v = serde_json::to_value(&disbanded).unwrap();
        assert_eq!(v["reason"], "host_disbanded");
        assert_eq!(v["outcome"], "draw");
        assert!(v["winner"].is_null());
        assert_eq!(v["series_status"], "aborted");
        assert_eq!(v["series_aborted_reason"], "host_disbanded");
        assert_eq!(v["withdrawn"], serde_json::json!([2]));
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), disbanded);

        for (reason, tag) in [
            (RoomClosingReason::HostClosed, "host_closed"),
            (RoomClosingReason::HostDisbanded, "host_disbanded"),
            (RoomClosingReason::Aborted, "aborted"),
            (
                RoomClosingReason::HostDisconnectForfeit,
                "host_disconnect_forfeit",
            ),
            (RoomClosingReason::HostLobbyTimeout, "host_lobby_timeout"),
        ] {
            let msg = ProtocolMessage::RoomClosing(RoomClosing::new(reason, "ROOM01", "n-1"));
            let v = serde_json::to_value(&msg).unwrap();
            assert_eq!(v["type"], "room_closing");
            assert_eq!(v["reason"], tag);
            assert_eq!(v["room_id"], "ROOM01");
            assert_eq!(v["nonce"], "n-1");
            assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), msg);
        }
        for (reason, tag) in [
            (EndReason::Normal, "normal"),
            (EndReason::TimeUp, "time_up"),
            (EndReason::BoardFull, "board_full"),
            (EndReason::DisconnectForfeit, "disconnect_forfeit"),
            (EndReason::VoluntaryForfeit, "voluntary_forfeit"),
            (EndReason::HostDisbanded, "host_disbanded"),
            (EndReason::LastPlayerRemaining, "last_player_remaining"),
            (EndReason::Aborted, "aborted"),
        ] {
            assert_eq!(serde_json::to_value(reason).unwrap(), tag);
        }
        for (outcome, tag) in [
            (EndOutcome::Win, "win"),
            (EndOutcome::Draw, "draw"),
            (EndOutcome::Aborted, "aborted"),
        ] {
            assert_eq!(serde_json::to_value(outcome).unwrap(), tag);
        }
    }

    #[test]
    fn start_return_lobby_and_new_series_wire_shapes_and_roundtrip() {
        let start = ProtocolMessage::Start(StartMessage {
            match_id: "m-2".into(),
            round_no: 2,
            frame: 0,
            frame_seed: 42,
            series_id: Some("s-1".into()),
            series_mode: SeriesMode::FirstToN,
            series_round_no: 2,
            series_score: vec![1, 0],
            series_locked: true,
            room_kind: RoomKind::Multiplayer,
            spawn_assignments: vec![
                snake_core::SpawnAssignment {
                    pid: 1,
                    slot: 0,
                    head: [10, 2],
                    dir: snake_core::Dir::Down,
                    body: vec![[10, 2], [10, 1], [10, 0]],
                },
                snake_core::SpawnAssignment {
                    pid: 2,
                    slot: 1,
                    head: [21, 21],
                    dir: snake_core::Dir::Up,
                    body: vec![[21, 21], [21, 22], [21, 23]],
                },
            ],
        });
        let v = serde_json::to_value(&start).unwrap();
        assert_eq!(v["type"], "start");
        assert_eq!(v["frame"], 0);
        assert_eq!(v["frame_seed"], 42);
        assert_eq!(v["series_mode"], "first_to_n");
        assert_eq!(v["series_locked"], true);
        assert_eq!(v["room_kind"], "multiplayer");
        assert_eq!(v["spawn_assignments"][0]["pid"], 1);
        assert_eq!(v["spawn_assignments"][0]["head"], serde_json::json!([10, 2]));
        assert_eq!(v["spawn_assignments"][1]["slot"], 1);
        // 序列化→反序列化逐字段相等（spawn 分配字段保持 snake_case dir）。
        let text = serde_json::to_string(&start).unwrap();
        assert_eq!(serde_json::from_str::<ProtocolMessage>(&text).unwrap(), start);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), start);

        let lobby_players = lobby_with_members();
        let ret = ProtocolMessage::ReturnLobby(ReturnLobbyMessage {
            after_match_id: "m-2".into(),
            room_phase: RoomPhase::Lobby,
            players: lobby_players
                .players
                .iter()
                .map(WelcomePlayer::from_slot)
                .collect(),
            spectators: lobby_players
                .spectators
                .iter()
                .map(WelcomeSpectator::from_slot)
                .collect(),
            standings: Vec::new(),
            series_id: Some("s-1".into()),
            series_mode: SeriesMode::FixedRounds,
            series_round_no: 1,
            series_score: vec![3, 0],
            series_complete: false,
            series_status: crate::SeriesStatus::Active,
            series_locked: true,
            series_winner: None,
            withdrawn: vec![],
            allow_spectator_to_player: false,
            can_start_new_series: false,
            can_start_standalone: true,
        });
        let v = serde_json::to_value(&ret).unwrap();
        assert_eq!(v["type"], "return_lobby");
        assert_eq!(v["room_phase"], "lobby");
        assert_eq!(v["series_locked"], true);
        assert_eq!(v["allow_spectator_to_player"], false);
        assert_eq!(v["can_start_new_series"], false);
        assert_eq!(v["can_start_standalone"], true);
        assert!(v.get("series_winner").is_some_and(|x| x.is_null()));
        assert_eq!(v["players"].as_array().unwrap().len(), 3);
        assert_eq!(v["spectators"][0]["name"], "观众甲");
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), ret);

        let new_series = ProtocolMessage::NewSeries(NewSeriesMessage {
            series_id: "s-2".into(),
            series_mode: SeriesMode::FixedRounds,
            series_target_n: None,
            series_rounds: Some(3),
            series_round_no: 0,
            series_score: vec![0, 0],
            series_status: crate::SeriesStatus::Active,
            series_locked: true,
        });
        let v = serde_json::to_value(&new_series).unwrap();
        assert_eq!(v["type"], "new_series");
        assert_eq!(v["series_rounds"], 3);
        assert!(v.get("series_target_n").is_none());
        assert_eq!(v["series_round_no"], 0);
        assert_eq!(v["series_status"], "active");
        assert_eq!(v["series_locked"], true);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), new_series);

        let ftn = NewSeriesMessage {
            series_id: "s-3".into(),
            series_mode: SeriesMode::FirstToN,
            series_target_n: Some(3),
            series_rounds: None,
            series_round_no: 0,
            series_score: vec![],
            series_status: crate::SeriesStatus::Active,
            series_locked: true,
        };
        let v = serde_json::to_value(&ftn).unwrap();
        assert_eq!(v["series_target_n"], 3);
        assert!(v.get("series_rounds").is_none());
    }

    #[test]
    fn seat_released_wire_shape_and_roundtrip() {
        let msg = ProtocolMessage::SeatReleased(SeatReleased {
            target_pid: 3,
            reason: SeatReleaseReason::HostForceRelease,
            remaining_players: 2,
            seats_free: 2,
        });
        let v = serde_json::to_value(&msg).unwrap();
        assert_eq!(v["type"], "seat_released");
        assert_eq!(v["target_pid"], 3);
        assert_eq!(v["reason"], "host_force_release");
        assert_eq!(v["remaining_players"], 2);
        assert_eq!(v["seats_free"], 2);
        // 不携带判负/拉黑字段：强释不是本局判负（不进 forfeited_by[]）。
        assert!(v.get("forfeited_by").is_none());
        assert!(v.get("banned").is_none());
        let text = serde_json::to_string(&msg).unwrap();
        assert_eq!(serde_json::from_str::<ProtocolMessage>(&text).unwrap(), msg);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), msg);
    }

    #[test]
    fn input_and_state_wire_shapes_and_roundtrip() {
        use snake_core::Dir;

        let inp = ProtocolMessage::Input(InputMessage {
            pid: 1,
            seq: 7,
            dir: Dir::Up,
        });
        let v = serde_json::to_value(&inp).unwrap();
        assert_eq!(v, serde_json::json!({"type": "input", "pid": 1, "seq": 7, "dir": "up"}));
        assert_eq!(
            serde_json::from_value::<ProtocolMessage>(v.clone()).unwrap(),
            inp
        );

        let state = ProtocolMessage::State(StateMessage {
            frame: 137,
            status: StateStatus::Running,
            snakes: vec![
                StateSnake {
                    pid: 1,
                    alive: true,
                    head: [9, 7],
                    body: vec![[9, 7], [9, 8], [9, 9]],
                    dir: Dir::Up,
                    score: 4,
                },
                StateSnake {
                    pid: 3,
                    alive: false,
                    head: [5, 5],
                    body: vec![[5, 5]],
                    dir: Dir::Down,
                    score: 6,
                },
            ],
            foods: vec![[5, 3], [18, 20], [29, 1]],
            corpse_foods: vec![],
            obstacles: vec![],
            applied_inputs: vec![StateInput { pid: 1, dir: Dir::Up }],
        });
        let v = serde_json::to_value(&state).unwrap();
        assert_eq!(v["type"], "state");
        assert_eq!(v["frame"], 137);
        assert_eq!(v["status"], "running");
        assert_eq!(
            v["snakes"][0],
            serde_json::json!({
                "pid": 1,
                "alive": true,
                "head": [9, 7],
                "body": [[9, 7], [9, 8], [9, 9]],
                "dir": "up",
                "score": 4
            })
        );
        assert_eq!(v["snakes"][1]["alive"], false);
        assert_eq!(v["foods"], serde_json::json!([[5, 3], [18, 20], [29, 1]]));
        assert_eq!(v["applied_inputs"], serde_json::json!([{"pid": 1, "dir": "up"}]));
        // 无尸体食物/障碍时扩展字段不出现，与方案 §10.1 示例逐字段一致。
        assert!(v.get("corpse_foods").is_none());
        assert!(v.get("obstacles").is_none());
        let text = serde_json::to_string(&state).unwrap();
        assert_eq!(serde_json::from_str::<ProtocolMessage>(&text).unwrap(), state);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), state);

        // 有尸体食物/障碍时扩展字段出现且可往返。
        let extended = StateMessage {
            corpse_foods: vec![[1, 2]],
            obstacles: vec![[3, 4]],
            status: StateStatus::Ended,
            ..match state {
                ProtocolMessage::State(s) => s,
                _ => unreachable!(),
            }
        };
        let v = serde_json::to_value(ProtocolMessage::State(extended.clone())).unwrap();
        assert_eq!(v["status"], "ended");
        assert_eq!(v["corpse_foods"], serde_json::json!([[1, 2]]));
        assert_eq!(v["obstacles"], serde_json::json!([[3, 4]]));
        assert_eq!(
            serde_json::from_value::<ProtocolMessage>(v).unwrap(),
            ProtocolMessage::State(extended)
        );
    }

    #[test]
    fn series_choice_messages_wire_shapes_and_roundtrip() {
        use crate::series::LastChoice;
        let req = SeriesLastChoiceReq {
            series_id: "s-1".into(),
            target_pid: 2,
            options: vec![LastChoice::FinishNow, LastChoice::Continue],
            deadline_ms: 30_000,
        };
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "series_id": "s-1",
                "target_pid": 2,
                "options": ["finish_now", "continue"],
                "deadline_ms": 30000
            })
        );
        let m = ProtocolMessage::SeriesLastChoiceReq(req);
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(v["type"], "series_last_choice_req");
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), m);

        let c = ProtocolMessage::SeriesLastChoice(SeriesLastChoiceMessage {
            series_id: "s-1".into(),
            choice: LastChoice::Continue,
        });
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "series_last_choice", "series_id": "s-1", "choice": "continue"})
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), c);

        let r = ProtocolMessage::SeriesLastChoiceResult(SeriesLastChoiceResult {
            series_id: "s-1".into(),
            target_pid: 2,
            choice: LastChoice::Continue,
        });
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "type": "series_last_choice_result",
                "series_id": "s-1",
                "target_pid": 2,
                "choice": "continue"
            })
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), r);

        let f = ProtocolMessage::SeriesFinished(SeriesFinished {
            series_id: "s-1".into(),
            series_status: SeriesStatus::Completed,
            series_complete: true,
            series_winner: Some(2),
        });
        let v = serde_json::to_value(&f).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "type": "series_finished",
                "series_id": "s-1",
                "series_status": "completed",
                "series_complete": true,
                "series_winner": 2
            })
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), f);
    }

    #[test]
    fn auto_start_messages_wire_shapes_and_roundtrip() {
        use crate::lobby::{AutoStartCancelReason, AutoStartPauseReason};
        let countdown = ProtocolMessage::AutoStartCountdown(AutoStartCountdown {
            seconds: 3,
            start_at_ms: 4000,
        });
        let v = serde_json::to_value(&countdown).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "auto_start_countdown", "seconds": 3, "start_at_ms": 4000})
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), countdown);

        let cancelled = ProtocolMessage::AutoStartCancelled(AutoStartCancelled {
            reason: AutoStartCancelReason::HostMenuOpened,
        });
        let v = serde_json::to_value(&cancelled).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "auto_start_cancelled", "reason": "host_menu_opened"})
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), cancelled);

        for (reason, text) in [
            (AutoStartPauseReason::HostDisconnected, "host_disconnected"),
            (AutoStartPauseReason::HostConfirmDialog, "host_confirm_dialog"),
        ] {
            let paused = ProtocolMessage::AutoStartPaused(AutoStartPaused {
                reason,
                remaining_ms: 2500,
            });
            let v = serde_json::to_value(&paused).unwrap();
            assert_eq!(
                v,
                serde_json::json!({"type": "auto_start_paused", "reason": text, "remaining_ms": 2500})
            );
            assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), paused);
        }

        let resumed = ProtocolMessage::AutoStartResumed(AutoStartResumed { remaining_ms: 1200 });
        let v = serde_json::to_value(&resumed).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "auto_start_resumed", "remaining_ms": 1200})
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), resumed);

        let skip = ProtocolMessage::AutoStartSkip(AutoStartSkip {
            reason: AutoStartSkipReason::HostSkipCountdown,
        });
        let v = serde_json::to_value(&skip).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "auto_start_skip", "reason": "host_skip_countdown"})
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), skip);
    }

    #[test]
    fn lobby_member_messages_wire_shapes_and_roundtrip() {
        let ready = ProtocolMessage::Ready(ReadyMessage {
            pid: 2,
            ready: true,
        });
        let v = serde_json::to_value(&ready).unwrap();
        assert_eq!(v, serde_json::json!({"type": "ready", "pid": 2, "ready": true}));
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), ready);

        let updated = ProtocolMessage::MembersUpdated(MembersUpdated {
            players: vec![
                WelcomePlayer {
                    pid: 1,
                    name: "房主".into(),
                    join_seq: 1,
                    is_ai: false,
                    ai_difficulty: None,
                    withdrawn: false,
                    online: true,
                    ready: true,
                    reserved: false,
                },
                WelcomePlayer {
                    pid: 3,
                    name: "AI-hard-1".into(),
                    join_seq: 3,
                    is_ai: true,
                    ai_difficulty: Some(AiDifficulty::Hard),
                    withdrawn: false,
                    online: true,
                    ready: true,
                    reserved: false,
                },
            ],
            spectators: vec![WelcomeSpectator {
                sid: 1,
                name: "观众甲".into(),
                join_seq: 2,
                online: true,
            }],
            round_no: 2,
            series_locked: false,
        });
        let v = serde_json::to_value(&updated).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "type": "members_updated",
                "players": [
                    {"pid": 1, "name": "房主", "join_seq": 1, "is_ai": false, "withdrawn": false, "online": true, "ready": true, "reserved": false},
                    {"pid": 3, "name": "AI-hard-1", "join_seq": 3, "is_ai": true, "ai_difficulty": "hard", "withdrawn": false, "online": true, "ready": true, "reserved": false}
                ],
                "spectators": [{"sid": 1, "name": "观众甲", "join_seq": 2, "online": true}],
                "round_no": 2,
                "series_locked": false
            })
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), updated);

        let switched = ProtocolMessage::MemberSwitched(MemberSwitched {
            sid: 1,
            new_pid: 4,
            name: "观众甲".into(),
            at_round_no: 3,
        });
        let v = serde_json::to_value(&switched).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "member_switched", "sid": 1, "new_pid": 4, "name": "观众甲", "at_round_no": 3})
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), switched);

        let add = ProtocolMessage::AiAdd(AiAdd {
            count: 2,
            difficulties: vec![AiDifficulty::Easy, AiDifficulty::Hard],
        });
        let v = serde_json::to_value(&add).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "ai_add", "count": 2, "difficulties": ["easy", "hard"]})
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), add);

        let remove = ProtocolMessage::AiRemove(AiRemove { pid: 3 });
        let v = serde_json::to_value(&remove).unwrap();
        assert_eq!(v, serde_json::json!({"type": "ai_remove", "pid": 3}));
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), remove);

        let change = ProtocolMessage::AiChangeDifficulty(AiChangeDifficulty {
            pid: 3,
            new_difficulty: AiDifficulty::Normal,
        });
        let v = serde_json::to_value(&change).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "ai_change_difficulty", "pid": 3, "new_difficulty": "normal"})
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), change);
    }

    #[test]
    fn invite_messages_wire_shapes_and_roundtrip() {
        let req = ProtocolMessage::InviteRequest(InviteRequest {
            kind: Role::Spectator,
        });
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "invite_request", "kind": "spectator"})
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), req);

        let issued = ProtocolMessage::InviteIssued(InviteIssued {
            code_kind: InviteCodeKind::RoomCode,
            code6: "ABCDEF".into(),
            psk: "AB12CD".into(),
            role: Role::Player,
            visibility: Visibility::Private,
            short_ticket: "7KQ2M9XP".into(),
            ticket_uses: InviteTicketUses::One,
            oneclick_url: "snake-ss://invite?ticket=snkt1:aa&code=ABCDEF&role=P".into(),
            pw_enc: None,
            expires_at: 1_700_000_000_000,
        });
        let v = serde_json::to_value(&issued).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "type": "invite_issued",
                "code_kind": "room_code",
                "code6": "ABCDEF",
                "psk": "AB12CD",
                "role": "player",
                "visibility": "private",
                "short_ticket": "7KQ2M9XP",
                "ticket_uses": 1,
                "oneclick_url": "snake-ss://invite?ticket=snkt1:aa&code=ABCDEF&role=P",
                "expires_at": 1_700_000_000_000u64
            })
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), issued);

        // 观战邀请：ticket_uses 为字符串 "reusable"，pw_enc 可选出现。
        let spectator = ProtocolMessage::InviteIssued(InviteIssued {
            code_kind: InviteCodeKind::SpectatorCode,
            code6: "GHJKLM".into(),
            psk: "AB12CD".into(),
            role: Role::Spectator,
            visibility: Visibility::Hidden,
            short_ticket: "8PNR3WYZ".into(),
            ticket_uses: InviteTicketUses::Reusable,
            oneclick_url: "snake-ss://invite?ticket=snkt1:bb&code=GHJKLM&role=S".into(),
            pw_enc: Some("enc:abcd".into()),
            expires_at: 42,
        });
        let v = serde_json::to_value(&spectator).unwrap();
        assert_eq!(v["ticket_uses"], "reusable");
        assert_eq!(v["code_kind"], "spectator_code");
        assert_eq!(v["pw_enc"], "enc:abcd");
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), spectator);

        // 非法 ticket_uses 拒绝。
        let mut bad = serde_json::to_value(&issued).unwrap();
        bad["ticket_uses"] = serde_json::json!(2);
        assert!(serde_json::from_value::<ProtocolMessage>(bad).is_err());
        let mut bad = serde_json::to_value(&issued).unwrap();
        bad["ticket_uses"] = serde_json::json!("forever");
        assert!(serde_json::from_value::<ProtocolMessage>(bad).is_err());

        let err = ProtocolMessage::Error(ErrorMessage {
            code: "invite_rate_limited".into(),
            msg: "邀请过于频繁".into(),
            retry_after_ms: Some(3200),
        });
        let v = serde_json::to_value(&err).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "error", "code": "invite_rate_limited", "msg": "邀请过于频繁", "retry_after_ms": 3200})
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), err);
        let simple = ProtocolMessage::Error(ErrorMessage {
            code: "not_host".into(),
            msg: "仅房主可操作".into(),
            retry_after_ms: None,
        });
        let v = serde_json::to_value(&simple).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "error", "code": "not_host", "msg": "仅房主可操作"})
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), simple);
    }

    #[test]
    fn decide_message_wire_shape_and_roundtrip() {
        let decide = ProtocolMessage::Decide(DecideMessage {
            choice: VoteChoice::Forfeit,
            target_pid: 2,
            vote_round: 1,
        });
        let v = serde_json::to_value(&decide).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "decide", "choice": "forfeit", "target_pid": 2, "vote_round": 1})
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), decide);

        let keep = ProtocolMessage::Decide(DecideMessage {
            choice: VoteChoice::KeepWaiting,
            target_pid: 3,
            vote_round: 2,
        });
        let v = serde_json::to_value(&keep).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "decide", "choice": "keep_waiting", "target_pid": 3, "vote_round": 2})
        );
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), keep);

        // 非法 choice 拒绝。
        let mut bad = serde_json::to_value(&decide).unwrap();
        bad["choice"] = serde_json::json!("kick");
        assert!(serde_json::from_value::<ProtocolMessage>(bad).is_err());
    }

    #[test]
    fn switch_role_and_switch_rejected_wire_shapes_and_roundtrip() {
        let switch = ProtocolMessage::SwitchRole(SwitchRoleMessage {
            proto: PROTOCOL_VERSION,
            role: Role::Player,
            psk_proof: "ab".repeat(32),
            invite_ticket: None,
            client_ver: MIN_CLIENT_VERSION.to_owned(),
        });
        let v = serde_json::to_value(&switch).unwrap();
        assert_eq!(v["type"], "switch_role");
        assert_eq!(v["proto"], PROTOCOL_VERSION);
        assert_eq!(v["role"], "player");
        assert_eq!(v["psk_proof"], "ab".repeat(32));
        assert!(v.get("invite_ticket").is_none());
        assert_eq!(v["client_ver"], MIN_CLIENT_VERSION);
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), switch);

        let with_ticket = ProtocolMessage::SwitchRole(SwitchRoleMessage {
            proto: PROTOCOL_VERSION,
            role: Role::Player,
            psk_proof: "cd".repeat(32),
            invite_ticket: Some("SNK-P-abc".into()),
            client_ver: MIN_CLIENT_VERSION.to_owned(),
        });
        let v = serde_json::to_value(&with_ticket).unwrap();
        assert_eq!(v["invite_ticket"], "SNK-P-abc");
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), with_ticket);

        let cases = [
            (SwitchRejectReason::BadPsk, "bad_psk"),
            (SwitchRejectReason::RoomFull, "room_full"),
            (SwitchRejectReason::InviteRequired, "invite_required"),
            (SwitchRejectReason::InviteUsed, "invite_used"),
            (SwitchRejectReason::NotInLobby, "not_in_lobby"),
            (SwitchRejectReason::SeriesLocked, "series_locked"),
            (SwitchRejectReason::RoleNotSpectator, "role_not_spectator"),
            (SwitchRejectReason::RoleAlreadyActive, "role_already_active"),
            (SwitchRejectReason::HostUnavailable, "host_unavailable"),
        ];
        for (reason, code) in cases {
            let msg = ProtocolMessage::SwitchRejected(SwitchRejected { reason });
            let v = serde_json::to_value(&msg).unwrap();
            assert_eq!(
                v,
                serde_json::json!({"type": "switch_rejected", "reason": code})
            );
            assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), msg);
        }
    }

    #[test]
    fn ping_pong_bye_wire_shapes_and_roundtrip() {
        let ping = ProtocolMessage::Ping(Ping { t: 123_456 });
        let v = serde_json::to_value(&ping).unwrap();
        assert_eq!(v, serde_json::json!({"type": "ping", "t": 123_456u64}));
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), ping);

        let pong = ProtocolMessage::Pong(Pong { t: 123_456 });
        let v = serde_json::to_value(&pong).unwrap();
        assert_eq!(v, serde_json::json!({"type": "pong", "t": 123_456u64}));
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), pong);

        for (reason, wire) in [
            (ByeReason::LeaveLobby, "leave_lobby"),
            (ByeReason::ActiveQuit, "active_quit"),
            (ByeReason::Disconnect, "disconnect"),
        ] {
            assert_eq!(reason.as_str(), wire);
            let msg = ProtocolMessage::Bye(Bye { reason });
            let v = serde_json::to_value(&msg).unwrap();
            assert_eq!(v, serde_json::json!({"type": "bye", "reason": wire}));
            assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), msg);
        }

        // 缺少 t / 非法 reason 拒绝。
        assert!(serde_json::from_value::<ProtocolMessage>(serde_json::json!({"type": "ping"})).is_err());
        let mut bad = serde_json::to_value(&ping).unwrap();
        bad["t"] = serde_json::json!(-1);
        assert!(serde_json::from_value::<ProtocolMessage>(bad).is_err());
        let mut bad_bye = serde_json::to_value(ProtocolMessage::Bye(Bye { reason: ByeReason::LeaveLobby })).unwrap();
        bad_bye["reason"] = serde_json::json!("host_quit");
        assert!(serde_json::from_value::<ProtocolMessage>(bad_bye).is_err());
    }
}
