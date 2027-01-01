//! 对局结算（`end`）与房间关闭（`room_closing`）离线规则（纯离线，无网络 IO / 无时钟）：
//! 根据终局时的在房名册、存活与得分、判负名单 `forfeited_by[]`、系列赛进度生成一致的
//! `EndMessage`，并给出 `room_closing` 构造规则。
//!
//! 对应方案 R35 / R47 / R63 / R110 / R125 / R126 / R127、§8.3、§9.2、§10.1、§10.2：
//! - 正常结束（`normal` / `time_up` / `board_full` / `last_player_remaining`）统一复用
//!   `snake_core::decide`：只把仍在房且未判负的玩家（含已死亡）作为输入；0 存活判平、
//!   唯一存活且房内无已死亡玩家直接胜（0 分也胜）、唯一存活且存在已死亡玩家时严格高于死亡
//!   最高分才胜（相等平局，低于则死亡最高分者胜/并列平局）、多人存活到 `time_up`/`board_full`
//!   时所有在房未判负玩家（存活+已死亡）一起比最高分；
//! - 判负类结束（`disconnect_forfeit` 房主掉线超时或掉线投票判负、`host_disbanded`、
//!   `voluntary_forfeit`）：判负者记负出局不算存活者，**其余仍存活且未判负玩家**按当前分数
//!   结算——最高分者胜、同分平局、此时已无存活玩家则平局；已死亡玩家分数保留在 `scores[]`
//!   但不参与这次存活者结算（R35、§9.2 判负类结算）；
//! - `aborted`：`outcome=aborted`、`winner=null`，不计胜负；
//! - `end.forfeited_by[]` 为累计判负名单（升序去重），可含主动退出者、掉线判负者、`host_disbanded`
//!   的房主；`end.scores[]`/`end.series_score[]` 均按 pid 升序（pid=1 在索引 0）；
//! - `room_closing`：仅房间真正销毁时发出（单局正常结束不发）；`closing_for_end` 仅对
//!   `host_disbanded`（`end` 后立即发）与 `aborted` 给出关闭消息；房主掉线超时的
//!   `end(disconnect_forfeit, forfeited_by=[1])` 由各端本地销毁，不发也不等 `room_closing`；
//!   等待大厅“结束房间”/房主掉线超时直接走 `RoomClosing::host_closed` / `host_lobby_timeout`。
//!
//! 边界：不计算系列赛积分/冠军（`series_*` 字段由 `SeriesLedger` 提供并原样写入），
//! 不写录像（`total_frames`/`chat_log_sha256` 由调用方注入），不改 `Lobby`/席位/票据，
//! 不发送消息、不执行计时器或重传；`end` 的组装与广播由调用方完成。

use crate::messages::{EndMessage, EndOutcome, EndReason, RoomClosing, SeriesStatus};
use snake_core::{Outcome, decide};

/// 一名在房玩家（含已死亡但在房者）的终局快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerResult {
    pub pid: u8,
    pub alive: bool,
    pub score: u32,
}

/// 结算输入：名册、得分、判负名单、系列赛进度与录像摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettleInput {
    pub match_id: String,
    pub round_no: u32,
    pub series_id: Option<String>,
    pub series_round_no: u32,
    /// 本局在房全部玩家（按 pid 升序、pid 从 1 连续到 N；含已死亡与已判负者）。
    pub players: Vec<PlayerResult>,
    /// 本局累计判负者 pid（调用方把 `ForfeitCoordinator::forfeited_by()` 传入；顺序不限，结算时升序去重）。
    pub forfeited_by: Vec<u8>,
    pub series_complete: bool,
    pub series_status: SeriesStatus,
    pub series_aborted_reason: Option<String>,
    pub series_winner: Option<u8>,
    pub series_score: Vec<u32>,
    pub withdrawn: Vec<u8>,
    pub total_frames: u64,
    pub chat_log_sha256: String,
}

