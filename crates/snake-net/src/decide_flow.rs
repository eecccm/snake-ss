//! `decide` 掉线裁决投票上行接线与暂停/投票事件→线协议消息映射（纯离线，无网络 IO、无时钟）。
//!
//! 对应方案 R17 / R49 / R60–R62、§8.3、§10.1 (`decide` 行与 `error` 行)、§10.2：
//! - `decide { choice: "forfeit"|"keep_waiting", target_pid, vote_round }`（真人玩家→H，含已死亡真人；
//!   AI 不发，房主掉线不适用 `decide`）；投票人身份由连接层已认证的玩家席位确定，不写入消息体；
//! - 主机把 `decide` 交给 [`PauseCoordinator::decide`]（内部经 `VoteBoard` 校验轮次、投票窗口、
//!   投票权与重复投票），并把返回的 [`PauseEvent`] 转成可广播的线协议消息：
//!   `vote_start` / `vote_eligible_update` / `vote_result` / `paused` / `resumed`；
//! - 错误映射到方案 `error` 错误码：`already_voted`（同轮重复投票）、`vote_closed`（尚未进入投票/
//!   轮次不符/窗口已过/冷却已结束但未开新轮）、`vote_cooldown`（冷却期内对下一轮提前投票）、
//!   `forbidden`（非真人玩家连接、无投票权或目标为当前掉线等待者自身等 `not_eligible`）；
//! - 边界：不发送/加密消息、不执行 `player_forfeit`/`end` 结算、不维护 `paused.pending[]` 以外的
//!   对局状态、不推进计时（`PauseCoordinator::tick` 由调用方按 tick 驱动）。

use crate::messages::{DecideMessage, ErrorMessage, ProtocolMessage};
use crate::pause::{PauseCoordinator, PauseEvent};
use crate::vote::{VoteError, VoteEvent};

/// 非玩家连接或投票权不足（`not_eligible` / 观众、AI、未知连接）发送 `decide` 的错误码与文案。
pub const DECIDE_FORBIDDEN_CODE: &str = "forbidden";
/// 非玩家连接发送 `decide` 的可读说明。
pub const DECIDE_FORBIDDEN_MSG: &str = "仅真人玩家可参与掉线裁决投票";

/// `VoteEvent` → 线协议消息（`vote_start` / `vote_eligible_update` / `vote_result`）。
pub fn vote_event_to_message(event: &VoteEvent) -> ProtocolMessage {
    match event {
        VoteEvent::VoteStart(start) => ProtocolMessage::VoteStart(start.clone()),
        VoteEvent::VoteEligibleUpdate(update) => {
            ProtocolMessage::VoteEligibleUpdate(update.clone())
        }
        VoteEvent::VoteResult(result) => ProtocolMessage::VoteResult(result.clone()),
    }
}

/// `PauseEvent` → 线协议消息（投票三类事件 + `paused` / `resumed`）。
pub fn pause_event_to_message(event: &PauseEvent) -> ProtocolMessage {
    match event {
        PauseEvent::Vote(vote) => vote_event_to_message(vote),
        PauseEvent::Paused(paused) => ProtocolMessage::Paused(paused.clone()),
        PauseEvent::Resumed(resumed) => ProtocolMessage::Resumed(resumed.clone()),
    }
}

/// 按原顺序批量转换 `PauseEvent`。
pub fn pause_events_to_messages(events: &[PauseEvent]) -> Vec<ProtocolMessage> {
    events.iter().map(pause_event_to_message).collect()
}

/// 把 `VoteError` 映射为方案 `error { code, msg }`（`retry_after_ms` 不适用，恒为 `None`）。
pub fn vote_error_message(err: VoteError) -> ErrorMessage {
    let (code, msg) = match err {
        VoteError::NotPending | VoteError::VoteClosed => ("vote_closed", "投票已结束或尚未开始"),
        VoteError::AlreadyVoted => ("already_voted", "本轮已投过票"),
        VoteError::NotEligible => (DECIDE_FORBIDDEN_CODE, "当前玩家没有投票权"),
        VoteError::VoteCooldown => ("vote_cooldown", "投票冷却中，请稍候"),
    };
    ErrorMessage {
        code: code.to_owned(),
        msg: msg.to_owned(),
        retry_after_ms: None,
    }
}

