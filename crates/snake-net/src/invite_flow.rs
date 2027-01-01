//! 邀请请求/签发流程（`invite_request` → `invite_issued` / `error`）的离线接线层；纯离线，无网络 IO、无时钟。
//!
//! 对应方案 §6.2、§10.1 消息表与 R/v5.5 Q5 A、Q6 C、Q14 A、v5.1 Q10 C：
//! - `invite_request { kind: "player"|"spectator" }`（C→H，房间内任一已认证成员）：
//!   权限与阶段判定顺序为 ① 必须是本房成员（否则 `not_permitted`）→ ② 隐藏房始终仅房主
//!   （`hidden_root_only`）→ ③ 私人/公开房 `allow_member_invite=false` 时非房主
//!   （`invite_disabled_by_host`）→ ④ 对局中：`kind=player` 一律 `game_in_progress`；`kind=spectator`
//!   非房主 `host_only_in_game`、房主但 `allow_midgame_spectate=false` `spectate_disabled` →
//!   ⑤ 席位上限：玩家满 `room_full`、观战满 `spectator_full` → ⑥ 频控（`RoomAdmission` 内部按
//!   `member_key` 每名非房主成员每 5 秒 1 次、玩家/观战合并计数；房主 `is_host=true` 豁免频控，
//!   不检查也不写入窗口；超限 `invite_rate_limited { retry_after_ms }`；权限/阶段/席位失败不占用频控名额）。
//! - `invite_issued`（H→请求者）：`code_kind`（玩家 `room_code` / 观战 `spectator_code`）、`code6`、
//!   `psk`、`role`、`visibility`、`short_ticket`、`ticket_uses`（玩家 `1` / 观战 `"reusable"`）、
//!   `oneclick_url`、`pw_enc?`（本层不生成）、`expires_at`（毫秒时间戳，取创建房间时锁定的票据有效期）。
//! - `error`（H→C）：`code` + `msg`（+ 限流时 `retry_after_ms`），由 [`InviteRequestError::to_error_message`] 生成。
//!
//! 边界：不发送/加密消息、不做口令密文（`pw_enc` 恒为 `None`）与二维码渲染；实际签名签发与频控记录
//! 委托 `RoomSession::issue_invite`（`RoomAdmission` + `InviteBook`）；`switch_role` 消耗隐藏房玩家票据
//! 由 `RoomSession::switch_spectator_to_player` 负责。

use crate::Role;
use crate::admission::{AdmissionError, InviteRequester, RoomAdmissionConfig, Visibility};
use crate::crypto::DeviceIdentity;
use crate::handshake::AuthenticatedIdentity;
use crate::invite::IssuedInvite;
use crate::lobby::{Lobby, RoomPhase};
use crate::messages::{
    ErrorMessage, InviteCodeKind, InviteIssued, InviteRequest, InviteTicketUses, ProtocolMessage,
};
use crate::session::RoomSession;

/// 邀请请求被拒的原因（`InviteRequestError::code()` 即线协议错误码）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InviteRequestError {
    /// 请求连接不是本房成员（防御性：正常连接层只允许已认证在房成员发送）。
    NotPermitted,
    /// 隐藏房始终仅房主可邀请（`hidden_root_only`）。
    HiddenRootOnly,
    /// 私人/公开房 `allow_member_invite=false` 时非房主不可邀请（`invite_disabled_by_host`）。
    InviteDisabledByHost,
    /// 对局中一律不可邀请新玩家（`game_in_progress`）。
    GameInProgress,
    /// 对局中仅房主可请求观战邀请（`host_only_in_game`）。
    HostOnlyInGame,
    /// 对局中房主请求观战邀请，但本房关闭了中途观战（`spectate_disabled`）。
    SpectateDisabled,
    /// 观战席已满（`spectator_full`）。
    SpectatorFull,
    /// 玩家席位已满（`room_full`）。
    RoomFull,
    /// 非房主邀请请求过于频繁（每 5 秒 1 次，玩家/观战合并计数）：`invite_rate_limited { retry_after_ms }`。
    InviteRateLimited { retry_after_ms: u64 },
    /// 签发阶段的其他准入错误（异常路径回退，`invite_rejected`）。
    Admission(AdmissionError),
}

