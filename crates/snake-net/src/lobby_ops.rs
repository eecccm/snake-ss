//! 等待大厅成员指令（`ready` / `ai_add` / `ai_remove` / `ai_change_difficulty`）与名册广播
//! （`members_updated` / `member_switched`）的离线接线层；纯离线，无网络 IO、无时钟。
//!
//! 对应方案 §10.1 消息表：
//! - `ready { pid, ready }`（C→H）：玩家就绪/取消就绪；房主不发/不参与（`host_cannot_ready`）；
//!   成功后产生 `MembersUpdated` 与倒计时取消/重排事件（R168/R185）；
//! - `ai_add { count, difficulties[] }`（C→H，仅房主、仅等待大厅、`allow_ai_backfill=true`）：一次添加
//!   1~3 个 AI，整体校验（AI 总数 ≤3、座位数 ≤ `max_players`），失败不改状态；成功后只广播一次
//!   `members_updated` 并按既有口径取消/重排倒计时（`ai_roster_changed`，R168）；
//! - `ai_remove { pid }`（C→H，仅房主、仅等待大厅、`pid` 必须为 AI）：释放席位、系列赛进行中保留
//!   withdrawn 记录；
//! - `ai_change_difficulty { pid, new_difficulty }`（C→H，仅房主、仅等待大厅）：视为新 AI（旧 AI 标
//!   withdrawn 保留积分，新 AI 新 pid、积分 0、按新难度取最小可用序号）；
//! - `members_updated`（H→广播）：方案要求 `ai_remove`/`ai_change_difficulty` 等成功后广播但未列出字段，
//!   本实现取最小必要集并复用 `welcome` 名册槽位（`players[]`、`spectators[]`、`round_no`、
//!   `series_locked`）；[`members_updated_message`] 直接取 `Lobby` 当前名册快照；
//! - `member_switched { sid, new_pid, name, at_round_no }`（H→广播）：观众转玩家后广播，
//!   `at_round_no = lobby.round_no + 1`（当前在等待大厅，取下一局局号）。
//!
//! 边界：不发送/加密消息、不做 PSK/票据/PoP 校验（`switch_role` 由 `session`/上层负责）、不处理
//! `invite_*`/`join_rejected`/`error`/`bye`/`ping`/`pong`/`lobby_query`/`lobby_announce`/`decide`。

use crate::lobby::{HOST_PID, Lobby, LobbyError, LobbyEvent, MAX_AI, RoomPhase};
use crate::lobby_countdown::lobby_event_to_message;
use crate::messages::{
    AiAdd, AiChangeDifficulty, AiRemove, MemberSwitched, MembersUpdated, ProtocolMessage,
    ReadyMessage, WelcomePlayer, WelcomeSpectator,
};

/// `ai_add` 成功结果：按请求顺序返回新分配（或恢复）的 AI `pid`，以及合并后的大厅事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiAddOutcome {
    pub added_pids: Vec<u8>,
    pub events: Vec<LobbyEvent>,
}

/// 处理 `ready`：委托 `Lobby::set_ready`（非等待大厅 `not_in_lobby`、房主 `host_cannot_ready`、
/// 未知玩家 `player_not_found`、掉线/非在座真人 `player_not_online`）。
pub fn handle_ready(
    lobby: &mut Lobby,
    msg: &ReadyMessage,
    now_ms: u64,
) -> Result<Vec<LobbyEvent>, LobbyError> {
    lobby.set_ready(msg.pid, msg.ready, now_ms)
}

/// 处理 `ai_add`：校验房主/阶段/补位开关/`count` 一致性后批量添加 AI（原子校验，失败不改状态）。
///
/// 错误优先级：非房主 `not_host` → 非等待大厅 `not_in_lobby` → 关闭 AI 补位 `ai_disabled_by_host` →
/// `count=0` 或 `count != difficulties.len()` 返回 `invalid_config{detail:"ai_add_count_invalid"}` →
/// 超过 3 个 AI `ai_limit_reached` → 座位不足 `room_full`。
pub fn handle_ai_add(
    lobby: &mut Lobby,
    actor_pid: u8,
    msg: &AiAdd,
    now_ms: u64,
) -> Result<AiAddOutcome, LobbyError> {
    if actor_pid != HOST_PID {
        return Err(LobbyError::NotHost);
    }
    if lobby.phase != RoomPhase::Lobby {
        return Err(LobbyError::NotInLobby);
    }
    if !lobby.config.allow_ai_backfill {
        return Err(LobbyError::AiDisabledByHost);
    }
    if msg.count == 0 || msg.count as usize != msg.difficulties.len() {
        return Err(LobbyError::InvalidConfig {
            detail: "ai_add_count_invalid".into(),
        });
    }
    if msg.difficulties.len() > MAX_AI {
        return Err(LobbyError::AiLimitReached);
    }
    let (added_pids, events) = lobby.add_ai_batch(actor_pid, &msg.difficulties, now_ms)?;
    Ok(AiAddOutcome { added_pids, events })
}

