//! 等待大厅倒计时广播消息与房主“立即开始”确认的离线接线层
//! （`auto_start_countdown` / `auto_start_cancelled` / `auto_start_paused` / `auto_start_resumed` /
//! `auto_start_skip`）；纯离线，无网络 IO、无时钟。
//!
//! 对应方案 R67 / R168 / R179 / R185 / R186 / R188 / R201 / R202（v6.1 Q2 A、v6.2 Q4 C、v6.3 Q1 B/Q2 B/Q4 A、
//! v6.4 Q1 A/Q2 C）与 §10.1：
//! - `LobbyEvent::{AutoStartCountdown, AutoStartCancelled, AutoStartPaused, AutoStartResumed}` 由
//!   [`lobby_event_to_message`] / [`countdown_messages`] 一一转成线协议广播消息（字段与标签一致，
//!   其余大厅事件返回 `None`）；
//! - 房主打开“立即开始”二次确认弹窗：[`host_open_skip_dialog`] → `auto_start_paused
//!   { reason:"host_confirm_dialog", remaining_ms }` 冻结倒计时；关闭/取消：[`host_close_skip_dialog`] →
//!   `auto_start_resumed { remaining_ms }` 从剩余毫秒数继续（R202）；
//! - 倒计时期间房主掉线：`Lobby::player_disconnected(1, now_ms)` 冻结并给出
//!   `auto_start_paused { reason:"host_disconnected", remaining_ms }`，冻结期间拒绝新玩家加入、
//!   角色切换与观众加入/重新观战（`host_unavailable`，R201）；房主重连后
//!   `Lobby::player_reconnected(1, now_ms)` 给出 `auto_start_resumed { remaining_ms }` 并从剩余秒数
//!   继续（R188）；房主离线期间不会重新进入倒计时；
//! - 房主“立即开始”：[`handle_auto_start_skip`] 处理 `auto_start_skip { reason:"host_skip_countdown" }`，
//!   仅房主（`not_host`）、仅倒计时期间（`not_in_countdown`）、门禁仍满足（`start_requirements_unmet`）
//!   时立即广播 `start` 并结束倒计时（R179）。
//!
//! 边界：不发送/加密消息、不管理房主掉线超时计时器（超过等待上限由上层按房主掉线规则销毁/结算）、
//! 不构造 `start` 消息本体（由 `round_flow::build_start` 负责）、不处理 UI 弹层本身。

use crate::lobby::{
    AutoStartCancelReason, AutoStartPauseReason, HOST_PID, Lobby, LobbyError, LobbyEvent,
};
use crate::messages::{
    AutoStartCancelled, AutoStartCountdown, AutoStartPaused, AutoStartResumed, AutoStartSkip,
    AutoStartSkipReason, ProtocolMessage,
};

/// 把大厅事件转成倒计时相关线协议广播消息；不属于倒计时的其他事件返回 `None`。
pub fn lobby_event_to_message(ev: &LobbyEvent) -> Option<ProtocolMessage> {
    match ev {
        LobbyEvent::AutoStartCountdown {
            seconds,
            start_at_ms,
        } => Some(ProtocolMessage::AutoStartCountdown(AutoStartCountdown {
            seconds: *seconds,
            start_at_ms: *start_at_ms,
        })),
        LobbyEvent::AutoStartCancelled { reason } => {
            Some(ProtocolMessage::AutoStartCancelled(AutoStartCancelled {
                reason: *reason,
            }))
        }
        LobbyEvent::AutoStartPaused {
            reason,
            remaining_ms,
        } => Some(ProtocolMessage::AutoStartPaused(AutoStartPaused {
            reason: *reason,
            remaining_ms: *remaining_ms,
        })),
        LobbyEvent::AutoStartResumed { remaining_ms } => {
            Some(ProtocolMessage::AutoStartResumed(AutoStartResumed {
                remaining_ms: *remaining_ms,
            }))
        }
        _ => None,
    }
}

/// 从一批大厅事件中按原顺序挑出倒计时广播消息。
pub fn countdown_messages(events: &[LobbyEvent]) -> Vec<ProtocolMessage> {
    events.iter().filter_map(lobby_event_to_message).collect()
}