impl SettleInput {
    /// 便捷构造：`first_to_n` 等非本局结算字段取默认（非系列赛/独立对局）。
    pub fn standalone(
        match_id: impl Into<String>,
        round_no: u32,
        players: Vec<PlayerResult>,
        total_frames: u64,
        chat_log_sha256: impl Into<String>,
    ) -> Self {
        Self {
            match_id: match_id.into(),
            round_no,
            series_id: None,
            series_round_no: 0,
            players,
            forfeited_by: Vec::new(),
            series_complete: false,
            series_status: SeriesStatus::Active,
            series_aborted_reason: None,
            series_winner: None,
            series_score: Vec::new(),
            withdrawn: Vec::new(),
            total_frames,
            chat_log_sha256: chat_log_sha256.into(),
        }
    }
}

/// 结算输入不合法时的错误（`code()` 为离线错误码口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleError {
    /// 名册为空。
    EmptyRoster,
    /// pid 重复。
    DuplicatePid(u8),
    /// 名册未按 pid 从 1 连续升序排列（不允许跳号、乱序或 0 号）。
    NonContiguousPids,
    /// `forfeited_by[]` 含不在本局名册内的 pid。
    UnknownForfeitedPid(u8),
}

impl SettleError {
    pub const fn code(self) -> &'static str {
        match self {
            SettleError::EmptyRoster => "empty_roster",
            SettleError::DuplicatePid(_) => "duplicate_pid",
            SettleError::NonContiguousPids => "non_contiguous_pids",
            SettleError::UnknownForfeitedPid(_) => "unknown_forfeited_pid",
        }
    }
}

/// 按 `reason` 结算本局并生成 `end` 消息体。
pub fn settle_match(input: &SettleInput, reason: EndReason) -> Result<EndMessage, SettleError> {
    validate(input)?;
    let roster: Vec<(u8, &PlayerResult)> = input.players.iter().map(|p| (p.pid, p)).collect();
    let forfeited = normalized_forfeited(input, &roster)?;

    let (outcome, winner) = match reason {
        EndReason::Aborted => (EndOutcome::Aborted, None),
        EndReason::Normal
        | EndReason::TimeUp
        | EndReason::BoardFull
        | EndReason::LastPlayerRemaining => judge_by_decide(&input.players, &forfeited),
        EndReason::DisconnectForfeit | EndReason::VoluntaryForfeit | EndReason::HostDisbanded => {
            judge_remaining_alive(&input.players, &forfeited)
        }
    };

    Ok(EndMessage {
        match_id: input.match_id.clone(),
        round_no: input.round_no,
        series_id: input.series_id.clone(),
        series_round_no: input.series_round_no,
        outcome,
        winner,
        scores: input.players.iter().map(|p| p.score).collect(),
        reason,
        forfeited_by: forfeited,
        series_complete: input.series_complete,
        series_status: input.series_status,
        series_aborted_reason: input.series_aborted_reason.clone(),
        series_winner: input.series_winner,
        series_score: input.series_score.clone(),
        withdrawn: input.withdrawn.clone(),
        total_frames: input.total_frames,
        chat_log_sha256: input.chat_log_sha256.clone(),
    })
}

/// 房间销毁时是否伴随 `room_closing` 及对应原因：
/// - `reason=host_disbanded` → `Some(RoomClosingReason::HostDisbanded)`（`end` 之后立即广播）；
/// - `reason=aborted` → `Some(RoomClosingReason::Aborted)`；
/// - 其余结束原因（含 `disconnect_forfeit`：可能是投票判负不销毁房间，也可能是房主掉线
///   超时由各端本地销毁且不发 `room_closing`）→ `None`，由调用方按场景选择
///   `RoomClosing::host_*` 构造。
pub fn closing_for_end_end_reason(reason: EndReason) -> Option<crate::messages::RoomClosingReason> {
    use crate::messages::RoomClosingReason;
    match reason {
        EndReason::HostDisbanded => Some(RoomClosingReason::HostDisbanded),
        EndReason::Aborted => Some(RoomClosingReason::Aborted),
        _ => None,
    }
}

/// `closing_for_end_end_reason` 对应的现成 `room_closing` 消息（无需关闭时返回 `None`）。
pub fn closing_for_end(
    reason: EndReason,
    room_id: impl Into<String>,
    nonce: impl Into<String>,
) -> Option<RoomClosing> {
    let closing_reason = closing_for_end_end_reason(reason)?;
    Some(RoomClosing::new(closing_reason, room_id, nonce))
}