/// 处理 `decide`：`voter_pid` 为发送方已认证的真人玩家席位（观众/未知连接传 `None`）。
///
/// 成功返回本次投票应广播的消息序列（判负导致事项关闭且无其他 pending 时末尾为 `resumed`；
/// 非关闭票或未触发任何广播时为空）；失败返回可直接回给发送方的 `error` 消息体。
pub fn handle_decide(
    pause: &mut PauseCoordinator,
    voter_pid: Option<u8>,
    msg: &DecideMessage,
    now_wall: u64,
    frame: u64,
) -> Result<Vec<ProtocolMessage>, ErrorMessage> {
    let Some(voter_pid) = voter_pid else {
        return Err(ErrorMessage {
            code: DECIDE_FORBIDDEN_CODE.to_owned(),
            msg: DECIDE_FORBIDDEN_MSG.to_owned(),
            retry_after_ms: None,
        });
    };
    let events = pause
        .decide(
            msg.target_pid,
            voter_pid,
            msg.vote_round,
            msg.choice,
            now_wall,
            frame,
        )
        .map_err(vote_error_message)?;
    Ok(pause_events_to_messages(&events))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::{PauseReason, Paused, PausedPending, Resumed};
    use crate::vote::{
        VoteBallot, VoteChoice, VoteEarlyCloseReason, VoteEligibleUpdate, VotePlayer,
        VoteRemovalReason, VoteResult, VoteStart,
    };

    fn humans(pids: &[u8]) -> Vec<VotePlayer> {
        pids.iter()
            .map(|pid| VotePlayer {
                pid: *pid,
                alive: true,
                is_human: true,
                online: true,
            })
            .collect()
    }

    fn types(messages: &[ProtocolMessage]) -> Vec<&'static str> {
        messages
            .iter()
            .map(|m| match m {
                ProtocolMessage::VoteStart(_) => "vote_start",
                ProtocolMessage::VoteEligibleUpdate(_) => "vote_eligible_update",
                ProtocolMessage::VoteResult(_) => "vote_result",
                ProtocolMessage::Paused(_) => "paused",
                ProtocolMessage::Resumed(_) => "resumed",
                ProtocolMessage::Error(_) => "error",
                _ => "other",
            })
            .collect()
    }

    fn msg(choice: VoteChoice, target_pid: u8, vote_round: u32) -> DecideMessage {
        DecideMessage {
            choice,
            target_pid,
            vote_round,
        }
    }

    #[test]
    fn pause_events_map_to_wire_messages_in_order() {
        let events = vec![
            PauseEvent::Vote(VoteEvent::VoteStart(VoteStart {
                target_pid: 2,
                vote_round: 1,
                eligible: vec![1, 3],
                eligible_count: 2,
                deadline_ms: 65_000,
                frame: 2,
                auto: false,
            })),
            PauseEvent::Vote(VoteEvent::VoteEligibleUpdate(VoteEligibleUpdate {
                target_pid: 2,
                vote_round: 1,
                eligible: vec![1],
                eligible_count: 1,
                votes_received: 0,
                removed_pid: 3,
                reason: VoteRemovalReason::VoterDisconnected,
                vote_deadline_ms: 65_000,
            })),
            PauseEvent::Vote(VoteEvent::VoteResult(VoteResult {
                target_pid: 2,
                vote_round: 1,
                votes: vec![VoteBallot {
                    voter_pid: 1,
                    alive: true,
                    choice: VoteChoice::Forfeit,
                    voted: true,
                }],
                eligible: vec![1],
                eligible_count: 1,
                removed_voters: vec![3],
                forfeit: true,
                timed_out: false,
                early_closed_reason: Some(VoteEarlyCloseReason::Majority),
                cooldown_until_ms: None,
            })),
            PauseEvent::Paused(Paused {
                reason: PauseReason::Disconnect,
                who: 2,
                deadline_ms: 46_000,
                frame: 1,
                pending: vec![PausedPending {
                    target_pid: 2,
                    deadline_ms: 46_000,
                    vote_round: 0,
                    vote_deadline_ms: None,
                    cooldown_until_ms: None,
                }],
            }),
            PauseEvent::Resumed(Resumed { frame: 9 }),
        ];
        let messages = pause_events_to_messages(&events);
        assert_eq!(
            types(&messages),
            vec![
                "vote_start",
                "vote_eligible_update",
                "vote_result",
                "paused",
                "resumed"
            ]
        );
        for (event, message) in events.iter().zip(messages.iter()) {
            assert_eq!(&pause_event_to_message(event), message);
            let v = serde_json::to_value(message).unwrap();
            let roundtrip: ProtocolMessage = serde_json::from_value(v).unwrap();
            assert_eq!(&roundtrip, message);
        }
        // 逐条校验 JSON 形状。
        assert_eq!(
            serde_json::to_value(&messages[0]).unwrap(),
            serde_json::json!({
                "type": "vote_start",
                "target_pid": 2,
                "vote_round": 1,
                "eligible": [1, 3],
                "eligible_count": 2,
                "deadline_ms": 65_000,
                "frame": 2,
                "auto": false
            })
        );
        assert_eq!(
            serde_json::to_value(&messages[1]).unwrap(),
            serde_json::json!({
                "type": "vote_eligible_update",
                "target_pid": 2,
                "vote_round": 1,
                "eligible": [1],
                "eligible_count": 1,
                "votes_received": 0,
                "removed_pid": 3,
                "reason": "voter_disconnected",
                "vote_deadline_ms": 65_000
            })
        );
        assert_eq!(
            serde_json::to_value(&messages[3]).unwrap()["type"],
            "paused"
        );
        assert_eq!(
            serde_json::to_value(&messages[4]).unwrap(),
            serde_json::json!({"type": "resumed", "frame": 9})
        );
    }

    #[test]
    fn handle_decide_forfeit_majority_closes_and_resumes() {
        let players = humans(&[1, 2, 3]);
        let mut pause = PauseCoordinator::new();
        pause.on_disconnect(2, 45_000, 0, 1);
        let tick = pause.tick(45_000, &players, 2);
        let broadcast = pause_events_to_messages(&tick.events);
        assert_eq!(types(&broadcast), vec!["vote_start", "paused"]);
        let v = serde_json::to_value(&broadcast[0]).unwrap();
        assert_eq!(v["target_pid"], 2);
        assert_eq!(v["vote_round"], 1);
        assert_eq!(v["eligible"], serde_json::json!([1, 3]));
        assert_eq!(v["deadline_ms"], 65_000);
        assert_eq!(v["auto"], false);

        // pid 1 投判负：1/2 未严格过半，本轮不提前结束、不广播。
        let first = handle_decide(
            &mut pause,
            Some(1),
            &msg(VoteChoice::Forfeit, 2, 1),
            46_000,
            3,
        )
        .unwrap();
        assert!(first.is_empty());

        // pid 3 投判负：2/2 严格过半 → vote_result(forfeit) + 无其他 pending → resumed。
        let out = handle_decide(
            &mut pause,
            Some(3),
            &msg(VoteChoice::Forfeit, 2, 1),
            47_000,
            4,
        )
        .unwrap();
        assert_eq!(types(&out), vec!["vote_result", "resumed"]);
        let result = serde_json::to_value(&out[0]).unwrap();
        assert_eq!(result["type"], "vote_result");
        assert_eq!(result["target_pid"], 2);
        assert_eq!(result["vote_round"], 1);
        assert_eq!(result["forfeit"], true);
        assert_eq!(result["timed_out"], false);
        assert_eq!(result["early_closed_reason"], "majority");
        assert_eq!(result["eligible"], serde_json::json!([1, 3]));
        assert_eq!(result["eligible_count"], 2);
        assert!(result.get("cooldown_until_ms").is_none());
        assert_eq!(
            result["votes"],
            serde_json::json!([
                {"voter_pid": 1, "alive": true, "choice": "forfeit", "voted": true},
                {"voter_pid": 3, "alive": true, "choice": "forfeit", "voted": true}
            ])
        );
        assert_eq!(
            serde_json::to_value(&out[1]).unwrap(),
            serde_json::json!({"type": "resumed", "frame": 4})
        );
        assert!(!pause.game_paused());
        // 广播消息可 JSON 往返回原样。
        for m in &out {
            let v = serde_json::to_value(m).unwrap();
            assert_eq!(&serde_json::from_value::<ProtocolMessage>(v).unwrap(), m);
        }
    }

    #[test]
    fn handle_decide_keep_waiting_all_voted_enters_cooldown_and_next_round() {
        let players = humans(&[1, 2, 3]);
        let mut pause = PauseCoordinator::new();
        pause.on_disconnect(2, 45_000, 0, 1);
        let _ = pause.tick(45_000, &players, 2);

        // 第一票“继续等待”：还有未投者，无广播。
        let first = handle_decide(
            &mut pause,
            Some(1),
            &msg(VoteChoice::KeepWaiting, 2, 1),
            46_000,
            3,
        )
        .unwrap();
        assert!(first.is_empty());

        // 全员投完 → vote_result(keep_waiting, all_voted, 冷却至 77_000) + paused 更新。
        let out = handle_decide(
            &mut pause,
            Some(3),
            &msg(VoteChoice::KeepWaiting, 2, 1),
            47_000,
            4,
        )
        .unwrap();
        assert_eq!(types(&out), vec!["vote_result", "paused"]);
        let result = serde_json::to_value(&out[0]).unwrap();
        assert_eq!(result["forfeit"], false);
        assert_eq!(result["timed_out"], false);
        assert_eq!(result["early_closed_reason"], "all_voted");
        assert_eq!(result["cooldown_until_ms"], 77_000);
        let paused = serde_json::to_value(&out[1]).unwrap();
        assert_eq!(paused["type"], "paused");
        assert_eq!(paused["who"], 2);
        assert_eq!(paused["pending"][0]["target_pid"], 2);
        assert_eq!(paused["pending"][0]["vote_round"], 1);
        assert_eq!(paused["pending"][0]["cooldown_until_ms"], 77_000);
        assert!(paused["pending"][0].get("vote_deadline_ms").is_none());
        assert!(pause.game_paused());

        // 冷却期满 tick → 自动开启第 2 轮（auto=true，截止 97_000）+ paused 更新。
        let tick = pause.tick(77_000, &players, 5);
        let broadcast = pause_events_to_messages(&tick.events);
        assert_eq!(types(&broadcast), vec!["vote_start", "paused"]);
        let v = serde_json::to_value(&broadcast[0]).unwrap();
        assert_eq!(v["vote_round"], 2);
        assert_eq!(v["auto"], true);
        assert_eq!(v["deadline_ms"], 97_000);
        let v = serde_json::to_value(&broadcast[1]).unwrap();
        assert_eq!(v["pending"][0]["vote_round"], 2);
        assert_eq!(v["pending"][0]["vote_deadline_ms"], 97_000);

        // 第 2 轮两人投判负 → vote_result(forfeit) + resumed(当前帧 6)。
        assert!(
            handle_decide(
                &mut pause,
                Some(1),
                &msg(VoteChoice::Forfeit, 2, 2),
                78_000,
                5
            )
            .unwrap()
            .is_empty()
        );
        let out = handle_decide(
            &mut pause,
            Some(3),
            &msg(VoteChoice::Forfeit, 2, 2),
            79_000,
            6,
        )
        .unwrap();
        assert_eq!(types(&out), vec!["vote_result", "resumed"]);
        assert_eq!(serde_json::to_value(&out[0]).unwrap()["forfeit"], true);
        assert_eq!(
            serde_json::to_value(&out[1]).unwrap(),
            serde_json::json!({"type": "resumed", "frame": 6})
        );
        assert!(!pause.game_paused());
    }

    #[test]
    fn handle_decide_errors_map_to_error_codes() {
        // 非玩家连接（观众/未知）→ forbidden。
        let mut pause = PauseCoordinator::new();
        let err =
            handle_decide(&mut pause, None, &msg(VoteChoice::Forfeit, 2, 1), 1_000, 1).unwrap_err();
        assert_eq!(err.code, "forbidden");
        assert!(err.retry_after_ms.is_none());
        assert_eq!(
            serde_json::to_value(ProtocolMessage::Error(err)).unwrap(),
            serde_json::json!({"type": "error", "code": "forbidden", "msg": "仅真人玩家可参与掉线裁决投票"})
        );

        // 没有任何掉线事项 → vote_closed。
        let players = humans(&[1, 2, 3]);
        let err = handle_decide(
            &mut pause,
            Some(1),
            &msg(VoteChoice::Forfeit, 2, 1),
            1_000,
            1,
        )
        .unwrap_err();
        assert_eq!(err.code, "vote_closed");

        // 掉线等待期（尚未进入投票轮）→ vote_closed。
        pause.on_disconnect(2, 45_000, 0, 1);
        let err = handle_decide(
            &mut pause,
            Some(1),
            &msg(VoteChoice::Forfeit, 2, 1),
            10_000,
            1,
        )
        .unwrap_err();
        assert_eq!(err.code, "vote_closed");

        // 进入第 1 轮（截止 65_000）。
        let _ = pause.tick(45_000, &players, 2);

        // 轮次不符 → vote_closed。
        let err = handle_decide(
            &mut pause,
            Some(1),
            &msg(VoteChoice::Forfeit, 2, 2),
            46_000,
            3,
        )
        .unwrap_err();
        assert_eq!(err.code, "vote_closed");

        // 掉线目标自己（不在 eligible）→ forbidden。
        let err = handle_decide(
            &mut pause,
            Some(2),
            &msg(VoteChoice::Forfeit, 2, 1),
            46_000,
            3,
        )
        .unwrap_err();
        assert_eq!(err.code, "forbidden");

        // 不在本房/无投票权 pid（AI 或未知）→ forbidden。
        let err = handle_decide(
            &mut pause,
            Some(9),
            &msg(VoteChoice::Forfeit, 2, 1),
            46_000,
            3,
        )
        .unwrap_err();
        assert_eq!(err.code, "forbidden");

        // 第 1 票判负（1/2，未过半）后重复投票 → already_voted。
        assert!(
            handle_decide(
                &mut pause,
                Some(1),
                &msg(VoteChoice::Forfeit, 2, 1),
                46_000,
                3
            )
            .unwrap()
            .is_empty()
        );
        let err = handle_decide(
            &mut pause,
            Some(1),
            &msg(VoteChoice::KeepWaiting, 2, 1),
            46_500,
            3,
        )
        .unwrap_err();
        assert_eq!(err.code, "already_voted");
        assert_eq!(
            serde_json::to_value(ProtocolMessage::Error(err)).unwrap(),
            serde_json::json!({"type": "error", "code": "already_voted", "msg": "本轮已投过票"})
        );

        // pid 3 投继续等待 → 全员投完（1 判负 vs 1 继续）→ 不判负，进入冷却至 77_000。
        let out = handle_decide(
            &mut pause,
            Some(3),
            &msg(VoteChoice::KeepWaiting, 2, 1),
            47_000,
            4,
        )
        .unwrap();
        assert_eq!(types(&out), vec!["vote_result", "paused"]);

        // 冷却期内对下一轮（round=2）提前投票 → vote_cooldown。
        let err = handle_decide(
            &mut pause,
            Some(1),
            &msg(VoteChoice::Forfeit, 2, 2),
            48_000,
            5,
        )
        .unwrap_err();
        assert_eq!(err.code, "vote_cooldown");
        assert_eq!(
            serde_json::to_value(ProtocolMessage::Error(err)).unwrap(),
            serde_json::json!({"type": "error", "code": "vote_cooldown", "msg": "投票冷却中，请稍候"})
        );

        // 冷却期内投更后面的轮次 → vote_closed（仅“即将开启的下一轮”回 vote_cooldown）。
        let err = handle_decide(
            &mut pause,
            Some(1),
            &msg(VoteChoice::Forfeit, 2, 3),
            48_000,
            5,
        )
        .unwrap_err();
        assert_eq!(err.code, "vote_closed");

        // 冷却已满但主机尚未 tick 开新轮 → 仍 vote_closed（需先 tick）。
        let err = handle_decide(
            &mut pause,
            Some(1),
            &msg(VoteChoice::Forfeit, 2, 2),
            77_000,
            5,
        )
        .unwrap_err();
        assert_eq!(err.code, "vote_closed");

        // 投票窗口到期后（未结算）→ vote_closed。
        let tick = pause.tick(77_000, &players, 6);
        assert_eq!(
            types(&pause_events_to_messages(&tick.events)),
            vec!["vote_start", "paused"]
        );
        let err = handle_decide(
            &mut pause,
            Some(1),
            &msg(VoteChoice::Forfeit, 2, 2),
            97_000,
            7,
        )
        .unwrap_err();
        assert_eq!(err.code, "vote_closed");
    }

    #[test]
    fn dead_players_and_dead_host_still_vote_but_ai_is_excluded() {
        // pid 1（房主，已死亡）、pid 3（已死亡真人）、pid 4（AI）与掉线目标 pid 2。
        let players = vec![
            VotePlayer {
                pid: 1,
                alive: false,
                is_human: true,
                online: true,
            },
            VotePlayer {
                pid: 2,
                alive: true,
                is_human: true,
                online: false,
            },
            VotePlayer {
                pid: 3,
                alive: false,
                is_human: true,
                online: true,
            },
            VotePlayer {
                pid: 4,
                alive: true,
                is_human: false,
                online: true,
            },
        ];
        let mut pause = PauseCoordinator::new();
        pause.on_disconnect(2, 45_000, 0, 1);
        let tick = pause.tick(45_000, &players, 2);
        let broadcast = pause_events_to_messages(&tick.events);
        assert_eq!(types(&broadcast), vec!["vote_start", "paused"]);
        let v = serde_json::to_value(&broadcast[0]).unwrap();
        // 死亡真人（含死亡房主）仍具投票权；AI 不计入 eligible 与分母。
        assert_eq!(v["eligible"], serde_json::json!([1, 3]));
        assert_eq!(v["eligible_count"], 2);

        // AI pid 4 发 decide（若连接层误将其识别为玩家）→ forbidden。
        let err = handle_decide(
            &mut pause,
            Some(4),
            &msg(VoteChoice::Forfeit, 2, 1),
            46_000,
            3,
        )
        .unwrap_err();
        assert_eq!(err.code, "forbidden");

        // 死亡房主 pid 1 投判负（1/2 未过半）→ 无广播；死亡玩家 pid 3 投判负 → 严格过半判负并恢复。
        assert!(
            handle_decide(
                &mut pause,
                Some(1),
                &msg(VoteChoice::Forfeit, 2, 1),
                46_000,
                3
            )
            .unwrap()
            .is_empty()
        );
        let out = handle_decide(
            &mut pause,
            Some(3),
            &msg(VoteChoice::Forfeit, 2, 1),
            47_000,
            4,
        )
        .unwrap();
        assert_eq!(types(&out), vec!["vote_result", "resumed"]);
        let result = serde_json::to_value(&out[0]).unwrap();
        assert_eq!(result["forfeit"], true);
        assert_eq!(result["eligible"], serde_json::json!([1, 3]));
        assert_eq!(
            result["votes"],
            serde_json::json!([
                {"voter_pid": 1, "alive": false, "choice": "forfeit", "voted": true},
                {"voter_pid": 3, "alive": false, "choice": "forfeit", "voted": true}
            ])
        );
    }

    #[test]
    fn deciding_one_of_two_pending_updates_paused_without_resuming() {
        let players = humans(&[1, 2, 3, 4]);
        let mut pause = PauseCoordinator::new();
        pause.on_disconnect(2, 45_000, 0, 1);
        pause.on_disconnect(4, 45_000, 0, 1);
        assert_eq!(pause.pending_targets(), vec![2, 4]);
        let tick = pause.tick(45_000, &players, 2);
        let broadcast = pause_events_to_messages(&tick.events);
        // 两个独立事项各开一轮投票（目标互为 pending，不进入对方 eligible），随后一条 multi_disconnect paused。
        let kinds = types(&broadcast);
        assert_eq!(kinds.iter().filter(|k| **k == "vote_start").count(), 2);
        assert_eq!(kinds.last(), Some(&"paused"));

        // 目标 2 被判负后事项 2 移除、仍剩目标 4 → 末尾是 paused 而非 resumed。
        assert!(
            handle_decide(
                &mut pause,
                Some(1),
                &msg(VoteChoice::Forfeit, 2, 1),
                46_000,
                3
            )
            .unwrap()
            .is_empty()
        );
        let out = handle_decide(
            &mut pause,
            Some(3),
            &msg(VoteChoice::Forfeit, 2, 1),
            47_000,
            4,
        )
        .unwrap();
        assert_eq!(types(&out), vec!["vote_result", "paused"]);
        let paused = serde_json::to_value(&out[1]).unwrap();
        assert_eq!(paused["reason"], "disconnect");
        assert_eq!(paused["who"], 4);
        assert_eq!(paused["pending"].as_array().unwrap().len(), 1);
        assert_eq!(paused["pending"][0]["target_pid"], 4);
        assert_eq!(paused["pending"][0]["vote_round"], 1);
        assert_eq!(paused["pending"][0]["vote_deadline_ms"], 65_000);
        assert!(pause.game_paused());
        assert_eq!(pause.pending_targets(), vec![4]);

        // 目标 4 的第 1 轮独立进行中：pid 1 投判负（1/2 未过半）→ 无广播。
        assert!(
            handle_decide(
                &mut pause,
                Some(1),
                &msg(VoteChoice::Forfeit, 4, 1),
                47_500,
                4
            )
            .unwrap()
            .is_empty()
        );
        // pid 3 投判负 → 目标 4 严格过半判负、pending 清空 → resumed(frame=5)。
        let out = handle_decide(
            &mut pause,
            Some(3),
            &msg(VoteChoice::Forfeit, 4, 1),
            48_000,
            5,
        )
        .unwrap();
        assert_eq!(types(&out), vec!["vote_result", "resumed"]);
        let result = serde_json::to_value(&out[0]).unwrap();
        assert_eq!(result["target_pid"], 4);
        assert_eq!(result["forfeit"], true);
        assert_eq!(result["early_closed_reason"], "majority");
        assert_eq!(
            serde_json::to_value(&out[1]).unwrap(),
            serde_json::json!({"type": "resumed", "frame": 5})
        );
        assert!(!pause.game_paused());
        assert!(pause.pending_targets().is_empty());

        // 事项已关闭后再投 → vote_closed。
        let err = handle_decide(
            &mut pause,
            Some(1),
            &msg(VoteChoice::Forfeit, 4, 1),
            48_500,
            5,
        )
        .unwrap_err();
        assert_eq!(err.code, "vote_closed");
    }
}
