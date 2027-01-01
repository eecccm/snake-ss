//! 观众转玩家 `switch_role` 上行接线（`switch_role` → `member_switched` + `members_updated` + 本人
//! `welcome`，失败回 `switch_rejected`；纯离线，无网络 IO、无时钟）。
//!
//! 对应方案 §10.1 `switch_role` 行、R116、R181、R201（v5.5 Q7 B、v6.0 Q4 A、v6.2 Q6 A）：
//! - `switch_role { proto, role:"player", psk_proof, invite_ticket?, client_ver }`（C→H，仅观众本人已认证
//!   连接发送）：沿用当前连接已通过的 PoP 与 PSK 认证，不重新下发 `auth_challenge`、不重新提交 `pop_sig`；
//!   口令由连接层按 `psk_proof` 复核，本层只接收复核结果 `psk_ok`（不自行计算口令确认值）；
//! - 校验顺序：`role` 字段必须为 `player`（否则 `error{code:"not_supported"}`）→ 连接为观众且本房存在该
//!   设备的观战席（否则 `role_not_spectator`）→ 同设备在本房已持任一玩家席位/身份（含掉线等待、保留席位、
//!   `withdrawn`、被踢保留席位）一律 `role_already_active`，不退出观战席、不消耗票据 → 口令复核失败
//!   `bad_psk`（同样不退出观战席、不消耗票据）→ 等待大厅阶段（`not_in_lobby`）→ 倒计时期间房主掉线冻结
//!   （`host_unavailable`，R201）→ 系列赛锁定（`series_locked`）→ 玩家席位已满（`room_full`）→
//!   隐藏房一次性玩家票据（缺票 `invite_required`、已用 `invite_used`，成功后消耗）；
//! - 成功：委托 `RoomSession::switch_spectator_to_player` 完成转职（原观战令牌作废、签发新玩家
//!   `rejoin_token`），按大厅事件组装广播 `member_switched` → 一条 `members_updated` 最终名册快照，若处于
//!   3 秒自动开始倒计时则还带上 `auto_start_cancelled(reason="member_switched")` 及按新名单重排的
//!   `auto_start_countdown`；同时为本人生成新 `welcome`（新 `pid`、玩家身份、新 `rejoin_token`）；
//! - 失败：除 `role` 字段非法回 `error{code:"not_supported"}` 外，均回 `switch_rejected{reason}`（见
//!   [`SwitchRejectReason`]，含 `bad_psk`）；
//! - 边界：不发送/加密消息、不计算/校验 `psk_proof`（由连接层复核后传入 `psk_ok`）、不重新认证连接、
//!   不做 `unban`/`kick`/`bye`/`ping`/`pong`/`lobby_query`/`lobby_announce` 等其他消息。

use crate::Role;
use crate::handshake::AuthenticatedIdentity;
use crate::lobby::{Lobby, PlayerKind};
use crate::lobby_ops::lobby_broadcasts;
use crate::messages::{
    ErrorMessage, ProtocolMessage, SwitchRejected, SwitchRoleMessage, WelcomeContext,
    WelcomeMessage,
};
use crate::session::{RoomSession, SwitchRejectReason};

/// `switch_role` 的 `role` 字段不是 `"player"` 时返回的 `error.code`。
pub const SWITCH_UNSUPPORTED_CODE: &str = "not_supported";

/// 处理 `switch_role` 的失败原因：要么回 `error`（仅字段非法），要么回 `switch_rejected{reason}`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchRoleError {
    /// `msg.role` 不是 `"player"`：回 `error{code:"not_supported"}`，不改任何状态。
    UnsupportedRole,
    /// 被拒（口令复核失败 `bad_psk` 或会话层拒绝）：回 `switch_rejected{reason}`。
    Rejected(SwitchRejectReason),
}

impl SwitchRoleError {
    /// 线协议错误码（`error.code` 或 `switch_rejected.reason`）。
    pub const fn code(&self) -> &'static str {
        match self {
            SwitchRoleError::UnsupportedRole => SWITCH_UNSUPPORTED_CODE,
            SwitchRoleError::Rejected(reason) => reason.code(),
        }
    }

    /// 面向用户的中文说明。
    pub const fn message_text(&self) -> &'static str {
        match self {
            SwitchRoleError::UnsupportedRole => "switch_role 仅支持 role=player",
            SwitchRoleError::Rejected(reason) => reason.message_text(),
        }
    }

    /// 生成可直接回给发送方的线协议消息：字段非法回 `error`，其余回 `switch_rejected`。
    pub fn to_protocol_message(&self) -> ProtocolMessage {
        match self {
            SwitchRoleError::UnsupportedRole => ProtocolMessage::Error(ErrorMessage {
                code: SWITCH_UNSUPPORTED_CODE.to_owned(),
                msg: self.message_text().to_owned(),
                retry_after_ms: None,
            }),
            SwitchRoleError::Rejected(reason) => switch_rejected_message(*reason),
        }
    }
}