/// 处理 `ai_remove`：委托 `Lobby::remove_ai`（仅房主、仅等待大厅、目标必须是 AI，否则
/// `not_host`/`not_in_lobby`/`not_ai`）。
pub fn handle_ai_remove(
    lobby: &mut Lobby,
    actor_pid: u8,
    msg: &AiRemove,
    now_ms: u64,
) -> Result<Vec<LobbyEvent>, LobbyError> {
    lobby.remove_ai(actor_pid, msg.pid, now_ms)
}

/// 处理 `ai_change_difficulty`：委托 `Lobby::change_ai_difficulty`（仅房主、仅等待大厅、
/// `allow_ai_backfill=true`、目标必须是 AI）；返回新 AI 的 `pid` 与事件。
pub fn handle_ai_change_difficulty(
    lobby: &mut Lobby,
    actor_pid: u8,
    msg: &AiChangeDifficulty,
    now_ms: u64,
) -> Result<(u8, Vec<LobbyEvent>), LobbyError> {
    lobby.change_ai_difficulty(actor_pid, msg.pid, msg.new_difficulty, now_ms)
}

/// 生成 `members_updated` 广播消息：取 `Lobby` 当前名册快照（玩家复用 `WelcomePlayer`、
/// 观众复用 `WelcomeSpectator`，附 `round_no` 与 `series_locked`）。
pub fn members_updated_message(lobby: &Lobby) -> ProtocolMessage {
    ProtocolMessage::MembersUpdated(MembersUpdated {
        players: lobby.players.iter().map(WelcomePlayer::from_slot).collect(),
        spectators: lobby
            .spectators
            .iter()
            .map(WelcomeSpectator::from_slot)
            .collect(),
        round_no: lobby.round_no,
        series_locked: lobby.series_locked,
    })
}

/// 把 `LobbyEvent::MemberSwitched` 转成 `member_switched` 广播消息（其他事件返回 `None`）。
/// `at_round_no` 取 `lobby.round_no + 1`（当前在等待大厅，下一局以玩家身份参赛）。
pub fn member_switched_message(lobby: &Lobby, ev: &LobbyEvent) -> Option<ProtocolMessage> {
    match ev {
        LobbyEvent::MemberSwitched { sid, new_pid, name } => {
            Some(ProtocolMessage::MemberSwitched(MemberSwitched {
                sid: *sid,
                new_pid: *new_pid,
                name: name.clone(),
                at_round_no: lobby.round_no.saturating_add(1),
            }))
        }
        _ => None,
    }
}

/// 该事件是否意味着等待大厅名册或就绪状态变化（需要广播 `members_updated` 刷新）。
pub const fn is_roster_event(ev: &LobbyEvent) -> bool {
    matches!(
        ev,
        LobbyEvent::MemberJoined { .. }
            | LobbyEvent::MembersUpdated
            | LobbyEvent::SpectatorJoined { .. }
            | LobbyEvent::SpectatorLeft { .. }
            | LobbyEvent::MemberSwitched { .. }
    )
}

fn push_roster_broadcasts(
    out: &mut Vec<ProtocolMessage>,
    lobby: &Lobby,
    events: &[LobbyEvent],
    include_countdown: bool,
) {
    let mut roster_emitted = false;
    for ev in events {
        if include_countdown && let Some(msg) = lobby_event_to_message(ev) {
            out.push(msg);
            continue;
        }
        if let Some(msg) = member_switched_message(lobby, ev) {
            // 先广播转职事件，再刷新整份名册（快照为批处理后的最终状态）。
            out.push(msg);
            if !roster_emitted {
                out.push(members_updated_message(lobby));
                roster_emitted = true;
            }
            continue;
        }
        if is_roster_event(ev) && !roster_emitted {
            out.push(members_updated_message(lobby));
            roster_emitted = true;
        }
    }
}

