//! snake-ss 房间协议与房间状态机基础层（P2 起步，纯离线、无网络 IO）。
//!
//! 当前已实现且被单元测试覆盖的部分：
//! - 协议版本常量、角色枚举（`Role`）；
//! - 房间规则校验工具（PSK、6 位码、昵称/房间名、聊天文本规范化、码生成）；
//! - 设备标识 `device_id`、PoP/跨套件绑定签名载荷、TOFU 公钥↔设备映射；
//! - 等待大厅状态机（玩家/观众入房、就绪、AI 补位、观众转玩家、强制释放保留席位、
//!   开局门禁 R158/R159/R178、3 秒自动开始倒计时与取消/重排、回到等待大厅）；
//! - 握手状态机与防暴力限流（`auth_challenge`/`hello` 消息、版本门禁、PoP 与 TOFU、
//!   单连接退避、设备 24h 周期 PSK 冷却、IP 固定 10 秒建连窗口与 pop_invalid 连续计数）；
//! - 真实密码学实现（Ed25519/SM2 双设备身份生成与签名验签、跨套件交叉签名、
//!   Argon2id 与 HKDF-SM3 的 PSK 确认值派生）；
//! - 设备身份文件落盘与自检（`identity.rs`：双私钥文件、`device_identity.json` 重建与防误覆盖）；
//! - 邀请票据账本（`invite.rs`：主机签名票据、玩家一次性/观战可复用、手动短串 `SNK-S` 与一键链接）；
//! - 房间准入控制（`admission.rs`：公开/私人/隐藏可见性、邀请权限与 5 秒频控、票据消耗时机）。
//! - 房间会话层（`session.rs`：把准入层接入已认证 `hello`/`switch_role` 与等待大厅、邀请签发）。
//! - 重连令牌账本（`rejoin.rs`：`rejoin_token` 随机凭据绑定席位与 `device_id`，可作废/重签，玩家原席恢复）。
//! - 踢人/拉黑与解除拉黑（`kick.rs`：按 `device_id` 拉黑、踢人确认同设备其他身份、
//!   同设备另一会话联动按主动退出结算、`unban` 后各身份能否立即重入）。
//! - 掉线暂停（`pause.rs`）、中继同意（`relay_consent.rs`）、观战等待队列/提前释放
//!   （`spectator_queue.rs` / `spectator_exit.rs`）、掉线投票（`vote.rs`）、系列赛账本（`series.rs`）、
//!   聊天限流/去重与聊天记录哈希（`chat*.rs`、`chat_log.rs`）、对局判负离房与 `forfeited_by[]`
//!   （`forfeit.rs`）、对局结算 `end` 与房间销毁 `room_closing`（`settle.rs`）、开局 `start` /
//!   回等待大厅 `return_lobby` / 新系列赛 `new_series` 消息组装（`round_flow.rs`）、
//!   强制释放保留席位 `seat_released` 与二次确认/倒计时/系列赛联动（`seat_release.rs`）、
//!   对局每 tick 全量状态 `state` 与方向意图 `input` 校验（`match_state.rs`）、
//!   系列赛唯一有冠军资格玩家选择流程（`series_choice.rs`）、等待大厅倒计时冻结/恢复与
//!   `auto_start_*` 广播接线（`lobby_countdown.rs`）、等待大厅成员指令（`ready`/`ai_add`/
//!   `ai_remove`/`ai_change_difficulty`）与名册广播 `members_updated`/`member_switched`
//!   （`lobby_ops.rs`）、邀请请求/签发 `invite_request`→`invite_issued`/`error` 接线
//!   （`invite_flow.rs`）、掉线裁决 `decide` 上行接线与 `vote_*`/`paused`/`resumed` 消息映射
//!   （`decide_flow.rs`）、观众转玩家 `switch_role` 上行接线与 `switch_rejected`/`member_switched`/
//!   `welcome` 组装（`switch_flow.rs`）、局域网大厅发现 `lobby_query`/`lobby_announce` 与公开房间摘要
//!   签名/广播节拍/监听列表（`lobby_discover.rs`）、连接心跳 `ping`/`pong` 保活监视与 `bye` 语义分类
//!   （`heartbeat.rs`）。
//!
//! 尚未实现（后续 P2 迭代）：真实 UDP/QUIC 传输、各协调器与 `Lobby`/`RoomSession` 的会话层接线、
//! 录像上传等。