/// 生成 `switch_rejected { reason }` 消息。
pub const fn switch_rejected_message(reason: SwitchRejectReason) -> ProtocolMessage {
    ProtocolMessage::SwitchRejected(SwitchRejected { reason })
}

/// 只读预检（不含口令复核与票据校验，不改任何状态）：`role` 字段 → 观众身份与本房观战席 →
/// 同设备在本房的任一玩家席位/身份（`role_already_active`）。
pub fn precheck_switch_role(
    lobby: &Lobby,
    identity: &AuthenticatedIdentity,
    msg: &SwitchRoleMessage,
) -> Result<(), SwitchRoleError> {
    if msg.role != Role::Player {
        return Err(SwitchRoleError::UnsupportedRole);
    }
    if identity.role != Role::Spectator {
        return Err(SwitchRoleError::Rejected(
            SwitchRejectReason::RoleNotSpectator,
        ));
    }
    let device_id = identity.device_id.as_str();
    if !lobby
        .spectators
        .iter()
        .any(|s| s.device_id.as_deref() == Some(device_id))
    {
        return Err(SwitchRoleError::Rejected(
            SwitchRejectReason::RoleNotSpectator,
        ));
    }
    if lobby
        .players
        .iter()
        .any(|p| p.kind == PlayerKind::Human && p.device_id.as_deref() == Some(device_id))
    {
        return Err(SwitchRoleError::Rejected(
            SwitchRejectReason::RoleAlreadyActive,
        ));
    }
    Ok(())
}

/// 一次成功转职的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchOutcome {
    /// 广播给全房（含转职者本人连接）：`member_switched` → 一条 `members_updated` 最终名册快照，
    /// 若转职发生在 3 秒倒计时期间还包含 `auto_start_cancelled(reason="member_switched")` 与按新名单
    /// 重排的 `auto_start_countdown`（见 [`crate::lobby_ops::lobby_broadcasts`]）。
    pub broadcasts: Vec<ProtocolMessage>,
    /// 仅发给转职成功者本人的新 `welcome`（新玩家 `pid`、玩家身份、新 `rejoin_token`）。
    pub welcome: WelcomeMessage,
}