impl InviteRequestError {
    /// 线协议错误码（`error.code` 与 `error` 结构中的 `code` 字段）。
    pub const fn code(&self) -> &'static str {
        match self {
            InviteRequestError::NotPermitted => "not_permitted",
            InviteRequestError::HiddenRootOnly => "hidden_root_only",
            InviteRequestError::InviteDisabledByHost => "invite_disabled_by_host",
            InviteRequestError::GameInProgress => "game_in_progress",
            InviteRequestError::HostOnlyInGame => "host_only_in_game",
            InviteRequestError::SpectateDisabled => "spectate_disabled",
            InviteRequestError::SpectatorFull => "spectator_full",
            InviteRequestError::RoomFull => "room_full",
            InviteRequestError::InviteRateLimited { .. } => "invite_rate_limited",
            InviteRequestError::Admission(_) => "invite_rejected",
        }
    }

    /// 限流时的重试等待毫秒数（仅 `invite_rate_limited` 有值）。
    pub const fn retry_after_ms(&self) -> Option<u64> {
        match self {
            InviteRequestError::InviteRateLimited { retry_after_ms } => Some(*retry_after_ms),
            _ => None,
        }
    }

    /// 面向用户的中文可读说明（`error.msg`）。
    pub const fn message_text(&self) -> &'static str {
        match self {
            InviteRequestError::NotPermitted => "当前连接不是本房间成员，无法请求邀请",
            InviteRequestError::HiddenRootOnly => "隐藏房间仅房主可以邀请",
            InviteRequestError::InviteDisabledByHost => "本房间仅房主可以邀请",
            InviteRequestError::GameInProgress => "对局进行中不可邀请新玩家",
            InviteRequestError::HostOnlyInGame => "对局进行中仅房主可以邀请观战",
            InviteRequestError::SpectateDisabled => "本房间已关闭中途观战，对局中不可邀请观战",
            InviteRequestError::SpectatorFull => "观战席已满",
            InviteRequestError::RoomFull => "房间已满",
            InviteRequestError::InviteRateLimited { .. } => "邀请过于频繁，请稍后重试",
            InviteRequestError::Admission(_) => "邀请签发失败",
        }
    }

    /// 生成线协议 `error { code, msg, retry_after_ms? }` 消息。
    pub fn to_error_message(&self) -> ErrorMessage {
        ErrorMessage {
            code: self.code().to_owned(),
            msg: self.message_text().to_owned(),
            retry_after_ms: self.retry_after_ms(),
        }
    }

    /// 生成包装好的 `ProtocolMessage::Error`。
    pub fn to_protocol_message(&self) -> ProtocolMessage {
        ProtocolMessage::Error(self.to_error_message())
    }
}

/// 只读权限/阶段/席位校验（不含频控，不改任何状态）。返回 `Ok(())` 表示可进入频控与签发。
///
/// 判定顺序见模块文档：成员身份 → 可见性与成员邀请开关 → 对局中规则 → 席位上限。
pub fn check_invite_request(
    config: &RoomAdmissionConfig,
    lobby: &Lobby,
    requester: &InviteRequester,
    kind: Role,
) -> Result<(), InviteRequestError> {
    if !requester.is_member {
        return Err(InviteRequestError::NotPermitted);
    }
    if config.visibility == Visibility::Hidden && !requester.is_host {
        return Err(InviteRequestError::HiddenRootOnly);
    }
    if !requester.is_host && !config.allow_member_invite {
        return Err(InviteRequestError::InviteDisabledByHost);
    }
    if lobby.phase == RoomPhase::Playing {
        match kind {
            Role::Player => return Err(InviteRequestError::GameInProgress),
            Role::Spectator => {
                if !requester.is_host {
                    return Err(InviteRequestError::HostOnlyInGame);
                }
                if !lobby.config.allow_midgame_spectate {
                    return Err(InviteRequestError::SpectateDisabled);
                }
            }
        }
    }
    match kind {
        Role::Player => {
            if lobby.players.len() >= lobby.config.max_players as usize {
                return Err(InviteRequestError::RoomFull);
            }
        }
        Role::Spectator => {
            if lobby.spectators.len() >= lobby.config.max_spectators as usize {
                return Err(InviteRequestError::SpectatorFull);
            }
        }
    }
    Ok(())
}