pub mod admission;
pub mod chat;
pub mod chat_log;
pub mod chat_room;
pub mod crypto;
pub mod decide_flow;
pub mod device;
pub mod forfeit;
pub mod guards;
pub mod handshake;
pub mod heartbeat;
pub mod identity;
pub mod invite;
pub mod invite_flow;
pub mod kick;
pub mod lobby;
pub mod lobby_countdown;
pub mod lobby_discover;
pub mod lobby_ops;
pub mod match_state;
pub mod messages;
pub mod pause;
pub mod rejoin;
pub mod relay_consent;
pub mod round_flow;
pub mod rules;
pub mod seat_release;
pub mod series;
pub mod series_choice;
pub mod session;
pub mod settle;
pub mod spectator_exit;
pub mod spectator_queue;
pub mod switch_flow;
pub mod vote;

pub use admission::{
    authorize_invite_request, AdmissionError, InviteRequester, JoinAdmission, RoomAdmission,
    RoomAdmissionConfig, Visibility, INVITE_RATE_WINDOW_MS,
};
pub use chat::{
    ChatAck, ChatChannel, ChatConfig, ChatDedupe, ChatError, ChatHub, ChatLimitState, ChatLimiter,
    ChatPermit, ChatSender, ChatSubmit, ChatThrottled, CHAT_BURST_MAX, CHAT_DEDUPE_RETENTION_MS,
    CHAT_IDLE_RESET_MS, CHAT_THROTTLE_INTERVAL_MS, CHAT_THROTTLE_LIFT_MS,
};
pub use chat_log::{ChatLogEntry, ChatLogFull, MatchChatLog};
pub use chat_room::{
    ChatDelivery, ChatDispatch, ChatFromRole, ChatMsg, ChatRoom, LobbyChatMsg, LobbyChatRecent,
    LOBBY_CHAT_HISTORY_MAX,
};
pub use crypto::{
    derive_psk_proof, psk_context, psk_proof_hex, verify_hello_psk_proof, verify_psk_proof_hex,
    verify_signature, CryptoError, DeviceIdentity, RawPublicKeys, RealCryptoVerifier,
    PSK_CONTEXT_DOMAIN, PSK_PROOF_LEN, PSK_SM3_INFO, SM2_DIST_ID,
};
pub use guards::{
    ConnectionFailureOutcome, ConnectionPskBlock, ConnectionPskGuard, DeviceFailureOutcome,
    DevicePskGuard, IpConnGuard, IpReject, PopInvalidOutcome, PSK_BACKOFF_MS, PSK_COOLDOWN_STEPS_MS,
    PSK_CYCLE_MS, PSK_MAX_FAILS_PER_CONN, IP_NEW_CONN_LIMIT, IP_NEW_CONN_WINDOW_MS,
    IP_POP_COOLDOWN_MS, IP_POP_INVALID_LIMIT, IP_UNAUTH_LIMIT,
};
pub use handshake::{
    client_version_supported, AuthChallenge, AuthenticatedIdentity, BindingProof, CryptoVerifier,
    DevicePubKeys, Handshake, HandshakeMessage, HandshakeOutcome, HandshakeRejection, Hello,
    JoinRejectReason, AUTH_CHALLENGE_TTL_MS,
};
pub use identity::{
    load_or_create_identity, DeviceIdentityRecord, IdentityStoreError, LoadedIdentity,
    DEVICE_IDENTITY_FILE, DEVICE_IDENTITY_SCHEMA, IDENTITY_ED25519_FILE, IDENTITY_SM2_FILE,
};
pub use invite::{
    build_invite_link, decode_signed_token, encode_signed_token, invite_signing_bytes,
    parse_invite_link, parse_role_short_code, role_short_code, sign_invite_ticket,
    valid_short_ticket_format, verify_signed_ticket, InviteBook, InviteClaim, InviteError,
    InvitePayload, IssuedInvite, ParsedInviteLink, ShortInvite, SignedInviteTicket,
    INVITE_LINK_PREFIX, INVITE_SCHEMA, INVITE_SIGN_DOMAIN, INVITE_TTL_DEFAULT_SEC,
    INVITE_TTL_MAX_SEC, INVITE_TTL_MIN_SEC, SHORT_STRING_PREFIX, SHORT_TICKET_LEN,
    SHORT_TICKET_MAX_LEN, SHORT_TICKET_MIN_LEN, TOKEN_PREFIX,
};