/// 把一批大厅事件中与名册相关的事件转成广播消息：按事件顺序输出 `member_switched`，
/// 并在首个名册变化事件的位置输出**一条** `members_updated` 快照（批处理后的最终名册）。
pub fn roster_broadcasts(lobby: &Lobby, events: &[LobbyEvent]) -> Vec<ProtocolMessage> {
    let mut out = Vec::new();
    push_roster_broadcasts(&mut out, lobby, events, false);
    out
}

/// 等待大厅广播总入口：按事件顺序输出倒计时消息（`auto_start_*`，见 `lobby_countdown`）、
/// `member_switched` 与一条 `members_updated` 快照（放在首个名册变化事件处，保持“成员变化在前、
/// 倒计时取消/重排在后”的既有事件顺序口径）。
pub fn lobby_broadcasts(lobby: &Lobby, events: &[LobbyEvent]) -> Vec<ProtocolMessage> {
    let mut out = Vec::new();
    push_roster_broadcasts(&mut out, lobby, events, true);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lobby::{AiDifficulty, AutoStartCancelReason, PlayerKind, RoomConfig};
    use serde_json::json;

    fn lobby(auto_start: bool) -> Lobby {
        let config = RoomConfig {
            auto_start_on_ready: auto_start,
            ..Default::default()
        };
        Lobby::new(config, "room-1", "房主", Some("dev-host".into())).unwrap()
    }

    fn players_updated(msg: &ProtocolMessage) -> &MembersUpdated {
        match msg {
            ProtocolMessage::MembersUpdated(m) => m,
            other => panic!("期望 members_updated，得到 {other:?}"),
        }
    }

    #[test]
    fn ready_updates_roster_and_emits_members_updated_before_countdown() {
        let mut l = lobby(true);
        let (pid, _) = l.join_human("玩家二", Some("dev-2".into()), 0).unwrap();
        assert_eq!(pid, 2);

        let events = handle_ready(
            &mut l,
            &ReadyMessage {
                pid: 2,
                ready: true,
            },
            1000,
        )
        .unwrap();
        assert_eq!(
            events,
            vec![
                LobbyEvent::MembersUpdated,
                LobbyEvent::AutoStartCountdown {
                    seconds: 3,
                    start_at_ms: 4000
                }
            ]
        );
        let msgs = lobby_broadcasts(&l, &events);
        assert_eq!(msgs.len(), 2);
        let roster = players_updated(&msgs[0]);
        assert_eq!(roster.round_no, 0);
        assert!(!roster.series_locked);
        let p2 = roster.players.iter().find(|p| p.pid == 2).unwrap();
        assert!(p2.ready);
        assert!(p2.online);
        assert!(!p2.is_ai);
        assert!(matches!(
            &msgs[1],
            ProtocolMessage::AutoStartCountdown(c) if c.seconds == 3 && c.start_at_ms == 4000
        ));

        // 取消就绪：名册刷新为 ready=false，倒计时取消。
        let events = handle_ready(
            &mut l,
            &ReadyMessage {
                pid: 2,
                ready: false,
            },
            2000,
        )
        .unwrap();
        assert_eq!(
            events,
            vec![
                LobbyEvent::MembersUpdated,
                LobbyEvent::AutoStartCancelled {
                    reason: AutoStartCancelReason::RosterChanged
                }
            ]
        );
        let msgs = lobby_broadcasts(&l, &events);
        assert!(!players_updated(&msgs[0]).players[1].ready);
        assert!(matches!(
            &msgs[1],
            ProtocolMessage::AutoStartCancelled(c)
                if c.reason == AutoStartCancelReason::RosterChanged
        ));

        // 房主不参与 ready。
        let err = handle_ready(
            &mut l,
            &ReadyMessage {
                pid: HOST_PID,
                ready: true,
            },
            2100,
        )
        .unwrap_err();
        assert_eq!(err, LobbyError::HostCannotReady);
        assert_eq!(
            serde_json::to_value(&err).unwrap()["code"],
            "host_cannot_ready"
        );
        // 已掉线玩家不能 ready。
        l.player_disconnected(2, 2200).unwrap();
        assert_eq!(
            handle_ready(
                &mut l,
                &ReadyMessage {
                    pid: 2,
                    ready: true
                },
                2300
            )
            .unwrap_err(),
            LobbyError::PlayerNotOnline
        );
    }

    #[test]
    fn ai_add_batch_prechecks_atomically_and_broadcasts_roster() {
        let mut l = lobby(true);
        l.join_human("玩家二", Some("dev-2".into()), 0).unwrap();
        l.set_ready(2, true, 1000).unwrap(); // 倒计时到点 4000

        let out = handle_ai_add(
            &mut l,
            HOST_PID,
            &AiAdd {
                count: 2,
                difficulties: vec![AiDifficulty::Easy, AiDifficulty::Hard],
            },
            1500,
        )
        .unwrap();
        assert_eq!(out.added_pids.len(), 2);
        let easy = l
            .players
            .iter()
            .find(|p| p.pid == out.added_pids[0])
            .unwrap();
        assert_eq!(easy.name, "AI-easy-1");
        assert_eq!(easy.ai_difficulty, Some(AiDifficulty::Easy));
        assert!(easy.ready && easy.online);
        assert!(!easy.is_host);
        let hard = l
            .players
            .iter()
            .find(|p| p.pid == out.added_pids[1])
            .unwrap();
        assert_eq!(hard.name, "AI-hard-1");
        assert_eq!(hard.kind, PlayerKind::Ai);
        // 事件：一次 MembersUpdated + 一次倒计时取消（AI 名单变化）+ 按新名单重排倒计时。
        assert_eq!(
            out.events,
            vec![
                LobbyEvent::MembersUpdated,
                LobbyEvent::AutoStartCancelled {
                    reason: AutoStartCancelReason::AiRosterChanged
                },
                LobbyEvent::AutoStartCountdown {
                    seconds: 3,
                    start_at_ms: 4500
                }
            ]
        );
        let msgs = lobby_broadcasts(&l, &out.events);
        assert_eq!(msgs.len(), 3);
        let roster = players_updated(&msgs[0]);
        assert_eq!(roster.players.len(), 4);
        assert_eq!(
            roster
                .players
                .iter()
                .filter(|p| p.is_ai)
                .map(|p| (p.name.as_str(), p.ai_difficulty))
                .collect::<Vec<_>>(),
            vec![
                ("AI-easy-1", Some(AiDifficulty::Easy)),
                ("AI-hard-1", Some(AiDifficulty::Hard)),
            ]
        );
        assert!(matches!(msgs[1], ProtocolMessage::AutoStartCancelled(_)));
        assert!(matches!(msgs[2], ProtocolMessage::AutoStartCountdown(_)));

        // 非房主。
        let err = handle_ai_add(
            &mut l,
            2,
            &AiAdd {
                count: 1,
                difficulties: vec![AiDifficulty::Normal],
            },
            1600,
        )
        .unwrap_err();
        assert_eq!(err, LobbyError::NotHost);
        // count 不一致 / count=0。
        for bad in [
            AiAdd {
                count: 2,
                difficulties: vec![AiDifficulty::Normal],
            },
            AiAdd {
                count: 0,
                difficulties: vec![],
            },
        ] {
            let err = handle_ai_add(&mut l, HOST_PID, &bad, 1600).unwrap_err();
            assert!(
                matches!(err, LobbyError::InvalidConfig { ref detail } if detail == "ai_add_count_invalid")
            );
            assert_eq!(
                serde_json::to_value(&err).unwrap(),
                json!({"code": "invalid_config", "detail": "ai_add_count_invalid"})
            );
        }
        // 超 3 个 AI 上限：2 个在座 + 2 个新增 > 3 → ai_limit_reached，且不留下半成品。
        let before = l.players.len();
        let err = handle_ai_add(
            &mut l,
            HOST_PID,
            &AiAdd {
                count: 2,
                difficulties: vec![AiDifficulty::Normal, AiDifficulty::Easy],
            },
            1600,
        )
        .unwrap_err();
        assert_eq!(err, LobbyError::AiLimitReached);
        assert_eq!(l.players.len(), before);
        // 倒计时状态不变。
        assert_eq!(l.countdown.as_ref().unwrap().start_at_ms, 4500);

        // 关闭 AI 补位。
        let mut no_ai = lobby(false);
        no_ai.config.allow_ai_backfill = false;
        let err = handle_ai_add(
            &mut no_ai,
            HOST_PID,
            &AiAdd {
                count: 1,
                difficulties: vec![AiDifficulty::Easy],
            },
            1000,
        )
        .unwrap_err();
        assert_eq!(err, LobbyError::AiDisabledByHost);
        assert_eq!(no_ai.players.len(), 1);

        // 座位不足（max_players=2，房主 + 新增 2 个 AI = 3 > 2）：整体拒绝。
        let mut small = lobby(false);
        small.config.max_players = 2;
        let err = handle_ai_add(
            &mut small,
            HOST_PID,
            &AiAdd {
                count: 2,
                difficulties: vec![AiDifficulty::Easy, AiDifficulty::Easy],
            },
            1000,
        )
        .unwrap_err();
        assert_eq!(err, LobbyError::RoomFull);
        assert_eq!(small.players.len(), 1);

        // 对局中一律 not_in_lobby（阶段在房主/补位开关之后、count 校验之前检查）。
        let mut playing = lobby(false);
        playing
            .join_human("玩家二", Some("dev-2".into()), 0)
            .unwrap();
        playing.set_ready(2, true, 1000).unwrap();
        playing.start_manual(HOST_PID, 2000).unwrap();
        let err = handle_ai_add(
            &mut playing,
            HOST_PID,
            &AiAdd {
                count: 1,
                difficulties: vec![AiDifficulty::Easy],
            },
            3000,
        )
        .unwrap_err();
        assert_eq!(err, LobbyError::NotInLobby);
    }

    #[test]
    fn ai_add_batch_restores_withdrawn_ai_in_active_series() {
        let mut l = lobby(false);
        l.set_series_active(true);
        let first = handle_ai_add(
            &mut l,
            HOST_PID,
            &AiAdd {
                count: 1,
                difficulties: vec![AiDifficulty::Easy],
            },
            1000,
        )
        .unwrap();
        let pid = first.added_pids[0];
        let removed = handle_ai_remove(&mut l, HOST_PID, &AiRemove { pid }, 2000).unwrap();
        assert!(removed.contains(&LobbyEvent::MembersUpdated));
        assert!(l.players.iter().all(|p| p.pid != pid));
        assert_eq!(l.withdrawn_ai.len(), 1);

        // 系列赛进行中恢复同难度：复用原 pid、原名称、原序号，并移出 withdrawn 记录。
        let restored = handle_ai_add(
            &mut l,
            HOST_PID,
            &AiAdd {
                count: 1,
                difficulties: vec![AiDifficulty::Easy],
            },
            3000,
        )
        .unwrap();
        assert_eq!(restored.added_pids, vec![pid]);
        let slot = l.players.iter().find(|p| p.pid == pid).unwrap();
        assert_eq!(slot.name, "AI-easy-1");
        assert!(l.withdrawn_ai.is_empty());

        // 一次添加 2 个同难度：第 1 个新建序号 2，第 2 个新建序号 3。
        let more = handle_ai_add(
            &mut l,
            HOST_PID,
            &AiAdd {
                count: 2,
                difficulties: vec![AiDifficulty::Easy, AiDifficulty::Easy],
            },
            4000,
        )
        .unwrap();
        let names: Vec<_> = more
            .added_pids
            .iter()
            .map(|p| l.players.iter().find(|s| s.pid == *p).unwrap().name.clone())
            .collect();
        assert_eq!(names, vec!["AI-easy-2", "AI-easy-3"]);
    }

    #[test]
    fn ai_remove_and_change_difficulty_errors_and_new_pid() {
        let mut l = lobby(true);
        l.join_human("玩家二", Some("dev-2".into()), 0).unwrap();
        l.join_human("玩家三", Some("dev-3".into()), 0).unwrap();
        l.set_ready(2, true, 1000).unwrap();
        l.set_ready(3, true, 1000).unwrap(); // 倒计时到点 4000
        l.set_series_active(true);
        let added = handle_ai_add(
            &mut l,
            HOST_PID,
            &AiAdd {
                count: 1,
                difficulties: vec![AiDifficulty::Hard],
            },
            1100,
        )
        .unwrap();
        let ai_pid = added.added_pids[0];
        assert_eq!(l.countdown.as_ref().unwrap().start_at_ms, 4100);

        // 修改难度：旧 AI 标 withdrawn 保留记录，新 AI 新 pid、新难度、序号 1。
        let (new_pid, events) = handle_ai_change_difficulty(
            &mut l,
            HOST_PID,
            &AiChangeDifficulty {
                pid: ai_pid,
                new_difficulty: AiDifficulty::Normal,
            },
            1200,
        )
        .unwrap();
        assert_ne!(new_pid, ai_pid);
        assert!(l.players.iter().all(|p| p.pid != ai_pid));
        let slot = l.players.iter().find(|p| p.pid == new_pid).unwrap();
        assert_eq!(slot.name, "AI-normal-1");
        assert_eq!(slot.ai_difficulty, Some(AiDifficulty::Normal));
        assert_eq!(l.withdrawn_ai.len(), 1);
        assert_eq!(l.withdrawn_ai[0].pid, ai_pid);
        assert_eq!(l.withdrawn_ai[0].ai_difficulty, AiDifficulty::Hard);
        assert_eq!(
            events,
            vec![
                LobbyEvent::MembersUpdated,
                LobbyEvent::AutoStartCancelled {
                    reason: AutoStartCancelReason::AiRosterChanged
                },
                LobbyEvent::AutoStartCountdown {
                    seconds: 3,
                    start_at_ms: 4200
                }
            ]
        );
        let msgs = lobby_broadcasts(&l, &events);
        let roster = players_updated(&msgs[0]);
        assert!(roster.players.iter().any(|p| p.pid == new_pid && p.is_ai));
        assert!(roster.players.iter().all(|p| p.pid != ai_pid));

        // 错误：非房主、目标不是 AI（玩家二）、未知 pid。
        assert_eq!(
            handle_ai_change_difficulty(
                &mut l,
                2,
                &AiChangeDifficulty {
                    pid: new_pid,
                    new_difficulty: AiDifficulty::Easy
                },
                1300
            )
            .unwrap_err(),
            LobbyError::NotHost
        );
        assert_eq!(
            handle_ai_remove(&mut l, 2, &AiRemove { pid: new_pid }, 1300).unwrap_err(),
            LobbyError::NotHost
        );
        assert_eq!(
            handle_ai_remove(&mut l, HOST_PID, &AiRemove { pid: 2 }, 1300).unwrap_err(),
            LobbyError::NotAi
        );
        assert_eq!(
            handle_ai_change_difficulty(
                &mut l,
                HOST_PID,
                &AiChangeDifficulty {
                    pid: 99,
                    new_difficulty: AiDifficulty::Easy
                },
                1300
            )
            .unwrap_err(),
            LobbyError::NotAi
        );

        // 删除 AI：事件与广播一致，倒计时重排。
        let removed = handle_ai_remove(&mut l, HOST_PID, &AiRemove { pid: new_pid }, 1400).unwrap();
        assert!(removed.contains(&LobbyEvent::MembersUpdated));
        assert!(matches!(
            removed.last(),
            Some(LobbyEvent::AutoStartCountdown {
                start_at_ms: 4400,
                ..
            })
        ));
        let msgs = lobby_broadcasts(&l, &removed);
        assert_eq!(msgs.len(), 3);
        let roster = players_updated(&msgs[0]);
        assert!(roster.players.iter().all(|p| !p.is_ai));
        assert_eq!(roster.players.len(), 3);

        // 对局中：not_in_lobby（在房主校验之后）。
        l.start_manual(HOST_PID, 2000).unwrap();
        assert_eq!(
            handle_ai_remove(&mut l, HOST_PID, &AiRemove { pid: 1 }, 2100).unwrap_err(),
            LobbyError::NotInLobby
        );
        assert_eq!(
            handle_ai_change_difficulty(
                &mut l,
                HOST_PID,
                &AiChangeDifficulty {
                    pid: 1,
                    new_difficulty: AiDifficulty::Easy
                },
                2100
            )
            .unwrap_err(),
            LobbyError::NotInLobby
        );
    }

    #[test]
    fn spectator_switch_broadcasts_member_switched_then_roster_snapshot() {
        let mut l = lobby(false);
        l.join_human("玩家二", Some("dev-2".into()), 0).unwrap();
        let (sid, _) = l.join_spectator("观众甲", Some("dev-s".into()), 0).unwrap();
        l.round_no = 2; // 已打完 2 局，回到等待大厅
        l.set_ready(2, true, 1000).unwrap();
        l.series_locked = false;

        let (new_pid, events) = l.switch_spectator_to_player(sid, 1500).unwrap();
        assert_eq!(
            events,
            vec![
                LobbyEvent::MemberSwitched {
                    sid,
                    new_pid,
                    name: "观众甲".into()
                },
                LobbyEvent::MembersUpdated,
            ]
        );
        let msgs = roster_broadcasts(&l, &events);
        assert_eq!(msgs.len(), 2);
        assert_eq!(
            serde_json::to_value(&msgs[0]).unwrap(),
            json!({"type": "member_switched", "sid": sid, "new_pid": new_pid, "name": "观众甲", "at_round_no": 3})
        );
        let roster = players_updated(&msgs[1]);
        assert!(roster.spectators.is_empty());
        assert_eq!(roster.round_no, 2);
        let switched = roster.players.iter().find(|p| p.pid == new_pid).unwrap();
        assert_eq!(switched.name, "观众甲");
        assert!(!switched.ready, "转职后为未就绪，需玩家重新 ready");
        assert!(switched.online);
        assert!(!switched.is_ai);

        // 仅对 MemberSwitched 事件单独调用（不附 MembersUpdated）也输出 member_switched + 名册快照。
        let only = member_switched_message(
            &l,
            &LobbyEvent::MemberSwitched {
                sid: 9,
                new_pid: 8,
                name: "甲".into(),
            },
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&only).unwrap(),
            json!({"type": "member_switched", "sid": 9, "new_pid": 8, "name": "甲", "at_round_no": 3})
        );
        assert!(member_switched_message(&l, &LobbyEvent::MembersUpdated).is_none());
    }

    #[test]
    fn roster_events_collapse_to_single_snapshot_and_ignore_unrelated() {
        let mut l = lobby(false);
        l.join_human("玩家二", Some("dev-2".into()), 0).unwrap();

        // 空事件与无关事件不产生广播。
        assert!(roster_broadcasts(&l, &[]).is_empty());
        let unrelated = vec![LobbyEvent::AutoStartResumed { remaining_ms: 800 }];
        assert!(roster_broadcasts(&l, &unrelated).is_empty());
        // 总入口只映射倒计时消息。
        let msgs = lobby_broadcasts(&l, &unrelated);
        assert_eq!(msgs.len(), 1);
        assert_eq!(
            serde_json::to_value(&msgs[0]).unwrap(),
            json!({"type": "auto_start_resumed", "remaining_ms": 800})
        );

        // 多个名册类事件只输出一条 members_updated 快照，位置在首个名册事件处。
        let events = vec![
            LobbyEvent::MemberJoined {
                pid: 2,
                name: "玩家二".into(),
            },
            LobbyEvent::MembersUpdated,
            LobbyEvent::AutoStartPaused {
                reason: crate::lobby::AutoStartPauseReason::HostConfirmDialog,
                remaining_ms: 500,
            },
            LobbyEvent::MembersUpdated,
        ];
        let msgs = lobby_broadcasts(&l, &events);
        assert_eq!(msgs.len(), 2);
        let roster = players_updated(&msgs[0]);
        assert_eq!(roster.players.len(), 2);
        assert_eq!(roster.spectators.len(), 0);
        assert_eq!(
            serde_json::to_value(&msgs[1]).unwrap(),
            json!({"type": "auto_start_paused", "reason": "host_confirm_dialog", "remaining_ms": 500})
        );

        // 预留席位/掉线状态在快照中如实体现。
        l.join_human("玩家三", Some("dev-3".into()), 0).unwrap();
        l.player_disconnected(3, 500).unwrap();
        let snapshot = members_updated_message(&l);
        let roster = players_updated(&snapshot);
        let p3 = roster.players.iter().find(|p| p.pid == 3).unwrap();
        assert!(!p3.online);
        let v = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(v["type"], "members_updated");
        assert_eq!(v["round_no"], 0);
        assert_eq!(v["series_locked"], false);
        assert_eq!(
            serde_json::from_value::<ProtocolMessage>(v).unwrap(),
            snapshot
        );
    }
}
