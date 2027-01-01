//! 系列赛唯一有冠军资格玩家选择流程离线协调器
//! （`series_last_choice_req` / `series_last_choice` / `series_last_choice_result` / `series_finished`）；
//! 纯离线、无网络 IO、无时钟：所有时间由调用方传入 `now_ms`。
//!
//! 对应方案 R79 / R191、v5.1 Q4、v5.2 Q4 C / Q5 A、v5.3 Q7 B、v5.4 Q1 A、v6.3 Q7 A、§6.1、§10.1、§10.2：
//! - 触发：等待大厅（`room_phase=lobby`）且系列赛进行中、已打≥1 局、只剩 1 名有冠军资格真人
//!   （`SeriesLedger::last_choice_prompt()` 为 `Some(pid)`；唯一有资格者为 AI 时账本已自行结算，
//!   返回 `None`，调用方用 [`series_finished_message`] 生成 `series_finished` 广播）；
//! - 请求：`series_last_choice_req { series_id, target_pid, options:["finish_now","continue"],
//!   deadline_ms: now_ms + 30000 }`，由 `request` 仅发给该玩家；已存在同目标进行中弹窗时重复调用
//!   不重置截止时间；
//! - 答复：`series_last_choice { series_id, choice }` 仅该唯一有资格者有效：
//!   - `finish_now` → 账本记 `termination_reason=finish_now`、`series_winner=pid`，广播
//!     `series_finished { series_id, series_status:"completed", series_complete:true, series_winner:pid }`，
//!     系列赛结束（`series_locked_after=false`，解锁席位）；
//!   - `continue` → 系列赛保持 active、`series_locked=true`，广播 `series_last_choice_result`
//!     （`series_id, target_pid, choice`），之后每局结算/每次回到等待大厅若仍只剩其 1 名有资格者，
//!     调用方再次 `request` 会以新 30 秒截止时间再次弹窗（Q5 A）；
//! - 超时（`tick` 或 `on_last_choice` 处理到期）：`now_ms >= deadline_ms` 自动按 `finish_now` 处理并广播
//!   `series_finished`，写事件 `series_last_choice_timeout { auto:"finish_now", target_is_host }`；
//!   **唯一有资格者为非房主且掉线时同样按 30 秒超时自动夺冠（v5.4 Q1 A）**；超时后到达的
//!   `series_last_choice` 返回 `vote_closed`（同时按超时自动夺冠处理，仅结算一次）；
//! - 唯一例外（v5.3 Q7 B）：唯一有资格者正是**掉线房主**时不弹窗、不启动也不执行 30 秒自动夺冠
//!   （暂停/取消弹窗，`paused_for_host=true`），等房主重连后再次 `request` 重新计时；房主掉线
//!   超时优先，由调用方按房主掉线规则结算；
//! - 错误码：非唯一有冠军资格玩家 `forbidden`；请求未开放/已关闭/已超时 `vote_closed`；
//!   非等待大厅 `not_in_lobby`；
//! - 事件（写入赛事事件流）：`series_last_choice_request`、`series_last_choice`、
//!   `series_last_choice_result`、`series_last_choice_timeout`、`series_finished`。
//!
//! 边界：不发送/加密消息、不管理房间计时器、不改 `Lobby` 的 `series_locked`/`series_active`/
//! 席位状态（只给 `series_locked_after` 建议值）、不推进单局结算、不写系列赛摘要独立字段
//! （摘要只体现为 `termination_reason=finish_now` 与 `series_winner`）。

use crate::lobby::{HOST_PID, Lobby, RoomPhase};
use crate::messages::SeriesStatus;
use crate::messages::{
    ProtocolMessage, SeriesFinished, SeriesLastChoiceMessage, SeriesLastChoiceReq,
    SeriesLastChoiceResult,
};
use crate::series::{LastChoice, SeriesLedger};
use serde::{Deserialize, Serialize};

/// 选择弹窗等待时长：`deadline_ms = now_ms + 30_000`。
pub const LAST_CHOICE_TIMEOUT_MS: u64 = 30_000;

/// `series_last_choice_req.options` 的固定顺序。
pub const LAST_CHOICE_OPTIONS: [LastChoice; 2] = [LastChoice::FinishNow, LastChoice::Continue];

/// 超时自动处理方式（仅 `finish_now`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LastChoiceAuto {
    FinishNow,
}

/// 系列赛选择流程的拒绝原因（`code()` 为线协议错误码）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesChoiceError {
    /// 非唯一有冠军资格玩家。
    Forbidden,
    /// 请求未开放、已关闭或已超时（超时后到达按超时自动夺冠处理）。
    VoteClosed,
    /// 当前不在等待大厅阶段。
    NotInLobby,
}