/// 房主在倒计时期间打开“立即开始”二次确认弹窗（本机界面动作）：
/// 暂停倒计时并广播 `auto_start_paused(reason="host_confirm_dialog", remaining_ms)`。
pub fn host_open_skip_dialog(
    lobby: &mut Lobby,
    now_ms: u64,
) -> Result<Vec<LobbyEvent>, LobbyError> {
    lobby.host_open_confirm_dialog(HOST_PID, now_ms)
}

/// 房主关闭/取消“立即开始”二次确认弹窗：从剩余毫秒数继续倒计时并广播
/// `auto_start_resumed(remaining_ms)`。
pub fn host_close_skip_dialog(
    lobby: &mut Lobby,
    now_ms: u64,
) -> Result<Vec<LobbyEvent>, LobbyError> {
    lobby.host_close_confirm_dialog(HOST_PID, now_ms)
}

/// 处理 `auto_start_skip`（C→H，仅房主、仅倒计时期间）：校验后立即开始并结束倒计时。
/// 错误：非房主 `not_host`、非等待大厅 `not_in_lobby`、不在倒计时 `not_in_countdown`、
/// 门禁已变化 `start_requirements_unmet`。
pub fn handle_auto_start_skip(
    lobby: &mut Lobby,
    actor_pid: u8,
    msg: &AutoStartSkip,
) -> Result<Vec<LobbyEvent>, LobbyError> {
    let AutoStartSkipReason::HostSkipCountdown = msg.reason;
    lobby.auto_start_skip(actor_pid)
}

/// 倒计时取消原因是否属于“房主界面动作”（`host_cancelled` / `host_menu_opened`），供调用方判断。
pub const fn is_host_cancel_reason(reason: AutoStartCancelReason) -> bool {
    matches!(
        reason,
        AutoStartCancelReason::HostCancelled
            | AutoStartCancelReason::HostMenuOpened
            | AutoStartCancelReason::HostConfirmDialogCancelled
    )
}