pub use lobby_discover::{
    answer_lobby_query, build_lobby_summary, lobby_summary_signing_bytes, sign_lobby_announce,
    verify_lobby_announce, DiscoverError, LobbyAnnounce, LobbyAnnouncer, LobbyDirectory, LobbyQuery,
    LobbySummary, LobbySummaryParams, NetworkMode, LOBBY_ANNOUNCE_INTERVAL_MS,
    LOBBY_ANNOUNCE_SIGN_DOMAIN, LOBBY_ANNOUNCE_TTL_MS, LOBBY_DISCOVERY_PORT, LOBBY_SUMMARY_SCHEMA,
};
pub use lobby::{
    AiDifficulty, AutoStartCancelReason, AutoStartPauseReason, ConfigError, Countdown,
    CountdownPause, Lobby, LobbyError, LobbyEvent,
    PlayerKind, PlayerSlot, RoomConfig, RoomKind, RoomPhase, SeatStatus, SpectatorSlot,
    StandingRecord, StartMatchInfo, StartPlayer, StartSource, WithdrawnAi,
};
pub use rules::{
    CODE_ALPHABET, CODE_LEN, generate_code_pair, normalize_chat_text, validate_code, validate_psk,
    validate_room_name, validate_nickname, ChatTextError, CodePair, NameError, PskError,
};
pub use spectator_queue::{
    QueueEntrySnapshot, QueueError, QueueEvent, RejoinDecision, SpectatorQueue,
};
pub use session::{JoinGrant, RoomSession, SwitchGrant, SwitchRejectReason};
pub use messages::{
    compute_config_digest, Board, CipherSuite, EndMessage, EndOutcome, EndReason, EvictTreatment,
    ForfeitReason, KickReason, KickRole, Kicked, MemberKicked, MemberUnbanned, NewSeriesMessage,
    PauseReason, Paused, PausedPending, PlayerForfeit, ProtocolMessage, ReturnLobbyMessage,
    InputMessage, RoomClosing, RoomClosingReason, SeatReleaseReason, SeatReleased, StartMessage,
    StateInput, StateMessage, StateSnake, StateStatus,
    RelayConsent, RelayConsentPause, RelayConsentReq, RelayConsentResult, RelayConsentResume,
    RelayElected, RelayPauseReason, Resumed, RoomConfigMessage, SameDeviceRole,
    SeriesFinished, SeriesLastChoiceMessage, SeriesLastChoiceReq, SeriesLastChoiceResult,
    AutoStartCancelled, AutoStartCountdown, AutoStartPaused, AutoStartResumed, AutoStartSkip,
    AutoStartSkipReason, AiAdd, AiChangeDifficulty, AiRemove, MemberSwitched, MembersUpdated,
    ReadyMessage, ErrorMessage, InviteCodeKind, InviteIssued, InviteRequest, InviteTicketUses,
    DecideMessage, SwitchRejected, SwitchRoleMessage, Ping, Pong, Bye, ByeReason,
    SameDeviceRoleState, SeriesMode, SessionEvictReason, SessionEvicted, SpectatorLeft,
    SpectatorLeftReason,
    SeriesSnapshot, SeriesStatus, SpectatorQueueReason, SpectatorQueued, SpectatorRestoreReason,
    SpectatorRestored, SpectatorWaitCancelReason, SpectatorWaitCancelled, UnbanBlockReason,
    WelcomeContext,
    WelcomeMessage, WelcomePlayer, WelcomeSpectator, DEFAULT_RECONNECT_WINDOW_SEC,
};
pub use rejoin::{
    rejoin_token_format_ok, RejoinBook, RejoinEntry, RejoinError, RejoinSeat, REJOIN_TOKEN_BYTES,
    REJOIN_TOKEN_PREFIX,
};

pub use heartbeat::{
    classify_bye, ByeAction, ByePolicyError, HeartbeatMonitor, HEARTBEAT_INTERVAL_MS,
    HEARTBEAT_TIMEOUT_MS,
};

pub use pause::{
    PauseCoordinator, PauseEvent, PauseTick, RELAY_CONSENT_PAUSE_MAX_MS,
};

pub use spectator_exit::{SpectatorExitCoordinator, SpectatorReleaseError};

pub use kick::{
    device_fingerprint, BanEntry, KickConfirmation, KickCoordinator, KickError, KickOutcome,
    KickTarget, LinkedEffect, PlayerEntry, PlayerPresence, SpectatorEntry, UnbanOutcome,
};

pub use forfeit::{ForfeitCoordinator, ForfeitError, ForfeitOutcome};

pub use settle::{
    closing_for_end, closing_for_end_end_reason, settle_match, PlayerResult, SettleError,
    SettleInput,
};