fn map_admission_error(err: AdmissionError) -> InviteRequestError {
    match err {
        AdmissionError::InviteRateLimited { retry_after_ms } => {
            InviteRequestError::InviteRateLimited { retry_after_ms }
        }
        other => InviteRequestError::Admission(other),
    }
}

/// 把 `RoomAdmission` 签发成功的 `IssuedInvite` 组装为 `invite_issued` 消息体。
///
/// `psk` 由调用方传入（`IssuedInvite` 不保存口令）；本层不生成 `pw_enc`。
pub fn invite_issued_from(
    issued: &IssuedInvite,
    psk: &str,
    visibility: Visibility,
) -> InviteIssued {
    let role = issued.role();
    InviteIssued {
        code_kind: match role {
            Role::Player => InviteCodeKind::RoomCode,
            Role::Spectator => InviteCodeKind::SpectatorCode,
        },
        code6: issued.code6().to_owned(),
        psk: psk.to_owned(),
        role,
        visibility,
        short_ticket: issued.short_ticket.clone(),
        ticket_uses: if issued.reusable() {
            InviteTicketUses::Reusable
        } else {
            InviteTicketUses::One
        },
        oneclick_url: issued.link.clone(),
        pw_enc: None,
        expires_at: issued.expires_at_ms(),
    }
}

/// 生成 `ProtocolMessage::InviteIssued`。
pub fn invite_issued_message(
    issued: &IssuedInvite,
    psk: &str,
    visibility: Visibility,
) -> ProtocolMessage {
    ProtocolMessage::InviteIssued(invite_issued_from(issued, psk, visibility))
}

/// 处理 `invite_request`：先做只读权限/阶段/席位校验（返回细化错误码），再委托
/// `RoomSession::issue_invite` 完成频控（非房主每 5 秒 1 次、玩家/观战合并计数）、签名票据与账本登记，
/// 成功后组装 `invite_issued`。
pub fn handle_invite_request(
    session: &mut RoomSession,
    host_identity: &DeviceIdentity,
    requester: &InviteRequester,
    msg: &InviteRequest,
    psk: &str,
    now_ms: u64,
) -> Result<InviteIssued, InviteRequestError> {
    let visibility = session.visibility();
    check_invite_request(
        session.admission().config(),
        session.lobby(),
        requester,
        msg.kind,
    )?;
    let issued = session
        .issue_invite(host_identity, requester, msg.kind, psk, now_ms)
        .map_err(map_admission_error)?;
    Ok(invite_issued_from(&issued, psk, visibility))
}