fn validate(input: &SettleInput) -> Result<(), SettleError> {
    if input.players.is_empty() {
        return Err(SettleError::EmptyRoster);
    }
    for (i, p) in input.players.iter().enumerate() {
        if let Some(prev) = input.players.get(i.wrapping_sub(1)).filter(|_| i > 0)
            && prev.pid == p.pid
        {
            return Err(SettleError::DuplicatePid(p.pid));
        }
        if p.pid == 0 || usize::from(p.pid) != i + 1 {
            return Err(SettleError::NonContiguousPids);
        }
    }
    Ok(())
}

fn normalized_forfeited(
    input: &SettleInput,
    roster: &[(u8, &PlayerResult)],
) -> Result<Vec<u8>, SettleError> {
    let mut set = std::collections::BTreeSet::new();
    for &pid in &input.forfeited_by {
        if !roster.iter().any(|(p, _)| *p == pid) {
            return Err(SettleError::UnknownForfeitedPid(pid));
        }
        set.insert(pid);
    }
    Ok(set.into_iter().collect())
}

/// 正常结束：对仍在房且未判负的玩家（含已死亡）统一调用 `snake_core::decide`。
fn judge_by_decide(players: &[PlayerResult], forfeited: &[u8]) -> (EndOutcome, Option<u8>) {
    let in_room: Vec<&PlayerResult> = players
        .iter()
        .filter(|p| !forfeited.contains(&p.pid))
        .collect();
    let view: Vec<(bool, u32)> = in_room.iter().map(|p| (p.alive, p.score)).collect();
    match decide(&view) {
        Outcome::Win(idx) => match usize::from(idx).checked_sub(1).and_then(|i| in_room.get(i)) {
            Some(p) => (EndOutcome::Win, Some(p.pid)),
            None => (EndOutcome::Draw, None),
        },
        Outcome::Draw => (EndOutcome::Draw, None),
        Outcome::Aborted => (EndOutcome::Aborted, None),
    }
}