/// 倒计时暂停原因是否由房主掉线引起（掉线冻结期间执行 R201 拒绝新成员/角色切换）。
pub const fn is_host_disconnected_pause(reason: AutoStartPauseReason) -> bool {
    matches!(reason, AutoStartPauseReason::HostDisconnected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lobby::{RoomConfig, RoomPhase, StartSource};
    use serde_json::json;

    /// 房主 + 在线玩家二（pid=2）；`auto_start=true` 且在 `now=1000` 就绪 → 倒计时到点 `4000`。
    fn lobby_ready(auto_start: bool) -> Lobby {
        let config = RoomConfig {
            auto_start_on_ready: auto_start,
            ..Default::default()
        };
        let mut l = Lobby::new(config, "room-1", "房主", None).unwrap();
        l.join_human("玩家二", Some("dev-2".into()), 0).unwrap();
        l.set_ready(2, true, 1000).unwrap();
        l
    }

    #[test]
    fn countdown_events_map_to_wire_messages_in_order() {
        let l = lobby_ready(true);
        assert_eq!(l.countdown.as_ref().map(|c| c.start_at_ms), Some(4000));
        assert!(!l.countdown_paused());

        let events = vec![
            LobbyEvent::MembersUpdated,
            LobbyEvent::AutoStartCountdown {
                seconds: 3,
                start_at_ms: 4000,
            },
            LobbyEvent::AutoStartCancelled {
                reason: AutoStartCancelReason::MemberJoined,
            },
            LobbyEvent::AutoStartPaused {
                reason: AutoStartPauseReason::HostDisconnected,
                remaining_ms: 2500,
            },
            LobbyEvent::AutoStartResumed { remaining_ms: 2500 },
        ];
        assert!(lobby_event_to_message(&LobbyEvent::MembersUpdated).is_none());
        let msgs = countdown_messages(&events);
        assert_eq!(msgs.len(), 4);
        assert_eq!(
            serde_json::to_value(&msgs[0]).unwrap(),
            json!({"type": "auto_start_countdown", "seconds": 3, "start_at_ms": 4000})
        );
        assert_eq!(
            serde_json::to_value(&msgs[1]).unwrap(),
            json!({"type": "auto_start_cancelled", "reason": "member_joined"})
        );
        assert_eq!(
            serde_json::to_value(&msgs[2]).unwrap(),
            json!({"type": "auto_start_paused", "reason": "host_disconnected", "remaining_ms": 2500})
        );
        assert_eq!(
            serde_json::to_value(&msgs[3]).unwrap(),
            json!({"type": "auto_start_resumed", "remaining_ms": 2500})
        );
        // 往返一致。
        for m in &msgs {
            let text = serde_json::to_string(m).unwrap();
            assert_eq!(&serde_json::from_str::<ProtocolMessage>(&text).unwrap(), m);
        }
        assert!(is_host_cancel_reason(AutoStartCancelReason::HostMenuOpened));
        assert!(!is_host_cancel_reason(AutoStartCancelReason::MemberJoined));
        assert!(is_host_disconnected_pause(
            AutoStartPauseReason::HostDisconnected
        ));
        assert!(!is_host_disconnected_pause(
            AutoStartPauseReason::HostConfirmDialog
        ));
    }

    #[test]
    fn host_confirm_dialog_pauses_then_resumes_remaining_ms() {
        let mut l = lobby_ready(true); // 到点 4000
        let ev = host_open_skip_dialog(&mut l, 2000).unwrap();
        assert_eq!(
            ev,
            vec![LobbyEvent::AutoStartPaused {
                reason: AutoStartPauseReason::HostConfirmDialog,
                remaining_ms: 2000,
            }]
        );
        assert_eq!(
            serde_json::to_value(&countdown_messages(&ev)[0]).unwrap(),
            json!({"type": "auto_start_paused", "reason": "host_confirm_dialog", "remaining_ms": 2000})
        );
        assert!(l.countdown_paused());
        assert!(
            !l.host_frozen(),
            "确认弹窗暂停不触发 R201 的 host_unavailable"
        );
        // 重复打开幂等、不重置剩余毫秒数。
        assert!(host_open_skip_dialog(&mut l, 2500).unwrap().is_empty());
        assert_eq!(l.countdown_pause().unwrap().remaining_ms, 2000);
        // 冻结期间 tick 既不到点也不取消。
        assert!(l.tick(50_000).is_empty());
        assert!(l.countdown.is_some());
        assert_eq!(l.phase, RoomPhase::Lobby);

        // 关闭弹窗：从 now=3000 起继续剩余 2000ms → 新到点 5000。
        let ev = host_close_skip_dialog(&mut l, 3000).unwrap();
        assert_eq!(
            ev,
            vec![LobbyEvent::AutoStartResumed { remaining_ms: 2000 }]
        );
        assert_eq!(
            serde_json::to_value(&countdown_messages(&ev)[0]).unwrap(),
            json!({"type": "auto_start_resumed", "remaining_ms": 2000})
        );
        assert!(!l.countdown_paused());
        assert_eq!(l.countdown.as_ref().unwrap().start_at_ms, 5000);
        // 再次关闭幂等。
        assert!(host_close_skip_dialog(&mut l, 3100).unwrap().is_empty());
        assert!(l.tick(4999).is_empty());
        let events = l.tick(5000);
        match events.as_slice() {
            [LobbyEvent::StartMatch { info }] => {
                assert_eq!(info.started_by, StartSource::AutoCountdown);
                assert_eq!(info.round_no, 1);
            }
            other => panic!("意外的 tick 事件: {other:?}"),
        }

        // 权限与阶段错误。
        let mut off = lobby_ready(false);
        assert_eq!(
            host_open_skip_dialog(&mut off, 1000).unwrap_err(),
            LobbyError::NotInCountdown
        );
        assert_eq!(
            host_close_skip_dialog(&mut off, 1000).unwrap_err(),
            LobbyError::NotInCountdown
        );
        let mut l2 = lobby_ready(true);
        assert_eq!(
            l2.host_open_confirm_dialog(2, 1500).unwrap_err(),
            LobbyError::NotHost
        );
        // 暂停期间房主“取消”（打开邀请/更多菜单）：取消倒计时并清空暂停态。
        host_open_skip_dialog(&mut l2, 1500).unwrap();
        let ev = l2
            .cancel_countdown(HOST_PID, AutoStartCancelReason::HostMenuOpened, 1600)
            .unwrap();
        assert_eq!(
            ev,
            vec![LobbyEvent::AutoStartCancelled {
                reason: AutoStartCancelReason::HostMenuOpened
            }]
        );
        assert!(l2.countdown.is_none());
        assert!(!l2.countdown_paused());
    }

    #[test]
    fn host_disconnect_during_countdown_freezes_and_reconnect_resumes() {
        let mut l = lobby_ready(true); // 到点 4000
        let ev = l.player_disconnected(HOST_PID, 1500).unwrap();
        assert_eq!(
            ev,
            vec![LobbyEvent::AutoStartPaused {
                reason: AutoStartPauseReason::HostDisconnected,
                remaining_ms: 2500,
            }]
        );
        assert!(l.host_frozen());
        assert!(l.countdown_paused());
        // 冻结期间不到点、不取消、不开始。
        assert!(l.tick(99_000).is_empty());
        assert_eq!(l.phase, RoomPhase::Lobby);
        // R201：冻结期间拒绝新玩家加入、观众加入（host_unavailable）。
        assert_eq!(
            l.join_human("新玩家", None, 1600).unwrap_err(),
            LobbyError::HostUnavailable
        );
        assert_eq!(
            l.join_spectator("新观众", None, 1600).unwrap_err(),
            LobbyError::HostUnavailable
        );
        assert_eq!(
            serde_json::to_value(LobbyError::HostUnavailable).unwrap(),
            json!({"code": "host_unavailable"})
        );

        // 房主重连：从剩余 2500ms 继续（now=2000 → 新到点 4500）。
        let ev = l.player_reconnected(HOST_PID, 2000).unwrap();
        assert_eq!(
            ev,
            vec![LobbyEvent::AutoStartResumed { remaining_ms: 2500 }]
        );
        assert!(!l.host_frozen());
        assert!(!l.countdown_paused());
        assert_eq!(l.countdown.as_ref().unwrap().start_at_ms, 4500);
        assert!(l.tick(4499).is_empty());
        let events = l.tick(4500);
        assert!(matches!(
            events.as_slice(),
            [LobbyEvent::StartMatch { info }] if info.started_by == StartSource::AutoCountdown
        ));
    }

    #[test]
    fn frozen_lobby_rejects_spectator_reconnect_and_switch_role_until_host_returns() {
        let config = RoomConfig {
            auto_start_on_ready: true,
            ..Default::default()
        };
        let mut l = Lobby::new(config, "room-1", "房主", None).unwrap();
        l.join_human("玩家二", Some("dev-2".into()), 0).unwrap();
        let (sid, _) = l.join_spectator("观众甲", Some("dev-s".into()), 0).unwrap();
        l.spectator_disconnected(sid, 500).unwrap();
        l.set_ready(2, true, 1000).unwrap(); // 倒计时到点 4000
        assert!(l.countdown.is_some());

        l.player_disconnected(HOST_PID, 1500).unwrap();
        assert!(l.host_frozen());
        // 冻结期间观众重连、观众转玩家均返回 host_unavailable。
        assert_eq!(
            l.spectator_reconnected(sid, 1600).unwrap_err(),
            LobbyError::HostUnavailable
        );
        assert_eq!(
            l.switch_spectator_to_player(sid, 1600).unwrap_err(),
            LobbyError::HostUnavailable
        );

        // 房主重连后恢复操作（倒计时继续到 4500），观众重连恢复原观战席且不影响倒计时。
        l.player_reconnected(HOST_PID, 2000).unwrap();
        assert!(!l.host_frozen());
        let ev = l.spectator_reconnected(sid, 2100).unwrap();
        assert!(ev.is_empty());
        assert!(l.spectators.iter().any(|s| s.sid == sid && s.online));
        assert_eq!(l.countdown.as_ref().unwrap().start_at_ms, 4500);
        assert!(matches!(
            l.tick(4500).as_slice(),
            [LobbyEvent::StartMatch { info }] if info.started_by == StartSource::AutoCountdown
        ));
        // 开赛后再执行角色切换按阶段拒绝（不是 host_unavailable）。
        assert_eq!(
            l.switch_spectator_to_player(sid, 4600).unwrap_err(),
            LobbyError::NotInLobby
        );
    }

    #[test]
    fn host_freeze_then_member_disconnect_cancels_and_host_offline_blocks_rearm() {
        let mut l = lobby_ready(true); // 到点 4000
        // 房主掉线冻结。
        l.player_disconnected(HOST_PID, 1200).unwrap();
        assert!(l.host_frozen());
        // 冻结期间既有在线成员掉线：按既有规则取消倒计时。
        let ev = l.player_disconnected(2, 1300).unwrap();
        assert!(ev.contains(&LobbyEvent::AutoStartCancelled {
            reason: AutoStartCancelReason::PlayerDisconnected,
        }));
        assert!(l.countdown.is_none());
        assert!(!l.countdown_paused());
        // 房主离线期间即使成员重连就绪也不重新起倒计时。
        let ev = l.player_reconnected(2, 1400).unwrap();
        assert!(
            !ev.iter()
                .any(|e| matches!(e, LobbyEvent::AutoStartCountdown { .. }))
        );
        assert!(l.countdown.is_none());
        // 房主重连后满足条件才重新 3 秒倒计时。
        let ev = l.player_reconnected(HOST_PID, 2000).unwrap();
        assert!(!l.host_frozen());
        assert!(ev.iter().any(|e| matches!(
            e,
            LobbyEvent::AutoStartCountdown {
                seconds: 3,
                start_at_ms: 5000
            }
        )));

        // 无倒计时时房主掉线不产生任何事件（倒计时暂停只针对倒计时期间）。
        let mut off = lobby_ready(false);
        assert!(off.player_disconnected(HOST_PID, 1000).unwrap().is_empty());
        assert!(!off.countdown_paused());
    }

    #[test]
    fn auto_start_skip_starts_immediately_and_reports_errors() {
        let msg = AutoStartSkip {
            reason: AutoStartSkipReason::HostSkipCountdown,
        };
        assert_eq!(
            serde_json::to_value(ProtocolMessage::AutoStartSkip(msg.clone())).unwrap(),
            json!({"type": "auto_start_skip", "reason": "host_skip_countdown"})
        );

        let mut l = lobby_ready(true);
        assert_eq!(
            handle_auto_start_skip(&mut l, 2, &msg).unwrap_err(),
            LobbyError::NotHost
        );
        let ev = handle_auto_start_skip(&mut l, HOST_PID, &msg).unwrap();
        match ev.as_slice() {
            [LobbyEvent::StartMatch { info }] => {
                assert_eq!(info.started_by, StartSource::HostInstantStart);
                assert_eq!(info.round_no, 1);
            }
            other => panic!("意外的开始事件: {other:?}"),
        }
        assert!(l.countdown.is_none());
        assert_eq!(l.phase, RoomPhase::Playing);

        // 不在倒计时：not_in_countdown（含序列化错误码）。
        let mut off = lobby_ready(false);
        let err = handle_auto_start_skip(&mut off, HOST_PID, &msg).unwrap_err();
        assert_eq!(err, LobbyError::NotInCountdown);
        assert_eq!(
            serde_json::to_value(&err).unwrap()["code"],
            "not_in_countdown"
        );

        // 门禁在倒计时期间变化（模拟玩家二取消就绪但倒计时未取消）：start_requirements_unmet，倒计时保留。
        let mut l3 = lobby_ready(true);
        l3.players.iter_mut().find(|p| p.pid == 2).unwrap().ready = false;
        let err = handle_auto_start_skip(&mut l3, HOST_PID, &msg).unwrap_err();
        assert!(matches!(err, LobbyError::StartRequirementsUnmet { .. }));
        assert_eq!(
            serde_json::to_value(&err).unwrap()["code"],
            "start_requirements_unmet"
        );
        assert!(l3.countdown.is_some());
        assert_eq!(l3.phase, RoomPhase::Lobby);
    }
}