impl SeriesChoiceError {
    pub const fn code(self) -> &'static str {
        match self {
            SeriesChoiceError::Forbidden => "forbidden",
            SeriesChoiceError::VoteClosed => "vote_closed",
            SeriesChoiceError::NotInLobby => "not_in_lobby",
        }
    }
}

impl From<SeriesChoiceError> for &'static str {
    fn from(e: SeriesChoiceError) -> Self {
        e.code()
    }
}

/// 写入赛事事件流的系列赛选择事件（序列化带 `type` 标签）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SeriesChoiceEvent {
    /// 主机向唯一有资格者发出 `series_last_choice_req`。
    SeriesLastChoiceRequest {
        series_id: String,
        target_pid: u8,
        deadline_ms: u64,
    },
    /// 唯一有资格者提交的选择。
    SeriesLastChoice {
        series_id: String,
        pid: u8,
        choice: LastChoice,
    },
    /// 选择 `continue` 后的广播结果。
    SeriesLastChoiceResult {
        series_id: String,
        target_pid: u8,
        choice: LastChoice,
    },
    /// 30 秒超时自动按 `finish_now` 处理（掉线房主不触发）。
    SeriesLastChoiceTimeout {
        auto: LastChoiceAuto,
        target_is_host: bool,
    },
    /// 系列赛结束广播 `series_finished`。
    SeriesFinished {
        series_id: String,
        series_status: SeriesStatus,
        series_complete: bool,
        series_winner: Option<u8>,
    },
}

/// 进行中的选择请求（已发出的 30 秒弹窗）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingChoice {
    pub series_id: String,
    pub target_pid: u8,
    /// 到期时刻（`now_ms >= deadline_ms` 即超时）。
    pub deadline_ms: u64,
}

impl PendingChoice {
    /// 目标是否正是房主（掉线房主例外口径用）。
    pub fn target_is_host(&self) -> bool {
        self.target_pid == HOST_PID
    }
}

/// 一次答复/超时/拒绝的完整处置结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceResolution {
    /// 需要广播的消息（按顺序：`series_last_choice_result` 或 `series_finished`）。
    pub broadcasts: Vec<ProtocolMessage>,
    /// 回给请求者的错误码（成功为 `None`；超时场景会同时给出 `vote_closed` 与超时广播）。
    pub error: Option<SeriesChoiceError>,
    /// 写入赛事事件流的记录（按顺序）。
    pub events: Vec<SeriesChoiceEvent>,
    /// 是否由 30 秒超时自动 `finish_now` 结算。
    pub timed_out: bool,
    /// 处理后系列赛是否已结束（账本 `series_status != active`）。
    pub series_finished: bool,
    /// 建议调用方设置的 `Lobby::series_locked`：系列赛仍 active 且具竞技性时为 `true`，已结束为 `false`。
    pub series_locked_after: bool,
}

impl ChoiceResolution {
    fn rejected(error: SeriesChoiceError, ledger: &SeriesLedger) -> Self {
        Self {
            broadcasts: Vec::new(),
            error: Some(error),
            events: Vec::new(),
            timed_out: false,
            series_finished: ledger.status() != SeriesStatus::Active,
            series_locked_after: series_locked_for(ledger),
        }
    }

    fn unchanged(ledger: &SeriesLedger) -> Self {
        Self {
            broadcasts: Vec::new(),
            error: None,
            events: Vec::new(),
            timed_out: false,
            series_finished: ledger.status() != SeriesStatus::Active,
            series_locked_after: series_locked_for(ledger),
        }
    }
}

fn series_locked_for(ledger: &SeriesLedger) -> bool {
    ledger.status() == SeriesStatus::Active && ledger.config().is_competitive()
}

fn player_online(lobby: &Lobby, pid: u8) -> bool {
    lobby
        .players
        .iter()
        .find(|p| p.pid == pid)
        .is_some_and(|p| p.online)
}

fn is_unique_qualified(ledger: &SeriesLedger, pid: u8) -> bool {
    ledger.status() == SeriesStatus::Active
        && ledger.config().is_competitive()
        && ledger.qualified_pids() == vec![pid]
}

fn was_finish_now_winner(ledger: &SeriesLedger, pid: u8) -> bool {
    ledger.status() == SeriesStatus::Completed
        && ledger.series_winner() == Some(pid)
        && ledger.termination_reason() == Some(crate::series::SeriesTerminationReason::FinishNow)
}

/// 由账本当前状态生成 `series_finished` 广播：仅系列赛正常结束（`completed`）时返回 `Some`，
/// 中止（`aborted`）或仍在进行返回 `None`。唯一有资格者为 AI 时账本已自行结算，调用方据此广播。
pub fn series_finished_message(ledger: &SeriesLedger) -> Option<SeriesFinished> {
    if ledger.status() != SeriesStatus::Completed {
        return None;
    }
    Some(SeriesFinished {
        series_id: ledger.series_id().to_string(),
        series_status: SeriesStatus::Completed,
        series_complete: true,
        series_winner: ledger.series_winner(),
    })
}