/// 判负类结束：只在其余仍存活且未判负玩家中比最高分，最高分唯一者胜、同分或无人存活平局。
fn judge_remaining_alive(players: &[PlayerResult], forfeited: &[u8]) -> (EndOutcome, Option<u8>) {
    let alive: Vec<&PlayerResult> = players
        .iter()
        .filter(|p| p.alive && !forfeited.contains(&p.pid))
        .collect();
    let Some(top) = alive.iter().map(|p| p.score).max() else {
        return (EndOutcome::Draw, None);
    };
    let winners: Vec<u8> = alive
        .iter()
        .filter(|p| p.score == top)
        .map(|p| p.pid)
        .collect();
    if winners.len() == 1 {
        (EndOutcome::Win, Some(winners[0]))
    } else {
        (EndOutcome::Draw, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::RoomClosingReason;

    fn p(pid: u8, alive: bool, score: u32) -> PlayerResult {
        PlayerResult { pid, alive, score }
    }

    fn input_with(players: Vec<PlayerResult>, forfeited_by: Vec<u8>) -> SettleInput {
        let mut input = SettleInput::standalone("m-1", 1, players, 120, "ab".repeat(32));
        input.forfeited_by = forfeited_by;
        input
    }

    #[test]
    fn natural_end_uses_unified_decide_over_in_room_players() {
        // 2 人房 P2 主动退出，无已死亡在房玩家：P1 直接胜（0 分也胜），score 原样保留。
        let input = input_with(vec![p(1, true, 0), p(2, true, 8)], vec![2]);
        let end = settle_match(&input, EndReason::LastPlayerRemaining).unwrap();
        assert_eq!(end.outcome, EndOutcome::Win);
        assert_eq!(end.winner, Some(1));
        assert_eq!(end.reason, EndReason::LastPlayerRemaining);
        assert_eq!(end.forfeited_by, vec![2]);
        assert_eq!(end.scores, vec![0, 8]);
        assert_eq!(end.total_frames, 120);
        assert_eq!(end.chat_log_sha256, "ab".repeat(32));
        assert!(end.series_id.is_none());
        assert!(end.series_winner.is_none());

        // 3 人房 P3 退出，在房 P2 已死亡 5 分、P1 存活 3 分 → 死亡最高分 P2 胜。
        let input = input_with(vec![p(1, true, 3), p(2, false, 5), p(3, false, 0)], vec![3]);
        let end = settle_match(&input, EndReason::LastPlayerRemaining).unwrap();
        assert_eq!(end.winner, Some(2));
        // P1 与 P2 同分 → 平局。
        let input = input_with(vec![p(1, true, 5), p(2, false, 5), p(3, true, 0)], vec![3]);
        let end = settle_match(&input, EndReason::Normal).unwrap();
        assert_eq!(end.outcome, EndOutcome::Draw);
        assert_eq!(end.winner, None);
    }

    #[test]
    fn time_up_multi_alive_compares_all_in_room_including_dead() {
        let input = input_with(vec![p(1, true, 3), p(2, true, 5), p(3, false, 6)], vec![]);
        let end = settle_match(&input, EndReason::TimeUp).unwrap();
        assert_eq!(end.outcome, EndOutcome::Win);
        assert_eq!(end.winner, Some(3));
        assert_eq!(end.reason, EndReason::TimeUp);

        // 并列最高 → 平局。
        let input = input_with(vec![p(1, true, 4), p(2, true, 4)], vec![]);
        let end = settle_match(&input, EndReason::BoardFull).unwrap();
        assert_eq!(end.outcome, EndOutcome::Draw);
        assert_eq!(end.winner, None);
        // 同 tick 全灭：normal 判平。
        let input = input_with(vec![p(1, false, 2), p(2, false, 2)], vec![]);
        let end = settle_match(&input, EndReason::Normal).unwrap();
        assert_eq!(end.outcome, EndOutcome::Draw);
        assert_eq!(end.winner, None);
    }

    #[test]
    fn disconnect_forfeit_scores_remaining_alive_and_keeps_scores() {
        // P2 掉线被投票判负；P1 存活 4 分、P3 已死亡 9 分：已死亡者不参与存活者结算 → P1 胜。
        let input = input_with(vec![p(1, true, 4), p(2, true, 7), p(3, false, 9)], vec![2]);
        let end = settle_match(&input, EndReason::DisconnectForfeit).unwrap();
        assert_eq!(end.outcome, EndOutcome::Win);
        assert_eq!(end.winner, Some(1));
        assert_eq!(end.forfeited_by, vec![2]);
        assert_eq!(end.scores, vec![4, 7, 9]);
        assert_eq!(end.reason, EndReason::DisconnectForfeit);

        // 其余存活玩家同分 → 平局；判负者分数高也不胜。
        let input = input_with(vec![p(1, true, 5), p(2, true, 99), p(3, true, 5)], vec![2]);
        let end = settle_match(&input, EndReason::DisconnectForfeit).unwrap();
        assert_eq!(end.outcome, EndOutcome::Draw);
        assert_eq!(end.winner, None);

        // 无剩余存活玩家 → 平局。
        let input = input_with(vec![p(1, false, 3), p(2, true, 7)], vec![2]);
        let end = settle_match(&input, EndReason::DisconnectForfeit).unwrap();
        assert_eq!(end.outcome, EndOutcome::Draw);
        assert_eq!(end.winner, None);
    }

    #[test]
    fn host_disbanded_passes_series_fields_and_scores_remaining_alive() {
        let mut input = input_with(vec![p(1, true, 2), p(2, true, 6), p(3, true, 6)], vec![1]);
        input.match_id = "m-9".into();
        input.round_no = 3;
        input.series_id = Some("s-1".into());
        input.series_round_no = 3;
        input.series_complete = false;
        input.series_status = SeriesStatus::Aborted;
        input.series_aborted_reason = Some("host_disbanded".into());
        input.series_winner = None;
        input.series_score = vec![0, 6, 6];
        input.withdrawn = vec![4];
        let end = settle_match(&input, EndReason::HostDisbanded).unwrap();
        assert_eq!(end.outcome, EndOutcome::Draw);
        assert_eq!(end.winner, None);
        assert_eq!(end.forfeited_by, vec![1]);
        assert_eq!(end.series_id.as_deref(), Some("s-1"));
        assert_eq!(end.series_round_no, 3);
        assert!(!end.series_complete);
        assert_eq!(end.series_status, SeriesStatus::Aborted);
        assert_eq!(end.series_aborted_reason.as_deref(), Some("host_disbanded"));
        assert_eq!(end.series_winner, None);
        assert_eq!(end.series_score, vec![0, 6, 6]);
        assert_eq!(end.withdrawn, vec![4]);
    }

    #[test]
    fn aborted_has_no_winner_and_forfeited_is_normalized() {
        let input = input_with(vec![p(1, true, 3), p(2, false, 1)], vec![2, 2]);
        let end = settle_match(&input, EndReason::Aborted).unwrap();
        assert_eq!(end.outcome, EndOutcome::Aborted);
        assert_eq!(end.winner, None);
        assert_eq!(end.forfeited_by, vec![2]);

        let input_unsorted = input_with(
            vec![p(1, true, 3), p(2, true, 1), p(3, true, 0)],
            vec![3, 1, 3],
        );
        let end = settle_match(&input_unsorted, EndReason::Normal).unwrap();
        assert_eq!(end.forfeited_by, vec![1, 3]);
    }

    #[test]
    fn invalid_inputs_are_rejected_with_codes() {
        assert_eq!(
            settle_match(&input_with(vec![], vec![]), EndReason::Normal),
            Err(SettleError::EmptyRoster)
        );
        assert_eq!(SettleError::EmptyRoster.code(), "empty_roster");

        let dup = input_with(vec![p(1, true, 0), p(1, false, 0)], vec![]);
        assert_eq!(
            settle_match(&dup, EndReason::Normal),
            Err(SettleError::DuplicatePid(1))
        );
        assert_eq!(SettleError::DuplicatePid(1).code(), "duplicate_pid");

        let gap = input_with(vec![p(1, true, 0), p(3, true, 0)], vec![]);
        assert_eq!(
            settle_match(&gap, EndReason::Normal),
            Err(SettleError::NonContiguousPids)
        );
        let zero = input_with(vec![p(0, true, 0)], vec![]);
        assert_eq!(
            settle_match(&zero, EndReason::TimeUp),
            Err(SettleError::NonContiguousPids)
        );
        assert_eq!(SettleError::NonContiguousPids.code(), "non_contiguous_pids");

        let bad = input_with(vec![p(1, true, 0), p(2, true, 0)], vec![5]);
        assert_eq!(
            settle_match(&bad, EndReason::Normal),
            Err(SettleError::UnknownForfeitedPid(5))
        );
        assert_eq!(
            SettleError::UnknownForfeitedPid(5).code(),
            "unknown_forfeited_pid"
        );
    }

    #[test]
    fn closing_messages_follow_end_reason() {
        assert_eq!(
            closing_for_end_end_reason(EndReason::HostDisbanded),
            Some(RoomClosingReason::HostDisbanded)
        );
        assert_eq!(
            closing_for_end_end_reason(EndReason::Aborted),
            Some(RoomClosingReason::Aborted)
        );
        for r in [
            EndReason::Normal,
            EndReason::TimeUp,
            EndReason::BoardFull,
            EndReason::DisconnectForfeit,
            EndReason::VoluntaryForfeit,
            EndReason::LastPlayerRemaining,
        ] {
            assert_eq!(closing_for_end_end_reason(r), None);
        }

        let closing = closing_for_end(EndReason::HostDisbanded, "ROOM01", "n-1").unwrap();
        assert_eq!(closing, RoomClosing::host_disbanded("ROOM01", "n-1"));
        assert_eq!(closing_for_end(EndReason::Normal, "ROOM01", "n-1"), None);
        assert_eq!(
            RoomClosing::host_closed("ROOM01", "n-1").reason,
            RoomClosingReason::HostClosed
        );
        assert_eq!(
            RoomClosing::host_disconnect_forfeit("ROOM01", "n-1").reason,
            RoomClosingReason::HostDisconnectForfeit
        );
        assert_eq!(
            RoomClosing::host_lobby_timeout("ROOM01", "n-1").reason,
            RoomClosingReason::HostLobbyTimeout
        );
    }
}