pub use round_flow::{
    build_new_series, build_return_lobby, build_start, default_board, is_series_locked,
    spawn_summary, RoundFlowError,
};

pub use lobby_countdown::{
    countdown_messages, handle_auto_start_skip, host_close_skip_dialog, host_open_skip_dialog,
    is_host_cancel_reason, is_host_disconnected_pause, lobby_event_to_message,
};

pub use lobby_ops::{
    handle_ai_add, handle_ai_change_difficulty, handle_ai_remove, handle_ready, is_roster_event,
    lobby_broadcasts, member_switched_message, members_updated_message, roster_broadcasts,
    AiAddOutcome,
};

pub use invite_flow::{
    check_invite_request, handle_invite_request, handle_invite_request_for, invite_issued_from,
    invite_issued_message, InviteRequestError,
};

pub use decide_flow::{
    handle_decide, pause_event_to_message, pause_events_to_messages, vote_error_message,
    vote_event_to_message, DECIDE_FORBIDDEN_CODE, DECIDE_FORBIDDEN_MSG,
};

pub use switch_flow::{
    handle_switch_role, precheck_switch_role, switch_rejected_message, SwitchOutcome,
    SwitchRoleError, SWITCH_UNSUPPORTED_CODE,
};

pub use match_state::{
    input_within_size_limit, state_for_game, state_from_snapshot, InputDisconnectReason,
    InputDropReason, InputGate, InputOutcome, INPUT_MAX_MESSAGE_BYTES, INPUT_SEQ_VIOLATION_LIMIT,
};

pub use series_choice::{
    request_event, series_finished_message, ChoiceResolution, LastChoiceAuto, PendingChoice,
    SeriesChoiceError, SeriesChoiceEvent, SeriesChoiceGate, LAST_CHOICE_OPTIONS,
    LAST_CHOICE_TIMEOUT_MS,
};

pub use seat_release::{
    release_reserved_seat, same_device_spectators, seat_release_confirmation,
    PreservedSeriesScore, SameDeviceSpectator, SeatReleaseAuditEvent, SeatReleaseBlock,
    SeatReleaseConfirmation, SeatReleaseError, SeatReleaseOutcome, StartGateStatus,
};

pub use relay_consent::{
    RelayCandidate, RelayConsentError, RelayConsentEvent, RelayConsentManager,
    RELAY_CONSENT_TIMEOUT_MS,
};

pub use series::{
    LastChoice, RoundAward, RoundInput, SeriesConfig, SeriesError, SeriesLedger,
    SeriesNoChampionReason, SeriesPlayer, SeriesRoundRecord, SeriesStanding, SeriesSummary,
    SeriesTerminationReason, DEFAULT_FIRST_TO_N, DEFAULT_FIXED_ROUNDS, FIRST_TO_N_MAX,
    FIRST_TO_N_MIN, FIXED_ROUNDS_MAX, FIXED_ROUNDS_MIN,
};

pub use vote::{
    VoteBallot, VoteBoard, VoteChoice, VoteEarlyCloseReason, VoteEligibleUpdate, VoteError,
    VoteEvent, VoteMatterView, VotePlayer, VoteRemovalReason, VoteResult, VoteStart,
    VOTE_COOLDOWN_MS, VOTE_WINDOW_MS,
};

use serde::{Deserialize, Serialize};

/// 房间协议版本，v6.4 固定为 3（`proto != 3` 返回 `version_mismatch`）。
pub const PROTOCOL_VERSION: u32 = 3;
/// 允许加入的最低客户端版本。
pub const MIN_CLIENT_VERSION: &str = "6.4.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Player,
    Spectator,
}

impl Role {
    pub const fn as_str(self) -> &'static str {
        match self {
            Role::Player => "player",
            Role::Spectator => "spectator",
        }
    }
}

/// 设备签名算法：标准套件使用 Ed25519，国密套件使用 SM2。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SigAlgo {
    Ed25519,
    Sm2,
}

impl SigAlgo {
    pub const fn as_str(self) -> &'static str {
        match self {
            SigAlgo::Ed25519 => "ed25519",
            SigAlgo::Sm2 => "sm2",
        }
    }
}

/// 校验角色字符串（hello 消息中的 role 字段）。
pub fn parse_role(raw: &str) -> Option<Role> {
    match raw {
        "player" => Some(Role::Player),
        "spectator" => Some(Role::Spectator),
        _ => None,
    }
}