/// 处理 `switch_role`：`identity` 为发送方已认证连接身份，`psk_ok` 为连接层按 `msg.psk_proof`
/// 复核口令的结果（`false` 回 `bad_psk`，不退出观战席、不消耗票据），`now_ms` 注入当前时间。
///
/// 成功返回应广播的消息与新 `welcome`；失败返回可直接回给发送方的 [`SwitchRoleError`]。
pub fn handle_switch_role(
    session: &mut RoomSession,
    identity: &AuthenticatedIdentity,
    msg: &SwitchRoleMessage,
    psk_ok: bool,
    now_ms: u64,
    ctx: &WelcomeContext,
) -> Result<SwitchOutcome, SwitchRoleError> {
    precheck_switch_role(session.lobby(), identity, msg)?;
    if !psk_ok {
        return Err(SwitchRoleError::Rejected(SwitchRejectReason::BadPsk));
    }
    let grant = session
        .switch_spectator_to_player(identity, msg.invite_ticket.as_deref(), now_ms)
        .map_err(SwitchRoleError::Rejected)?;
    let lobby = session.lobby();
    let broadcasts = lobby_broadcasts(lobby, &grant.events);
    let welcome = WelcomeMessage::for_switch_grant(lobby, &grant, ctx);
    Ok(SwitchOutcome {
        broadcasts,
        welcome,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SigAlgo;
    use crate::admission::{InviteRequester, RoomAdmission, RoomAdmissionConfig, Visibility};
    use crate::crypto::DeviceIdentity;
    use crate::lobby::{HOST_PID, Lobby, RoomConfig, RoomPhase};
    use crate::messages::MemberSwitched;
    use crate::{MIN_CLIENT_VERSION, PROTOCOL_VERSION};
    use serde_json::json;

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

    fn session_from_lobby(lobby: Lobby) -> RoomSession {
        let host = DeviceIdentity::generate().unwrap();
        let pk = host_pubkey_hex(&host);
        let admission =
            RoomAdmission::new(RoomAdmissionConfig::new(Visibility::Private, ROOM, SPEC)).unwrap();
        RoomSession::new(lobby, admission, SigAlgo::Ed25519, pk)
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

    fn switch_msg(ticket: Option<&str>) -> SwitchRoleMessage {
        SwitchRoleMessage {
            proto: PROTOCOL_VERSION,
            role: Role::Player,
            psk_proof: "5a".repeat(32),
            invite_ticket: ticket.map(str::to_owned),
            client_ver: MIN_CLIENT_VERSION.to_owned(),
        }
    }

    #[test]
    fn private_spectator_switches_without_ticket_and_emits_member_switched_then_welcome() {
        let (_host, mut room) = session(Visibility::Private, RoomConfig::default());
        let guest = DeviceIdentity::generate().unwrap();
        let watcher = DeviceIdentity::generate().unwrap();
        room.admit_hello(
            &identity(&guest, Role::Player, "玩家二", Some(ROOM), None),
            false,
            NOW,
        )
        .unwrap();
        let joined = room
            .admit_hello(
                &identity(&watcher, Role::Spectator, "观众甲", Some(SPEC), None),
                false,
                NOW + 1,
            )
            .unwrap();
        assert_eq!(joined.sid, Some(1));

        let spec_identity = identity(&watcher, Role::Spectator, "观众甲", Some(SPEC), None);
        let outcome = handle_switch_role(
            &mut room,
            &spec_identity,
            &switch_msg(None),
            true,
            NOW + 30,
            &WelcomeContext::default(),
        )
        .unwrap();

        // 广播：先 member_switched，再一条 members_updated 最终名册快照。
        assert_eq!(outcome.broadcasts.len(), 2);
        assert_eq!(
            outcome.broadcasts[0],
            ProtocolMessage::MemberSwitched(MemberSwitched {
                sid: 1,
                new_pid: 3,
                name: "观众甲".into(),
                at_round_no: 1,
            })
        );
        let ProtocolMessage::MembersUpdated(roster) = &outcome.broadcasts[1] else {
            panic!("期望 members_updated，得到 {:?}", outcome.broadcasts[1]);
        };
        assert!(roster.spectators.is_empty());
        assert_eq!(
            roster.players.iter().map(|p| p.pid).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert!(
            roster
                .players
                .iter()
                .any(|p| p.pid == 3 && !p.is_ai && p.name == "观众甲" && !p.ready)
        );
        assert_eq!(roster.round_no, 0);
        assert!(!roster.series_locked);

        // 本人 welcome：新玩家身份、新 pid、新 rejoin_token。
        assert_eq!(outcome.welcome.role, Role::Player);
        assert_eq!(outcome.welcome.pid, Some(3));
        assert_eq!(outcome.welcome.sid, None);
        assert_eq!(outcome.welcome.name, "观众甲");
        assert!(outcome.welcome.rejoin_token.is_some());

        assert!(room.lobby().spectators.is_empty());
        assert_eq!(room.lobby().players.len(), 3);
    }

    #[test]
    fn hidden_room_requires_unused_player_ticket_and_consumes_it_once() {
        let (host, mut room) = session(Visibility::Hidden, RoomConfig::default());
        let spec_issued = room
            .issue_invite(&host, &host_requester(), Role::Spectator, PSK, NOW)
            .unwrap();
        let spec_token = spec_issued.token();
        let watcher_a = DeviceIdentity::generate().unwrap();
        let watcher_b = DeviceIdentity::generate().unwrap();
        room.admit_hello(
            &identity(&watcher_a, Role::Spectator, "观1", None, Some(&spec_token)),
            false,
            NOW + 10,
        )
        .unwrap();
        room.admit_hello(
            &identity(&watcher_b, Role::Spectator, "观2", None, Some(&spec_token)),
            false,
            NOW + 11,
        )
        .unwrap();

        let a_identity = identity(&watcher_a, Role::Spectator, "观1", None, None);
        // 隐藏房无玩家票据 → invite_required，观战席不动。
        assert_eq!(
            handle_switch_role(
                &mut room,
                &a_identity,
                &switch_msg(None),
                true,
                NOW + 20,
                &WelcomeContext::default(),
            ),
            Err(SwitchRoleError::Rejected(
                SwitchRejectReason::InviteRequired
            ))
        );
        assert_eq!(room.lobby().spectators.len(), 2);

        // 房主为该观众签发一次性玩家票据后转职成功并消耗票据。
        let player_issued = room
            .issue_invite(&host, &host_requester(), Role::Player, PSK, NOW + 5_000)
            .unwrap();
        let player_token = player_issued.token();
        let outcome = handle_switch_role(
            &mut room,
            &a_identity,
            &switch_msg(Some(&player_token)),
            true,
            NOW + 5_010,
            &WelcomeContext::default(),
        )
        .unwrap();
        assert_eq!(outcome.welcome.pid, Some(2));
        assert!(matches!(
            outcome.broadcasts.first(),
            Some(ProtocolMessage::MemberSwitched(m))
                if m.sid == 1 && m.new_pid == 2 && m.at_round_no == 1
        ));
        assert_eq!(room.lobby().spectators.len(), 1);
        assert_eq!(room.lobby().spectators[0].sid, 2);

        // 已消耗的玩家票据不能给另一名观众转职 → invite_used。
        let b_identity = identity(&watcher_b, Role::Spectator, "观2", None, None);
        let err = handle_switch_role(
            &mut room,
            &b_identity,
            &switch_msg(Some(&player_token)),
            true,
            NOW + 5_020,
            &WelcomeContext::default(),
        )
        .unwrap_err();
        assert_eq!(
            err,
            SwitchRoleError::Rejected(SwitchRejectReason::InviteUsed)
        );
        assert_eq!(err.code(), "invite_used");
        assert_eq!(
            serde_json::to_value(err.to_protocol_message()).unwrap(),
            json!({"type": "switch_rejected", "reason": "invite_used"})
        );
        assert_eq!(room.lobby().spectators.len(), 1);
    }

    #[test]
    fn bad_psk_keeps_spectator_seat_and_ticket_for_retry() {
        let (host, mut room) = session(Visibility::Hidden, RoomConfig::default());
        let spec_issued = room
            .issue_invite(&host, &host_requester(), Role::Spectator, PSK, NOW)
            .unwrap();
        let watcher = DeviceIdentity::generate().unwrap();
        room.admit_hello(
            &identity(
                &watcher,
                Role::Spectator,
                "观众甲",
                None,
                Some(&spec_issued.token()),
            ),
            false,
            NOW + 10,
        )
        .unwrap();
        let player_issued = room
            .issue_invite(&host, &host_requester(), Role::Player, PSK, NOW + 5_000)
            .unwrap();
        let ticket = player_issued.token();
        let spec_identity = identity(&watcher, Role::Spectator, "观众甲", None, None);

        let err = handle_switch_role(
            &mut room,
            &spec_identity,
            &switch_msg(Some(&ticket)),
            false,
            NOW + 5_010,
            &WelcomeContext::default(),
        )
        .unwrap_err();
        assert_eq!(err, SwitchRoleError::Rejected(SwitchRejectReason::BadPsk));
        assert_eq!(err.code(), "bad_psk");
        assert_eq!(
            serde_json::to_value(err.to_protocol_message()).unwrap(),
            json!({"type": "switch_rejected", "reason": "bad_psk"})
        );
        // 口令复核失败：仍留在观战席、玩家名单不变、票据未消耗。
        assert_eq!(room.lobby().spectators.len(), 1);
        assert_eq!(room.lobby().players.len(), 1);

        // 口令复核通过后同一票据仍可转职成功。
        let ok = handle_switch_role(
            &mut room,
            &spec_identity,
            &switch_msg(Some(&ticket)),
            true,
            NOW + 5_020,
            &WelcomeContext::default(),
        )
        .unwrap();
        assert_eq!(ok.welcome.pid, Some(2));
        assert!(room.lobby().spectators.is_empty());
    }

    #[test]
    fn same_device_player_identity_precedes_bad_psk_and_ticket() {
        let (_host, mut room) = session(Visibility::Private, RoomConfig::default());
        let dual = DeviceIdentity::generate().unwrap();
        room.admit_hello(
            &identity(&dual, Role::Player, "玩家二", Some(ROOM), None),
            false,
            NOW,
        )
        .unwrap();
        let as_spectator = identity(&dual, Role::Spectator, "观众甲", Some(SPEC), None);
        let joined = room.admit_hello(&as_spectator, false, NOW + 1).unwrap();
        assert_eq!(joined.sid, Some(1));

        // 口令复核失败 + 无票据，但同设备已持玩家席位优先返回 role_already_active。
        let err = handle_switch_role(
            &mut room,
            &as_spectator,
            &switch_msg(None),
            false,
            NOW + 30,
            &WelcomeContext::default(),
        )
        .unwrap_err();
        assert_eq!(
            err,
            SwitchRoleError::Rejected(SwitchRejectReason::RoleAlreadyActive)
        );
        assert_eq!(err.code(), "role_already_active");
        assert_eq!(
            err.message_text(),
            SwitchRejectReason::RoleAlreadyActive.message_text()
        );
        // 不退出观战席、玩家席不变。
        assert_eq!(room.lobby().spectators.len(), 1);
        assert_eq!(room.lobby().players.len(), 2);
    }

    #[test]
    fn phase_series_lock_capacity_and_host_freeze_rejections() {
        let spec = DeviceIdentity::generate().unwrap();
        let spec_identity = identity(&spec, Role::Spectator, "观众甲", None, None);
        let msg = switch_msg(None);
        let ctx = WelcomeContext::default();

        let room_cfg = RoomConfig {
            max_players: 2,
            ..Default::default()
        };
        let mut lobby = Lobby::new(room_cfg, "room-1", "房主", Some("dev-host".into())).unwrap();
        lobby.join_human("玩家二", Some("dev-2".into()), 0).unwrap();
        lobby
            .join_spectator("观众甲", Some(spec.device_id()), 0)
            .unwrap();
        let mut room = session_from_lobby(lobby);

        // 对局中 → not_in_lobby。
        room.lobby_mut().phase = RoomPhase::Playing;
        let err = handle_switch_role(&mut room, &spec_identity, &msg, true, NOW, &ctx).unwrap_err();
        assert_eq!(
            err,
            SwitchRoleError::Rejected(SwitchRejectReason::NotInLobby)
        );
        room.lobby_mut().phase = RoomPhase::Lobby;

        // 系列赛锁定 → series_locked。
        room.lobby_mut().series_locked = true;
        let err = handle_switch_role(&mut room, &spec_identity, &msg, true, NOW, &ctx).unwrap_err();
        assert_eq!(
            err,
            SwitchRoleError::Rejected(SwitchRejectReason::SeriesLocked)
        );
        room.lobby_mut().series_locked = false;

        // 玩家席位已满（房主 + 玩家二 = max_players=2）→ room_full。
        let err = handle_switch_role(&mut room, &spec_identity, &msg, true, NOW, &ctx).unwrap_err();
        assert_eq!(err, SwitchRoleError::Rejected(SwitchRejectReason::RoomFull));
        assert_eq!(err.code(), "room_full");
        assert_eq!(
            serde_json::to_value(err.to_protocol_message()).unwrap(),
            json!({"type": "switch_rejected", "reason": "room_full"})
        );
        assert_eq!(room.lobby().spectators.len(), 1);

        // 3 秒倒计时期间房主掉线冻结（R201）→ host_unavailable。
        let room_cfg = RoomConfig {
            auto_start_on_ready: true,
            ..Default::default()
        };
        let mut lobby = Lobby::new(room_cfg, "room-1", "房主", Some("dev-host".into())).unwrap();
        lobby.join_human("玩家二", Some("dev-2".into()), 0).unwrap();
        lobby
            .join_spectator("观众甲", Some(spec.device_id()), 0)
            .unwrap();
        lobby.set_ready(2, true, 1_000).unwrap();
        lobby.player_disconnected(HOST_PID, 1_500).unwrap();
        assert!(lobby.host_frozen());
        let mut room = session_from_lobby(lobby);
        assert_eq!(
            room.switch_spectator_to_player(&spec_identity, None, NOW)
                .unwrap_err(),
            SwitchRejectReason::HostUnavailable
        );
        let err = handle_switch_role(&mut room, &spec_identity, &msg, true, NOW, &ctx).unwrap_err();
        assert_eq!(
            err,
            SwitchRoleError::Rejected(SwitchRejectReason::HostUnavailable)
        );
        assert_eq!(err.code(), "host_unavailable");
        assert_eq!(
            serde_json::to_value(err.to_protocol_message()).unwrap(),
            json!({"type": "switch_rejected", "reason": "host_unavailable"})
        );
        assert_eq!(room.lobby().spectators.len(), 1);
        assert_eq!(room.lobby().players.len(), 2);
    }

    #[test]
    fn role_field_identity_errors_and_wire_shapes() {
        let (_host, mut room) = session(Visibility::Private, RoomConfig::default());
        let watcher = DeviceIdentity::generate().unwrap();
        let msg = switch_msg(None);
        let ctx = WelcomeContext::default();

        // 未入房设备 → role_not_spectator。
        let stranger = identity(&watcher, Role::Spectator, "路人", None, None);
        let err = handle_switch_role(&mut room, &stranger, &msg, true, NOW, &ctx).unwrap_err();
        assert_eq!(
            err,
            SwitchRoleError::Rejected(SwitchRejectReason::RoleNotSpectator)
        );
        assert_eq!(err.code(), "role_not_spectator");

        // 玩家连接发送 switch_role → role_not_spectator。
        let guest = DeviceIdentity::generate().unwrap();
        room.admit_hello(
            &identity(&guest, Role::Player, "玩家二", Some(ROOM), None),
            false,
            NOW,
        )
        .unwrap();
        let player_identity = identity(&guest, Role::Player, "玩家二", Some(ROOM), None);
        let err = handle_switch_role(&mut room, &player_identity, &msg, true, NOW + 10, &ctx)
            .unwrap_err();
        assert_eq!(
            err,
            SwitchRoleError::Rejected(SwitchRejectReason::RoleNotSpectator)
        );

        // role 字段不是 "player" → error{code:"not_supported"}（先于口令与票据校验）。
        let mut bad_role = switch_msg(None);
        bad_role.role = Role::Spectator;
        let err =
            handle_switch_role(&mut room, &stranger, &bad_role, false, NOW + 20, &ctx).unwrap_err();
        assert_eq!(err, SwitchRoleError::UnsupportedRole);
        assert_eq!(err.code(), "not_supported");
        let wire = err.to_protocol_message();
        let v = serde_json::to_value(&wire).unwrap();
        assert_eq!(v["type"], "error");
        assert_eq!(v["code"], "not_supported");
        assert_eq!(v["msg"], err.message_text());
        assert!(v.get("retry_after_ms").is_none());
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), wire);

        // switch_role 线消息：无票据省略 invite_ticket，有票据保留；往返一致。
        let plain = ProtocolMessage::SwitchRole(switch_msg(None));
        let v = serde_json::to_value(&plain).unwrap();
        assert_eq!(v["type"], "switch_role");
        assert_eq!(v["proto"], PROTOCOL_VERSION);
        assert_eq!(v["role"], "player");
        assert_eq!(v["psk_proof"], "5a".repeat(32));
        assert_eq!(v["client_ver"], MIN_CLIENT_VERSION);
        assert!(v.get("invite_ticket").is_none());
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), plain);

        let with_ticket = ProtocolMessage::SwitchRole(switch_msg(Some("SNK-P-demo")));
        let v = serde_json::to_value(&with_ticket).unwrap();
        assert_eq!(v["invite_ticket"], "SNK-P-demo");
        assert_eq!(
            serde_json::from_value::<ProtocolMessage>(v).unwrap(),
            with_ticket
        );

        // 全部拒绝原因：code() / message_text() 与 switch_rejected JSON 序列化一致。
        let all = [
            SwitchRejectReason::BadPsk,
            SwitchRejectReason::RoomFull,
            SwitchRejectReason::InviteRequired,
            SwitchRejectReason::InviteUsed,
            SwitchRejectReason::NotInLobby,
            SwitchRejectReason::SeriesLocked,
            SwitchRejectReason::RoleNotSpectator,
            SwitchRejectReason::RoleAlreadyActive,
            SwitchRejectReason::HostUnavailable,
        ];
        for reason in all {
            let msg = switch_rejected_message(reason);
            let v = serde_json::to_value(&msg).unwrap();
            assert_eq!(v["type"], "switch_rejected");
            assert_eq!(v["reason"], reason.code());
            assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), msg);
            assert!(!reason.message_text().is_empty());
            let err = SwitchRoleError::Rejected(reason);
            assert_eq!(err.code(), reason.code());
            assert_eq!(err.to_protocol_message(), msg);
        }
        assert_eq!(
            serde_json::to_value(switch_rejected_message(
                SwitchRejectReason::RoleAlreadyActive
            ))
            .unwrap(),
            json!({"type": "switch_rejected", "reason": "role_already_active"})
        );
    }
}