/// 以已认证请求者身份处理 `invite_request`：先用 `RoomSession::requester_for` 判定是否房主/在房成员，
/// 其余同 [`handle_invite_request`]。
pub fn handle_invite_request_for(
    session: &mut RoomSession,
    host_identity: &DeviceIdentity,
    requester_identity: &AuthenticatedIdentity,
    msg: &InviteRequest,
    psk: &str,
    now_ms: u64,
) -> Result<InviteIssued, InviteRequestError> {
    let requester = session.requester_for(requester_identity);
    handle_invite_request(session, host_identity, &requester, msg, psk, now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SigAlgo;
    use crate::admission::RoomAdmission;
    use crate::crypto::DeviceIdentity;
    use crate::invite::INVITE_TTL_DEFAULT_SEC;
    use crate::lobby::{HOST_PID, Lobby, RoomConfig};
    use crate::messages::ProtocolMessage;
    use crate::session::RoomSession;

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

    fn host_req() -> InviteRequester {
        InviteRequester {
            member_key: "host-device".into(),
            is_host: true,
            is_member: true,
        }
    }

    fn member_req() -> InviteRequester {
        InviteRequester {
            member_key: "guest-device".into(),
            is_host: false,
            is_member: true,
        }
    }

    #[test]
    fn host_and_member_issue_player_and_spectator_invites() {
        let (host, mut s) = session(Visibility::Private, RoomConfig::default());
        let now = 10_000;

        let player = handle_invite_request(
            &mut s,
            &host,
            &host_req(),
            &InviteRequest { kind: Role::Player },
            PSK,
            now,
        )
        .unwrap();
        assert_eq!(player.code_kind, InviteCodeKind::RoomCode);
        assert_eq!(player.code6, ROOM);
        assert_eq!(player.psk, PSK);
        assert_eq!(player.role, Role::Player);
        assert_eq!(player.visibility, Visibility::Private);
        assert_eq!(player.ticket_uses, InviteTicketUses::One);
        assert_eq!(player.short_ticket.len(), 8);
        assert!(player.oneclick_url.starts_with("snake-ss://invite?"));
        assert!(player.oneclick_url.contains("role=P"));
        assert_eq!(player.pw_enc, None);
        assert_eq!(player.expires_at, now + INVITE_TTL_DEFAULT_SEC * 1000);

        // 房主豁免频控：同一 5 秒窗口内（+1ms）连续请求观战仍签发成功（独立观战码 + reusable）。
        let spectator = handle_invite_request(
            &mut s,
            &host,
            &host_req(),
            &InviteRequest {
                kind: Role::Spectator,
            },
            PSK,
            now + 1,
        )
        .unwrap();
        assert_eq!(spectator.code_kind, InviteCodeKind::SpectatorCode);
        assert_eq!(spectator.code6, SPEC);
        assert_eq!(spectator.role, Role::Spectator);
        assert_eq!(spectator.ticket_uses, InviteTicketUses::Reusable);
        assert!(spectator.oneclick_url.contains("role=S"));
        assert_eq!(
            spectator.expires_at,
            now + 1 + INVITE_TTL_DEFAULT_SEC * 1000
        );

        // 私人房允许成员邀请：非房主成员（经已有设备入房）也可请求，额度独立于房主。
        let guest = DeviceIdentity::generate().unwrap();
        s.lobby_mut()
            .join_human("玩家二", Some(guest.device_id()), 0)
            .unwrap();
        let guest_identity = AuthenticatedIdentity {
            role: Role::Player,
            name: "玩家二".into(),
            device_id: guest.device_id(),
            sig_algo: SigAlgo::Ed25519,
            device_pubkey: guest.public_keys().ed25519.to_vec(),
            code6: Some(ROOM.into()),
            invite_ticket: None,
            rejoin_token: None,
        };
        let requester = s.requester_for(&guest_identity);
        assert!(!requester.is_host && requester.is_member);
        let member_issued = handle_invite_request_for(
            &mut s,
            &host,
            &guest_identity,
            &InviteRequest { kind: Role::Player },
            PSK,
            now + 2,
        )
        .unwrap();
        assert_eq!(member_issued.role, Role::Player);
        assert_eq!(member_issued.code_kind, InviteCodeKind::RoomCode);
        assert_eq!(member_issued.code6, ROOM);
        assert_eq!(member_issued.ticket_uses, InviteTicketUses::One);
        assert_eq!(
            member_issued.expires_at,
            now + 2 + INVITE_TTL_DEFAULT_SEC * 1000
        );

        // 消息可往返且为 invite_issued 标签。
        let msg = ProtocolMessage::InviteIssued(player.clone());
        let v = serde_json::to_value(&msg).unwrap();
        assert_eq!(v["type"], "invite_issued");
        assert_eq!(v["ticket_uses"], 1);
        assert_eq!(v["code_kind"], "room_code");
        assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), msg);
    }

    #[test]
    fn hidden_room_and_member_invite_disabled_errors() {
        // 隐藏房：非房主 → hidden_root_only（即使 allow_member_invite=true）。
        let (host, mut hidden) = session(Visibility::Hidden, RoomConfig::default());
        for kind in [Role::Player, Role::Spectator] {
            let err = handle_invite_request(
                &mut hidden,
                &host,
                &member_req(),
                &InviteRequest { kind },
                PSK,
                1000,
            )
            .unwrap_err();
            assert_eq!(err, InviteRequestError::HiddenRootOnly);
            assert_eq!(err.code(), "hidden_root_only");
            assert!(err.retry_after_ms().is_none());
        }
        // 隐藏房房主仍可签发玩家与观战邀请（房主豁免频控，连续签发均成功）。
        assert!(
            handle_invite_request(
                &mut hidden,
                &host,
                &host_req(),
                &InviteRequest { kind: Role::Player },
                PSK,
                1000,
            )
            .is_ok()
        );
        assert!(
            handle_invite_request(
                &mut hidden,
                &host,
                &host_req(),
                &InviteRequest {
                    kind: Role::Spectator
                },
                PSK,
                1_001,
            )
            .is_ok()
        );

        // 私人房关闭成员邀请：非房主 → invite_disabled_by_host；房主不受限。
        let mut cfg = RoomAdmissionConfig::new(Visibility::Private, ROOM, SPEC);
        cfg.allow_member_invite = false;
        let (host, mut closed) = session_with(cfg, RoomConfig::default());
        let err = handle_invite_request(
            &mut closed,
            &host,
            &member_req(),
            &InviteRequest { kind: Role::Player },
            PSK,
            1000,
        )
        .unwrap_err();
        assert_eq!(err, InviteRequestError::InviteDisabledByHost);
        assert_eq!(
            serde_json::to_value(err.to_protocol_message()).unwrap(),
            serde_json::json!({
                "type": "error",
                "code": "invite_disabled_by_host",
                "msg": "本房间仅房主可以邀请"
            })
        );
        assert!(
            handle_invite_request(
                &mut closed,
                &host,
                &host_req(),
                &InviteRequest { kind: Role::Player },
                PSK,
                1000,
            )
            .is_ok()
        );

        // 非成员（防御性）→ not_permitted。
        let err = handle_invite_request(
            &mut closed,
            &host,
            &InviteRequester {
                member_key: "stranger".into(),
                is_host: false,
                is_member: false,
            },
            &InviteRequest { kind: Role::Player },
            PSK,
            1000,
        )
        .unwrap_err();
        assert_eq!(err, InviteRequestError::NotPermitted);
        assert_eq!(err.code(), "not_permitted");

        // 公开房允许成员邀请：成员可签发。
        let (host, mut public) = session(Visibility::Public, RoomConfig::default());
        assert!(
            handle_invite_request(
                &mut public,
                &host,
                &member_req(),
                &InviteRequest {
                    kind: Role::Spectator
                },
                PSK,
                1000,
            )
            .is_ok()
        );
    }

    #[test]
    fn playing_phase_invite_rules() {
        let room_cfg = RoomConfig {
            max_spectators: 1,
            ..Default::default()
        };
        let (host, mut s) = session(Visibility::Private, room_cfg);
        s.lobby_mut()
            .join_human("玩家二", Some("dev-2".into()), 0)
            .unwrap();
        // 开局前已有一名观众（观战席上限 1，此后观战席视为已满）。
        s.lobby_mut()
            .join_spectator("观众甲", Some("dev-s".into()), 0)
            .unwrap();
        s.lobby_mut().set_ready(2, true, 1000).unwrap();
        s.lobby_mut().start_manual(HOST_PID, 2000).unwrap();
        assert_eq!(s.lobby().phase, RoomPhase::Playing);

        // 对局中任何 kind=player 请求（房主或成员）→ game_in_progress。
        for requester in [host_req(), member_req()] {
            let err = handle_invite_request(
                &mut s,
                &host,
                &requester,
                &InviteRequest { kind: Role::Player },
                PSK,
                3000,
            )
            .unwrap_err();
            assert_eq!(err, InviteRequestError::GameInProgress);
            assert_eq!(err.code(), "game_in_progress");
        }

        // 对局中非房主请求观战 → host_only_in_game（权限先于席位与开关）。
        let err = handle_invite_request(
            &mut s,
            &host,
            &member_req(),
            &InviteRequest {
                kind: Role::Spectator,
            },
            PSK,
            3000,
        )
        .unwrap_err();
        assert_eq!(err, InviteRequestError::HostOnlyInGame);
        assert_eq!(err.code(), "host_only_in_game");

        // 房主请求观战但关闭中途观战 → spectate_disabled（阶段规则先于席位上限）。
        s.lobby_mut().config.allow_midgame_spectate = false;
        let err = handle_invite_request(
            &mut s,
            &host,
            &host_req(),
            &InviteRequest {
                kind: Role::Spectator,
            },
            PSK,
            3001,
        )
        .unwrap_err();
        assert_eq!(err, InviteRequestError::SpectateDisabled);
        assert_eq!(err.code(), "spectate_disabled");

        // 允许中途观战但观战席已满 → spectator_full。
        s.lobby_mut().config.allow_midgame_spectate = true;
        let err = handle_invite_request(
            &mut s,
            &host,
            &host_req(),
            &InviteRequest {
                kind: Role::Spectator,
            },
            PSK,
            3002,
        )
        .unwrap_err();
        assert_eq!(err, InviteRequestError::SpectatorFull);
        assert_eq!(err.code(), "spectator_full");

        // 以上失败均不占用频控额度：腾出观战席后房主立即成功。
        s.lobby_mut().leave_spectator(1, 3003).unwrap();
        assert!(s.lobby().spectators.is_empty());
        let ok = handle_invite_request(
            &mut s,
            &host,
            &host_req(),
            &InviteRequest {
                kind: Role::Spectator,
            },
            PSK,
            3_004,
        )
        .unwrap();
        assert_eq!(ok.code_kind, InviteCodeKind::SpectatorCode);
        assert_eq!(ok.code6, SPEC);
        assert_eq!(ok.ticket_uses, InviteTicketUses::Reusable);
        assert_eq!(ok.expires_at, 3_004 + INVITE_TTL_DEFAULT_SEC * 1000);
    }

    #[test]
    fn lobby_seat_limits_and_rate_limit() {
        let room_cfg = RoomConfig {
            max_players: 2,
            max_spectators: 1,
            ..Default::default()
        };
        let (host, mut s) = session(Visibility::Private, room_cfg);
        s.lobby_mut()
            .join_human("玩家二", Some("dev-2".into()), 0)
            .unwrap();
        // 玩家席位已满 → room_full（席位校验对所有请求者一致）。
        let err = handle_invite_request(
            &mut s,
            &host,
            &host_req(),
            &InviteRequest { kind: Role::Player },
            PSK,
            1000,
        )
        .unwrap_err();
        assert_eq!(err, InviteRequestError::RoomFull);
        assert_eq!(err.code(), "room_full");
        // 观战席满 → spectator_full。
        s.lobby_mut()
            .join_spectator("观众甲", Some("dev-s".into()), 0)
            .unwrap();
        let err = handle_invite_request(
            &mut s,
            &host,
            &host_req(),
            &InviteRequest {
                kind: Role::Spectator,
            },
            PSK,
            1000,
        )
        .unwrap_err();
        assert_eq!(err, InviteRequestError::SpectatorFull);

        // 频控：每名非房主成员（按 member_key）每 5 秒 1 次，玩家/观战合并计数；房主豁免；失败不占用频控名额。
        let (host, mut r) = session(Visibility::Private, RoomConfig::default());
        let ok = handle_invite_request(
            &mut r,
            &host,
            &member_req(),
            &InviteRequest { kind: Role::Player },
            PSK,
            10_000,
        )
        .unwrap();
        assert_eq!(ok.role, Role::Player);
        // 500ms 后换 kind 请求观战（仍合并计数）→ invite_rate_limited(retry_after_ms=4500)。
        let err = handle_invite_request(
            &mut r,
            &host,
            &member_req(),
            &InviteRequest {
                kind: Role::Spectator,
            },
            PSK,
            10_500,
        )
        .unwrap_err();
        assert_eq!(
            err,
            InviteRequestError::InviteRateLimited {
                retry_after_ms: 4500
            }
        );
        assert_eq!(err.retry_after_ms(), Some(4500));
        assert_eq!(
            serde_json::to_value(err.to_protocol_message()).unwrap(),
            serde_json::json!({
                "type": "error",
                "code": "invite_rate_limited",
                "msg": "邀请过于频繁，请稍后重试",
                "retry_after_ms": 4500
            })
        );
        // 5 秒窗口满后可再次签发。
        assert!(
            handle_invite_request(
                &mut r,
                &host,
                &member_req(),
                &InviteRequest {
                    kind: Role::Spectator
                },
                PSK,
                15_000,
            )
            .is_ok()
        );

        // 房主豁免频控：5 秒窗口内连续请求（玩家→观战）均签发成功，不检查也不写入频控表。
        assert!(
            handle_invite_request(
                &mut r,
                &host,
                &host_req(),
                &InviteRequest { kind: Role::Player },
                PSK,
                15_001,
            )
            .is_ok()
        );
        assert!(
            handle_invite_request(
                &mut r,
                &host,
                &host_req(),
                &InviteRequest {
                    kind: Role::Spectator
                },
                PSK,
                15_002,
            )
            .is_ok()
        );
        // 房主连续签发不影响成员额度：成员自 15_000 成功签发后到 20_000 窗口满可再签发。
        assert!(
            handle_invite_request(
                &mut r,
                &host,
                &member_req(),
                &InviteRequest { kind: Role::Player },
                PSK,
                20_000,
            )
            .is_ok()
        );
        // 成员频控仍按 member_key 生效：窗口内换 kind 同样被拒（20_001 距上次成功仅 1ms）。
        let err = handle_invite_request(
            &mut r,
            &host,
            &member_req(),
            &InviteRequest {
                kind: Role::Spectator,
            },
            PSK,
            20_001,
        )
        .unwrap_err();
        assert_eq!(
            err,
            InviteRequestError::InviteRateLimited {
                retry_after_ms: 4_999
            }
        );
    }

    #[test]
    fn error_codes_retry_and_wire_messages_cover_all_variants() {
        let cases: [(InviteRequestError, &str, Option<u64>); 9] = [
            (InviteRequestError::NotPermitted, "not_permitted", None),
            (InviteRequestError::HiddenRootOnly, "hidden_root_only", None),
            (
                InviteRequestError::InviteDisabledByHost,
                "invite_disabled_by_host",
                None,
            ),
            (InviteRequestError::GameInProgress, "game_in_progress", None),
            (
                InviteRequestError::HostOnlyInGame,
                "host_only_in_game",
                None,
            ),
            (
                InviteRequestError::SpectateDisabled,
                "spectate_disabled",
                None,
            ),
            (InviteRequestError::SpectatorFull, "spectator_full", None),
            (InviteRequestError::RoomFull, "room_full", None),
            (
                InviteRequestError::InviteRateLimited {
                    retry_after_ms: 1200,
                },
                "invite_rate_limited",
                Some(1200),
            ),
        ];
        for (err, code, retry) in cases {
            assert_eq!(err.code(), code);
            assert_eq!(err.retry_after_ms(), retry);
            let msg = err.to_error_message();
            assert_eq!(msg.code, code);
            assert!(!msg.msg.is_empty());
            assert_eq!(msg.retry_after_ms, retry);
            let wire = ProtocolMessage::Error(msg.clone());
            let v = serde_json::to_value(&wire).unwrap();
            assert_eq!(v["type"], "error");
            assert_eq!(v["code"], code);
            if let Some(ms) = retry {
                assert_eq!(v["retry_after_ms"], ms);
            } else {
                assert!(v.get("retry_after_ms").is_none());
            }
            assert_eq!(serde_json::from_value::<ProtocolMessage>(v).unwrap(), wire);
        }
        // 回退分支：准入层的其他错误。
        let fallback = map_admission_error(AdmissionError::InviteUsed);
        assert!(matches!(fallback, InviteRequestError::Admission(_)));
        assert_eq!(fallback.code(), "invite_rejected");
        assert_eq!(fallback.retry_after_ms(), None);
    }
}