fn finished_event(msg: &SeriesFinished) -> SeriesChoiceEvent {
    SeriesChoiceEvent::SeriesFinished {
        series_id: msg.series_id.clone(),
        series_status: msg.series_status,
        series_complete: msg.series_complete,
        series_winner: msg.series_winner,
    }
}

/// 把 `series_last_choice_req` 转成对应的赛事事件记录。
pub fn request_event(req: &SeriesLastChoiceReq) -> SeriesChoiceEvent {
    SeriesChoiceEvent::SeriesLastChoiceRequest {
        series_id: req.series_id.clone(),
        target_pid: req.target_pid,
        deadline_ms: req.deadline_ms,
    }
}

/// 系列赛唯一有资格者选择门（保存当前进行中的 30 秒弹窗与掉线房主暂停态）。
#[derive(Debug, Clone, Default)]
pub struct SeriesChoiceGate {
    pending: Option<PendingChoice>,
    paused_for_host: bool,
}

impl SeriesChoiceGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前进行中的选择请求。
    pub fn pending(&self) -> Option<&PendingChoice> {
        self.pending.as_ref()
    }

    /// 是否因唯一有资格者是掉线房主而暂停/取消弹窗（等待房主重连，房主掉线超时优先）。
    pub fn paused_for_host(&self) -> bool {
        self.paused_for_host
    }

    /// 清空当前弹窗与暂停态（进入下一局/离开等待大厅时调用）。
    pub fn clear(&mut self) {
        self.pending = None;
        self.paused_for_host = false;
    }

    /// 在新的一局开始或离开等待大厅时调用；等待大厅内若账本仍满足条件且调用方再次
    /// `request`（如每次回到等待大厅、单局结算后、强释保留席位后），会重新发出新 30 秒请求。
    pub fn request(
        &mut self,
        lobby: &Lobby,
        ledger: &SeriesLedger,
        now_ms: u64,
    ) -> Option<SeriesLastChoiceReq> {
        if lobby.phase != RoomPhase::Lobby {
            return None;
        }
        let Some(target_pid) = ledger.last_choice_prompt() else {
            // 尚未到唯一有资格者阶段，或唯一有资格者为 AI（账本已自行结算）：清旧态。
            self.pending = None;
            self.paused_for_host = false;
            return None;
        };
        if let Some(p) = &self.pending
            && p.target_pid == target_pid
            && p.series_id == ledger.series_id()
        {
            // 同一弹窗进行中：不重置截止时间。
            return None;
        }
        if target_pid == HOST_PID && !player_online(lobby, HOST_PID) {
            // 唯一有资格者是掉线房主：不弹窗、不启动 30 秒计时（房主掉线超时优先），重连后再请求。
            self.pending = None;
            self.paused_for_host = true;
            return None;
        }
        let req = SeriesLastChoiceReq {
            series_id: ledger.series_id().to_string(),
            target_pid,
            options: LAST_CHOICE_OPTIONS.to_vec(),
            deadline_ms: now_ms.saturating_add(LAST_CHOICE_TIMEOUT_MS),
        };
        self.pending = Some(PendingChoice {
            series_id: req.series_id.clone(),
            target_pid,
            deadline_ms: req.deadline_ms,
        });
        self.paused_for_host = false;
        Some(req)
    }

    /// 计时检查：弹窗到期时按 30 秒超时自动 `finish_now` 结算并广播 `series_finished`。
    /// 唯一例外：目标是掉线房主时取消弹窗（`paused_for_host=true`）且不自动夺冠，返回 `None`。
    pub fn tick(
        &mut self,
        lobby: &Lobby,
        ledger: &mut SeriesLedger,
        now_ms: u64,
    ) -> Option<ChoiceResolution> {
        let pending = self.pending.clone()?;
        if now_ms < pending.deadline_ms {
            return None;
        }
        if pending.target_is_host() && !player_online(lobby, HOST_PID) {
            self.pending = None;
            self.paused_for_host = true;
            return None;
        }
        Some(self.settle_timeout(ledger, &pending))
    }

    fn settle_timeout(
        &mut self,
        ledger: &mut SeriesLedger,
        pending: &PendingChoice,
    ) -> ChoiceResolution {
        self.pending = None;
        self.paused_for_host = false;
        if ledger
            .apply_last_choice(pending.target_pid, LastChoice::FinishNow)
            .is_err()
        {
            // 账本已不处于“该唯一有资格者待选择”状态（如已被其他路径结算）：不再广播。
            return ChoiceResolution::unchanged(ledger);
        }
        let Some(finished) = series_finished_message(ledger) else {
            return ChoiceResolution::unchanged(ledger);
        };
        let events = vec![
            SeriesChoiceEvent::SeriesLastChoiceTimeout {
                auto: LastChoiceAuto::FinishNow,
                target_is_host: pending.target_is_host(),
            },
            finished_event(&finished),
        ];
        ChoiceResolution {
            broadcasts: vec![ProtocolMessage::SeriesFinished(finished)],
            error: None,
            events,
            timed_out: true,
            series_finished: true,
            series_locked_after: false,
        }
    }

    /// 处理 `series_last_choice`（C→H）。超时后到达的请求按超时自动夺冠处理并回 `vote_closed`。
    pub fn on_last_choice(
        &mut self,
        lobby: &Lobby,
        ledger: &mut SeriesLedger,
        sender_pid: u8,
        msg: &SeriesLastChoiceMessage,
        now_ms: u64,
    ) -> ChoiceResolution {
        if lobby.phase != RoomPhase::Lobby {
            return ChoiceResolution::rejected(SeriesChoiceError::NotInLobby, ledger);
        }
        // 已到期的弹窗先按超时结算（只结算一次），再对发送者回 vote_closed。
        if let Some(pending) = self.pending.clone()
            && now_ms >= pending.deadline_ms
        {
            let mut res = self
                .tick(lobby, ledger, now_ms)
                .unwrap_or_else(|| ChoiceResolution::unchanged(ledger));
            res.error = Some(SeriesChoiceError::VoteClosed);
            return res;
        }
        let Some(pending) = self.pending.clone() else {
            let err = if is_unique_qualified(ledger, sender_pid)
                || was_finish_now_winner(ledger, sender_pid)
            {
                SeriesChoiceError::VoteClosed
            } else {
                SeriesChoiceError::Forbidden
            };
            return ChoiceResolution::rejected(err, ledger);
        };
        if pending.target_pid != sender_pid {
            let err = if is_unique_qualified(ledger, sender_pid) {
                SeriesChoiceError::VoteClosed
            } else {
                SeriesChoiceError::Forbidden
            };
            return ChoiceResolution::rejected(err, ledger);
        }
        if msg.series_id != pending.series_id || msg.series_id != ledger.series_id() {
            return ChoiceResolution::rejected(SeriesChoiceError::VoteClosed, ledger);
        }
        if ledger.apply_last_choice(sender_pid, msg.choice).is_err() {
            self.pending = None;
            return ChoiceResolution::rejected(SeriesChoiceError::VoteClosed, ledger);
        }
        self.pending = None;
        self.paused_for_host = false;
        match msg.choice {
            LastChoice::FinishNow => {
                let Some(finished) = series_finished_message(ledger) else {
                    return ChoiceResolution::unchanged(ledger);
                };
                let events = vec![
                    SeriesChoiceEvent::SeriesLastChoice {
                        series_id: msg.series_id.clone(),
                        pid: sender_pid,
                        choice: LastChoice::FinishNow,
                    },
                    finished_event(&finished),
                ];
                ChoiceResolution {
                    broadcasts: vec![ProtocolMessage::SeriesFinished(finished)],
                    error: None,
                    events,
                    timed_out: false,
                    series_finished: true,
                    series_locked_after: false,
                }
            }
            LastChoice::Continue => {
                let result = SeriesLastChoiceResult {
                    series_id: msg.series_id.clone(),
                    target_pid: sender_pid,
                    choice: LastChoice::Continue,
                };
                let events = vec![
                    SeriesChoiceEvent::SeriesLastChoice {
                        series_id: msg.series_id.clone(),
                        pid: sender_pid,
                        choice: LastChoice::Continue,
                    },
                    SeriesChoiceEvent::SeriesLastChoiceResult {
                        series_id: msg.series_id.clone(),
                        target_pid: sender_pid,
                        choice: LastChoice::Continue,
                    },
                ];
                ChoiceResolution {
                    broadcasts: vec![ProtocolMessage::SeriesLastChoiceResult(result)],
                    error: None,
                    events,
                    timed_out: false,
                    series_finished: false,
                    series_locked_after: true,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SeriesMode;
    use crate::lobby::RoomConfig;
    use crate::messages::SeriesStatus as WireSeriesStatus;
    use crate::series::{RoundInput, SeriesConfig, SeriesTerminationReason};

    const NOW: u64 = 10_000;

    fn lobby_with_three() -> Lobby {
        let mut lobby = Lobby::new(RoomConfig::default(), "room-1", "房主", None).unwrap();
        lobby.join_human("玩家二", None, NOW).unwrap();
        lobby.join_human("玩家三", None, NOW).unwrap();
        lobby
    }

    /// 房主(1)+玩家二(2)+玩家三(3)，first_to_n=3；房主赢 1 局后玩家三退出 → 只剩房主与玩家二有资格；
    /// 再让玩家二退出 → 唯一有资格者为房主(1)。若 `withdraw_two` 为 true 则唯一有资格者为房主。
    fn ledger_with_unique_host() -> SeriesLedger {
        let mut ledger =
            SeriesLedger::new("s-1", SeriesConfig::for_mode(SeriesMode::FirstToN)).unwrap();
        for pid in [1u8, 2, 3] {
            ledger.add_player(pid, false);
        }
        ledger
            .record_round(RoundInput {
                match_id: "m-1".into(),
                winner: Some(1),
                alive: vec![],
                active: vec![1, 2, 3],
                forfeited_by: vec![],
            })
            .unwrap();
        ledger.set_withdrawn(2, true).unwrap();
        ledger.set_withdrawn(3, true).unwrap();
        ledger
    }

    /// 同上，但唯一有资格者是玩家二(2，非房主)。
    fn ledger_with_unique_guest() -> SeriesLedger {
        let mut ledger =
            SeriesLedger::new("s-1", SeriesConfig::for_mode(SeriesMode::FirstToN)).unwrap();
        for pid in [1u8, 2, 3] {
            ledger.add_player(pid, false);
        }
        ledger
            .record_round(RoundInput {
                match_id: "m-1".into(),
                winner: Some(2),
                alive: vec![],
                active: vec![1, 2, 3],
                forfeited_by: vec![],
            })
            .unwrap();
        ledger.set_withdrawn(1, true).unwrap();
        ledger.set_withdrawn(3, true).unwrap();
        ledger
    }

    #[test]
    fn request_requires_lobby_round_played_and_unique_qualified() {
        let lobby = lobby_with_three();
        let mut gate = SeriesChoiceGate::new();
        // 尚无已打局：不满足唯一有资格者提示条件。
        let mut fresh =
            SeriesLedger::new("s-1", SeriesConfig::for_mode(SeriesMode::FirstToN)).unwrap();
        fresh.add_player(1, false);
        fresh.add_player(2, false);
        assert_eq!(gate.request(&lobby, &fresh, NOW), None);
        assert!(gate.pending().is_none());
        assert!(!gate.paused_for_host());

        // 两局打完前（玩家 2、3 仍在）不是唯一有资格者。
        let mut two_left =
            SeriesLedger::new("s-2", SeriesConfig::for_mode(SeriesMode::FirstToN)).unwrap();
        two_left.add_player(1, false);
        two_left.add_player(2, false);
        two_left
            .record_round(RoundInput {
                match_id: "m-1".into(),
                winner: Some(1),
                alive: vec![],
                active: vec![1, 2],
                forfeited_by: vec![],
            })
            .unwrap();
        assert_eq!(gate.request(&lobby, &two_left, NOW), None);

        // 唯一有资格者（房主在线）：发出 30 秒请求，字段与选项顺序固定。
        let ledger = ledger_with_unique_host();
        let req = gate.request(&lobby, &ledger, NOW).expect("应发出请求");
        assert_eq!(req.series_id, "s-1");
        assert_eq!(req.target_pid, 1);
        assert_eq!(
            req.options,
            vec![LastChoice::FinishNow, LastChoice::Continue]
        );
        assert_eq!(req.deadline_ms, NOW + LAST_CHOICE_TIMEOUT_MS);
        assert_eq!(gate.pending().unwrap().deadline_ms, NOW + 30_000);
        // 同一弹窗进行中再次 request 不重发、不重置截止时间。
        assert_eq!(gate.request(&lobby, &ledger, NOW + 5_000), None);
        assert_eq!(gate.pending().unwrap().deadline_ms, NOW + 30_000);

        // 离开等待大厅（对局中）：不发出请求。
        gate.clear();
        let mut playing = lobby.clone();
        playing.phase = RoomPhase::Playing;
        assert_eq!(gate.request(&playing, &ledger, NOW), None);

        // AI 唯一有资格者：账本自行结算，不弹窗；series_finished_message 可生成夺冠广播。
        let mut ai_ledger =
            SeriesLedger::new("s-ai", SeriesConfig::for_mode(SeriesMode::FirstToN)).unwrap();
        ai_ledger.add_player(1, false);
        ai_ledger.add_player(2, true);
        ai_ledger
            .record_round(RoundInput {
                match_id: "m-1".into(),
                winner: Some(1),
                alive: vec![],
                active: vec![1, 2],
                forfeited_by: vec![],
            })
            .unwrap();
        ai_ledger.set_withdrawn(1, true).unwrap();
        assert_eq!(ai_ledger.series_winner(), Some(2));
        assert_eq!(gate.request(&lobby, &ai_ledger, NOW), None);
        let finished = series_finished_message(&ai_ledger).expect("AI 夺冠应可广播");
        assert_eq!(finished.series_winner, Some(2));
        assert!(finished.series_complete);
        assert_eq!(finished.series_status, WireSeriesStatus::Completed);
        // 进行中的系列赛不能生成 series_finished。
        assert!(series_finished_message(&ledger).is_none());

        // 事件形状。
        let ev = serde_json::to_value(request_event(&req)).unwrap();
        assert_eq!(
            ev,
            serde_json::json!({
                "type": "series_last_choice_request",
                "series_id": "s-1",
                "target_pid": 1,
                "deadline_ms": 40_000
            })
        );
    }

    #[test]
    fn continue_broadcasts_result_then_re_prompts_and_rejects_non_qualified() {
        let lobby = lobby_with_three();
        let mut ledger = ledger_with_unique_guest();
        let mut gate = SeriesChoiceGate::new();
        let req = gate.request(&lobby, &ledger, NOW).expect("应发出请求");
        assert_eq!(req.target_pid, 2);

        // 非唯一有资格者（房主 1、已退出者 3）：forbidden，不影响进行中的弹窗。
        for pid in [1u8, 3] {
            let res = gate.on_last_choice(
                &lobby,
                &mut ledger,
                pid,
                &SeriesLastChoiceMessage {
                    series_id: "s-1".into(),
                    choice: LastChoice::FinishNow,
                },
                NOW + 1_000,
            );
            assert_eq!(res.error, Some(SeriesChoiceError::Forbidden));
            assert!(res.broadcasts.is_empty());
            assert!(gate.pending().is_some());
        }
        assert_eq!(SeriesChoiceError::Forbidden.code(), "forbidden");

        // 选 continue：广播 series_last_choice_result，系列赛保持 active 且锁定席位。
        let res = gate.on_last_choice(
            &lobby,
            &mut ledger,
            2,
            &SeriesLastChoiceMessage {
                series_id: "s-1".into(),
                choice: LastChoice::Continue,
            },
            NOW + 2_000,
        );
        assert_eq!(res.error, None);
        assert!(!res.timed_out);
        assert!(!res.series_finished);
        assert!(res.series_locked_after);
        assert_eq!(ledger.status(), SeriesStatus::Active);
        assert_eq!(ledger.series_winner(), None);
        assert!(gate.pending().is_none());
        match res.broadcasts.as_slice() {
            [ProtocolMessage::SeriesLastChoiceResult(r)] => {
                assert_eq!(r.series_id, "s-1");
                assert_eq!(r.target_pid, 2);
                assert_eq!(r.choice, LastChoice::Continue);
            }
            other => panic!("意外的广播: {other:?}"),
        }
        assert_eq!(res.events.len(), 2);
        assert_eq!(
            serde_json::to_value(&res.events[0]).unwrap(),
            serde_json::json!({
                "type": "series_last_choice",
                "series_id": "s-1",
                "pid": 2,
                "choice": "continue"
            })
        );
        assert_eq!(
            serde_json::to_value(&res.events[1]).unwrap(),
            serde_json::json!({
                "type": "series_last_choice_result",
                "series_id": "s-1",
                "target_pid": 2,
                "choice": "continue"
            })
        );

        // 重复答复（弹窗已关闭）：同一玩家 vote_closed。
        let dup = gate.on_last_choice(
            &lobby,
            &mut ledger,
            2,
            &SeriesLastChoiceMessage {
                series_id: "s-1".into(),
                choice: LastChoice::Continue,
            },
            NOW + 3_000,
        );
        assert_eq!(dup.error, Some(SeriesChoiceError::VoteClosed));
        assert!(dup.broadcasts.is_empty());

        // 之后回到等待大厅/单局结算后再次 request：以新截止时间重新弹窗（Q5 A）。
        let req2 = gate
            .request(&lobby, &ledger, NOW + 50_000)
            .expect("应再次弹窗");
        assert_eq!(req2.target_pid, 2);
        assert_eq!(req2.deadline_ms, NOW + 80_000);
        assert_eq!(gate.pending().unwrap().series_id, "s-1");
    }

    #[test]
    fn finish_now_broadcasts_series_finished_and_unlocks_series() {
        let lobby = lobby_with_three();
        let mut ledger = ledger_with_unique_guest();
        let mut gate = SeriesChoiceGate::new();
        gate.request(&lobby, &ledger, NOW).expect("应发出请求");
        // series_id 不匹配（旧系列赛的迟到消息）：vote_closed，弹窗保留。
        let stale = gate.on_last_choice(
            &lobby,
            &mut ledger,
            2,
            &SeriesLastChoiceMessage {
                series_id: "s-old".into(),
                choice: LastChoice::FinishNow,
            },
            NOW + 1_000,
        );
        assert_eq!(stale.error, Some(SeriesChoiceError::VoteClosed));
        assert!(stale.broadcasts.is_empty());
        assert!(gate.pending().is_some());

        let res = gate.on_last_choice(
            &lobby,
            &mut ledger,
            2,
            &SeriesLastChoiceMessage {
                series_id: "s-1".into(),
                choice: LastChoice::FinishNow,
            },
            NOW + 2_000,
        );
        assert_eq!(res.error, None);
        assert!(!res.timed_out);
        assert!(res.series_finished);
        assert!(!res.series_locked_after);
        assert_eq!(ledger.status(), SeriesStatus::Completed);
        assert_eq!(ledger.series_winner(), Some(2));
        assert_eq!(
            ledger.termination_reason(),
            Some(SeriesTerminationReason::FinishNow)
        );
        assert!(ledger.should_write_summary());
        assert!(gate.pending().is_none());
        match res.broadcasts.as_slice() {
            [ProtocolMessage::SeriesFinished(f)] => {
                assert_eq!(f.series_id, "s-1");
                assert_eq!(f.series_status, WireSeriesStatus::Completed);
                assert!(f.series_complete);
                assert_eq!(f.series_winner, Some(2));
            }
            other => panic!("意外的广播: {other:?}"),
        }
        assert_eq!(
            serde_json::to_value(&res.events[0]).unwrap(),
            serde_json::json!({
                "type": "series_last_choice",
                "series_id": "s-1",
                "pid": 2,
                "choice": "finish_now"
            })
        );
        assert_eq!(
            serde_json::to_value(&res.events[1]).unwrap(),
            serde_json::json!({
                "type": "series_finished",
                "series_id": "s-1",
                "series_status": "completed",
                "series_complete": true,
                "series_winner": 2
            })
        );
        // 结束后不再弹窗；唯一有资格者再发选择返回 vote_closed。
        assert_eq!(gate.request(&lobby, &ledger, NOW + 3_000), None);
        let late = gate.on_last_choice(
            &lobby,
            &mut ledger,
            2,
            &SeriesLastChoiceMessage {
                series_id: "s-1".into(),
                choice: LastChoice::Continue,
            },
            NOW + 3_000,
        );
        assert_eq!(late.error, Some(SeriesChoiceError::VoteClosed));
    }

    #[test]
    fn timeout_auto_finishes_even_when_non_host_target_is_offline() {
        let mut lobby = lobby_with_three();
        let mut ledger = ledger_with_unique_guest();
        let mut gate = SeriesChoiceGate::new();
        let req = gate.request(&lobby, &ledger, NOW).expect("应发出请求");
        // 唯一有资格者为非房主且掉线：不暂停计时，仍按 30 秒超时自动夺冠（v5.4 Q1 A）。
        lobby.player_disconnected(2, NOW).unwrap();
        assert!(
            gate.tick(&lobby, &mut ledger, req.deadline_ms - 1)
                .is_none()
        );
        assert!(gate.pending().is_some());
        let res = gate
            .tick(&lobby, &mut ledger, req.deadline_ms)
            .expect("到期应自动结算");
        assert_eq!(res.error, None);
        assert!(res.timed_out);
        assert!(res.series_finished);
        assert!(!res.series_locked_after);
        assert_eq!(ledger.status(), SeriesStatus::Completed);
        assert_eq!(ledger.series_winner(), Some(2));
        assert_eq!(
            ledger.termination_reason(),
            Some(SeriesTerminationReason::FinishNow)
        );
        match res.broadcasts.as_slice() {
            [ProtocolMessage::SeriesFinished(f)] => {
                assert_eq!(f.series_winner, Some(2));
                assert!(f.series_complete);
            }
            other => panic!("意外的广播: {other:?}"),
        }
        assert_eq!(
            serde_json::to_value(&res.events[0]).unwrap(),
            serde_json::json!({
                "type": "series_last_choice_timeout",
                "auto": "finish_now",
                "target_is_host": false
            })
        );
        assert_eq!(res.events.len(), 2);
        assert!(gate.pending().is_none());
        // 超时已结算：再次 tick 不重复广播。
        assert!(
            gate.tick(&lobby, &mut ledger, req.deadline_ms + 1)
                .is_none()
        );
        let _ = LastChoiceAuto::FinishNow;
    }

    #[test]
    fn offline_host_target_pauses_timer_until_reconnect_then_auto_finishes() {
        let mut lobby = lobby_with_three();
        let mut ledger = ledger_with_unique_host();
        let mut gate = SeriesChoiceGate::new();

        // 唯一有资格者正是掉线房主：不弹窗、不启动 30 秒计时（房主掉线超时优先）。
        lobby.player_disconnected(1, NOW).unwrap();
        assert_eq!(gate.request(&lobby, &ledger, NOW), None);
        assert!(gate.pending().is_none());
        assert!(gate.paused_for_host());
        assert!(gate.tick(&lobby, &mut ledger, NOW + 60_000).is_none());
        assert_eq!(ledger.status(), SeriesStatus::Active);

        // 房主重连后重新弹窗，取得新的 30 秒截止时间。
        lobby.player_reconnected(1, NOW + 5_000).unwrap();
        let req = gate
            .request(&lobby, &ledger, NOW + 5_000)
            .expect("房主在线应弹窗");
        assert_eq!(req.target_pid, 1);
        assert_eq!(req.deadline_ms, NOW + 35_000);
        assert!(!gate.paused_for_host());

        // 弹窗期间房主又掉线：到期不自动夺冠，取消弹窗并等重连。
        lobby.player_disconnected(1, NOW + 6_000).unwrap();
        assert!(gate.tick(&lobby, &mut ledger, NOW + 40_000).is_none());
        assert!(gate.pending().is_none());
        assert!(gate.paused_for_host());
        assert_eq!(ledger.status(), SeriesStatus::Active);
        assert_eq!(ledger.series_winner(), None);

        // 再次重连并重新弹窗，房主保持在线：到期按超时自动 finish_now（target_is_host=true）。
        lobby.player_reconnected(1, NOW + 50_000).unwrap();
        let req2 = gate
            .request(&lobby, &ledger, NOW + 50_000)
            .expect("应再次弹窗");
        let res = gate
            .tick(&lobby, &mut ledger, req2.deadline_ms)
            .expect("到期应结算");
        assert!(res.timed_out);
        assert!(res.series_finished);
        assert_eq!(ledger.series_winner(), Some(1));
        assert_eq!(
            serde_json::to_value(&res.events[0]).unwrap(),
            serde_json::json!({
                "type": "series_last_choice_timeout",
                "auto": "finish_now",
                "target_is_host": true
            })
        );
    }

    #[test]
    fn late_choice_after_expiry_settles_timeout_once_and_returns_vote_closed() {
        let lobby = lobby_with_three();
        let mut ledger = ledger_with_unique_guest();
        let mut gate = SeriesChoiceGate::new();
        let req = gate.request(&lobby, &ledger, NOW).expect("应发出请求");
        // 超时后到达的 continue：返回 vote_closed，同时按超时自动夺冠处理（只结算一次）。
        let res = gate.on_last_choice(
            &lobby,
            &mut ledger,
            2,
            &SeriesLastChoiceMessage {
                series_id: "s-1".into(),
                choice: LastChoice::Continue,
            },
            req.deadline_ms + 10,
        );
        assert_eq!(res.error, Some(SeriesChoiceError::VoteClosed));
        assert!(res.timed_out);
        assert!(res.series_finished);
        assert_eq!(res.broadcasts.len(), 1);
        assert!(matches!(
            &res.broadcasts[0],
            ProtocolMessage::SeriesFinished(f) if f.series_winner == Some(2)
        ));
        assert_eq!(ledger.series_winner(), Some(2));
        assert_eq!(
            ledger.termination_reason(),
            Some(SeriesTerminationReason::FinishNow)
        );
        assert!(gate.pending().is_none());
        assert_eq!(SeriesChoiceError::VoteClosed.code(), "vote_closed");

        // 再次到达不重复结算；夺冠者迟到消息仍回 vote_closed，其他玩家 forbidden。
        let again = gate.on_last_choice(
            &lobby,
            &mut ledger,
            2,
            &SeriesLastChoiceMessage {
                series_id: "s-1".into(),
                choice: LastChoice::Continue,
            },
            req.deadline_ms + 20,
        );
        assert_eq!(again.error, Some(SeriesChoiceError::VoteClosed));
        assert!(again.broadcasts.is_empty());
        assert!(!again.timed_out);
        let other = gate.on_last_choice(
            &lobby,
            &mut ledger,
            1,
            &SeriesLastChoiceMessage {
                series_id: "s-1".into(),
                choice: LastChoice::FinishNow,
            },
            req.deadline_ms + 20,
        );
        assert_eq!(other.error, Some(SeriesChoiceError::Forbidden));

        // 对局中收到 series_last_choice：not_in_lobby。
        let mut playing = lobby;
        playing.phase = RoomPhase::Playing;
        let outside = gate.on_last_choice(
            &playing,
            &mut ledger,
            2,
            &SeriesLastChoiceMessage {
                series_id: "s-1".into(),
                choice: LastChoice::FinishNow,
            },
            NOW,
        );
        assert_eq!(outside.error, Some(SeriesChoiceError::NotInLobby));
        assert_eq!(outside.error.unwrap().code(), "not_in_lobby");
    }
}
