//! 对局掉线暂停协调器：把 `VoteBoard` 投票状态机接入 `paused` / `resumed` 线协议消息，
//! 并实现中继同意弹窗期间的全计时冻结（纯离线，墙钟由调用方传入）。
//!
//! 对应方案 R49 / R60–R62 / R108 / R117 / R151 / R163、§8.3、§10.1、§10.2：
//! - 任一非主机玩家掉线立即登记等待重连并广播 `paused(reason=disconnect|multi_disconnect, who,
//!   deadline_ms, frame, pending[])`；`pending[]` 每项含 `target_pid / deadline_ms / vote_round /
//!   vote_deadline_ms? / cooldown_until_ms?`；对局暂停（`game_paused()` 为真）直到全部掉线事项关闭；
//! - 掉线者重连成功关闭该事项：仍有其他 pending → 广播更新后的 `paused`；全部清空 → 自动广播
//!   `resumed(frame)`，无需再次投票/房主确认；
//! - 投票进行时掉线者之外的有效投票人掉线：先按 `VoteBoard::on_voter_disconnected` 从本轮剔除、
//!   作废其票并重算（`vote_eligible_update` / `vote_result`），同时该掉线者成为新的 pending 事项；
//! - 投票判负（`vote_result.forfeit=true`）后该事项从 `pending[]` 移除；全部事项关闭自动 `resumed`；
//! - 中继同意暂停（`relay_consent_pause`，最多 30 秒）：冻结全部计时——调用方在冻结期间
//!   `tick` 不推进 `VoteBoard`，等待重连截止、20 秒投票窗口与 30 秒冷却均按剩余时间顺延；
//!   回应/超时后 `relay_consent_end(now)` 解除冻结（超时封顶 30 秒），`tick` 在 30 秒上限到达时
//!   自动解除并通过 `PauseTick.relay_consent_expired` 告知调用方广播 `relay_consent_resume(result=timeout)`；
//! - 中继同意暂停保留/解除只冻结计时，不改变 `paused.pending[]` 事项；有未决掉线事项时中继
//!   暂停解除后对局仍保持暂停（`resumed` 仅在 pending 清空时发出）。
//!
//! 边界：不发送网络消息、不落盘、不执行 `player_forfeit`/`end` 结算、不实现 `relay_consent_pause/resume`
//! 消息体与中继选举；`relay_consent_end` 的调用方根据返回的 `request_id` 广播对应 resume 结果。

use crate::messages::{PauseReason, Paused, PausedPending, Resumed};
use crate::vote::{VoteBoard, VoteChoice, VoteError, VoteEvent, VoteMatterView, VotePlayer};
use std::collections::BTreeMap;

/// 中继同意弹窗暂停上限（毫秒）。
pub const RELAY_CONSENT_PAUSE_MAX_MS: u64 = 30_000;

/// 协调器事件：调用方按顺序广播/记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PauseEvent {
    Vote(VoteEvent),
    Paused(Paused),
    Resumed(Resumed),
}

/// `tick` 结果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PauseTick {
    pub events: Vec<PauseEvent>,
    /// 中继同意暂停达到 30 秒上限被自动解除时的 `request_id`；调用方应广播
    /// `relay_consent_resume(result="timeout")` 并从剩余时间恢复。
    pub relay_consent_expired: Option<u32>,
}

#[derive(Debug, Clone)]
struct RelayPause {
    request_id: u32,
    started_at_ms: u64,
    expires_at_ms: u64,
    /// 进入中继暂停时刻的逻辑时间（冻结期间保持不变）。
    logical_at_ms: u64,
}

/// 掉线暂停协调器（内部持有 `VoteBoard` 与全局冻结时钟）。
#[derive(Debug, Default)]
pub struct PauseCoordinator {
    board: VoteBoard,
    /// 各 pending 目标的等待重连截止（逻辑时间）。
    reconnect_deadlines: BTreeMap<u8, u64>,
    /// 已发生的中继同意暂停冻结总时长（毫秒）。
    frozen_total_ms: u64,
    relay_pause: Option<RelayPause>,
}

impl PauseCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn board(&self) -> &VoteBoard {
        &self.board
    }

    pub fn pending_targets(&self) -> Vec<u8> {
        self.board.pending_targets()
    }

    /// 对局是否处于暂停（有任何未决掉线事项或中继同意弹窗暂停）。
    pub fn game_paused(&self) -> bool {
        self.board.paused() || self.relay_pause.is_some()
    }

    pub fn relay_pause_request(&self) -> Option<u32> {
        self.relay_pause.as_ref().map(|r| r.request_id)
    }

    /// 当前冻结视图下的逻辑时间：冻结期间保持进入暂停前的逻辑时刻。
    pub fn logical_now(&self, now_wall: u64) -> u64 {
        if let Some(r) = &self.relay_pause {
            r.logical_at_ms
        } else {
            now_wall.saturating_sub(self.frozen_total_ms)
        }
    }

    /// 逻辑时间 → 当前墙钟换算偏移（未冻结时为累计冻结总时长；冻结中加上已冻结的时长）。
    pub fn wall_offset(&self, now_wall: u64) -> u64 {
        now_wall.saturating_sub(self.logical_now(now_wall))
    }

    /// 非主机玩家掉线：登记等待重连并生成 `paused`（以及因剔除投票权产生的投票事件）。
    /// 已在 pending 中重复调用返回空。
    pub fn on_disconnect(
        &mut self,
        pid: u8,
        wait_ms: u64,
        now_wall: u64,
        frame: u64,
    ) -> Vec<PauseEvent> {
        if self.board.is_pending(pid) {
            return Vec::new();
        }
        let logical = self.logical_now(now_wall);
        if !self.board.disconnect(pid, wait_ms, logical) {
            return Vec::new();
        }
        self.reconnect_deadlines
            .insert(pid, logical.saturating_add(wait_ms));
        // 若该玩家恰好是某个进行中投票轮的有效投票人，立即剔除并重算。
        let prune = self.board.on_voter_disconnected(pid, logical);
        let mut events: Vec<PauseEvent> = prune
            .into_iter()
            .map(|e| PauseEvent::Vote(self.shift_event(e, now_wall)))
            .collect();
        self.cleanup_meta();
        if self.board.has_pending() {
            events.push(PauseEvent::Paused(self.build_paused(pid, frame, now_wall)));
        } else {
            events.push(PauseEvent::Resumed(Resumed { frame }));
        }
        events
    }

    /// 掉线者重连成功：关闭该事项并取消其冷却/待开启投票；仍有其他 pending 则广播更新后的
    /// `paused`，全部清空则广播 `resumed`。不存在该事项返回空。
    pub fn on_reconnect(&mut self, pid: u8, now_wall: u64, frame: u64) -> Vec<PauseEvent> {
        if !self.board.reconnected(pid) {
            return Vec::new();
        }
        self.reconnect_deadlines.remove(&pid);
        self.cleanup_meta();
        if self.board.has_pending() {
            // 重连者的事项已关闭：`who` 取仍处于 pending 的首个目标，避免指向已恢复的玩家。
            let who = self.board.pending_targets().first().copied().unwrap_or(pid);
            vec![PauseEvent::Paused(self.build_paused(who, frame, now_wall))]
        } else {
            vec![PauseEvent::Resumed(Resumed { frame })]
        }
    }

    /// 推进计时（等待重连超时开第一轮投票、冷却期满自动再投、投票窗口到期结算、无投票权恢复开轮），
    /// 并处理中继同意暂停 30 秒上限。中继暂停期间不推进任何投票/等待计时。
    pub fn tick(&mut self, now_wall: u64, players: &[VotePlayer], frame: u64) -> PauseTick {
        let mut out = PauseTick::default();
        if let Some(r) = &self.relay_pause {
            if now_wall >= r.expires_at_ms {
                out.relay_consent_expired = Some(r.request_id);
                let expires = r.expires_at_ms;
                self.relay_consent_end(expires);
            } else {
                // 全计时冻结：不推进 VoteBoard，也不产生事件。
                return out;
            }
        }
        let logical = self.logical_now(now_wall);
        let vote_events = self.board.tick(logical, players, frame);
        for e in vote_events {
            out.events
                .push(PauseEvent::Vote(self.shift_event(e, now_wall)));
        }
        let changed = !out.events.is_empty();
        self.cleanup_meta();
        if changed {
            if self.board.has_pending() {
                let who = self.board.pending_targets().first().copied().unwrap_or(0);
                out.events
                    .push(PauseEvent::Paused(self.build_paused(who, frame, now_wall)));
            } else {
                out.events.push(PauseEvent::Resumed(Resumed { frame }));
            }
        }
        out
    }

    /// 处理 `decide`（`vote_round` 为客户端所投轮次）；判负导致事项关闭时同步生成
    /// `paused` 更新或 `resumed`。
    #[allow(clippy::too_many_arguments)]
    pub fn decide(
        &mut self,
        target_pid: u8,
        voter_pid: u8,
        vote_round: u32,
        choice: VoteChoice,
        now_wall: u64,
        frame: u64,
    ) -> Result<Vec<PauseEvent>, VoteError> {
        let logical = self.logical_now(now_wall);
        let vote_events = self
            .board
            .vote(target_pid, voter_pid, vote_round, choice, logical)?;
        let mut events: Vec<PauseEvent> = vote_events
            .into_iter()
            .map(|e| PauseEvent::Vote(self.shift_event(e, now_wall)))
            .collect();
        if !events.is_empty() {
            self.cleanup_meta();
            if self.board.has_pending() {
                // 被判负目标已从 pending 移除：`who` 取剩余 pending 的首个目标。
                let who = self
                    .board
                    .pending_targets()
                    .first()
                    .copied()
                    .unwrap_or(target_pid);
                events.push(PauseEvent::Paused(self.build_paused(who, frame, now_wall)));
            } else {
                events.push(PauseEvent::Resumed(Resumed { frame }));
            }
        }
        Ok(events)
    }

    /// 进入中继同意弹窗暂停（`relay_consent_pause`）；已在暂停中返回 `false`。
    pub fn relay_consent_begin(&mut self, request_id: u32, now_wall: u64) -> bool {
        if self.relay_pause.is_some() {
            return false;
        }
        let logical_at_ms = self.logical_now(now_wall);
        self.relay_pause = Some(RelayPause {
            request_id,
            started_at_ms: now_wall,
            expires_at_ms: now_wall.saturating_add(RELAY_CONSENT_PAUSE_MAX_MS),
            logical_at_ms,
        });
        true
    }

    /// 结束中继同意暂停（候选回应或 30 秒超时），冻结时长封顶 30 秒，返回对应 `request_id`。
    pub fn relay_consent_end(&mut self, now_wall: u64) -> Option<u32> {
        let r = self.relay_pause.take()?;
        let elapsed = now_wall
            .saturating_sub(r.started_at_ms)
            .min(RELAY_CONSENT_PAUSE_MAX_MS);
        self.frozen_total_ms = self.frozen_total_ms.saturating_add(elapsed);
        Some(r.request_id)
    }

    fn cleanup_meta(&mut self) {
        let pending = self.board.pending_targets();
        self.reconnect_deadlines
            .retain(|pid, _| pending.contains(pid));
    }

    fn shift_event(&self, event: VoteEvent, now_wall: u64) -> VoteEvent {
        let offset = self.wall_offset(now_wall);
        match event {
            VoteEvent::VoteStart(mut s) => {
                s.deadline_ms = s.deadline_ms.saturating_add(offset);
                VoteEvent::VoteStart(s)
            }
            VoteEvent::VoteEligibleUpdate(mut u) => {
                u.vote_deadline_ms = u.vote_deadline_ms.saturating_add(offset);
                VoteEvent::VoteEligibleUpdate(u)
            }
            VoteEvent::VoteResult(mut r) => {
                if let Some(c) = &mut r.cooldown_until_ms {
                    *c = c.saturating_add(offset);
                }
                VoteEvent::VoteResult(r)
            }
        }
    }

    fn build_paused(&self, who: u8, frame: u64, now_wall: u64) -> Paused {
        let offset = self.wall_offset(now_wall);
        let targets = self.board.pending_targets();
        let mut pending = Vec::with_capacity(targets.len());
        for pid in &targets {
            let deadline_logical = self
                .reconnect_deadlines
                .get(pid)
                .copied()
                .or_else(|| match self.board.view(*pid) {
                    Some(VoteMatterView::WaitingReconnect { deadline_ms }) => Some(deadline_ms),
                    _ => None,
                })
                .unwrap_or(0);
            let (vote_round, vote_deadline_ms, cooldown_until_ms) = match self.board.view(*pid) {
                Some(VoteMatterView::WaitingReconnect { .. }) => (0, None, None),
                Some(VoteMatterView::WaitingForVoter { vote_round }) => (vote_round, None, None),
                Some(VoteMatterView::Voting {
                    vote_round,
                    deadline_ms,
                    ..
                }) => (vote_round, Some(deadline_ms.saturating_add(offset)), None),
                Some(VoteMatterView::Cooldown {
                    vote_round,
                    cooldown_until_ms,
                }) => (
                    vote_round,
                    None,
                    Some(cooldown_until_ms.saturating_add(offset)),
                ),
                None => (0, None, None),
            };
            pending.push(PausedPending {
                target_pid: *pid,
                deadline_ms: deadline_logical.saturating_add(offset),
                vote_round,
                vote_deadline_ms,
                cooldown_until_ms,
            });
        }
        let deadline_ms = pending
            .iter()
            .find(|p| p.target_pid == who)
            .map(|p| p.deadline_ms)
            .or_else(|| pending.first().map(|p| p.deadline_ms))
            .unwrap_or(0);
        Paused {
            reason: if pending.len() > 1 {
                PauseReason::MultiDisconnect
            } else {
                PauseReason::Disconnect
            },
            who,
            deadline_ms,
            frame,
            pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vote::{VoteEarlyCloseReason, VoteEvent};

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

    fn votes(events: &[PauseEvent]) -> Vec<&VoteEvent> {
        events
            .iter()
            .filter_map(|e| match e {
                PauseEvent::Vote(v) => Some(v),
                _ => None,
            })
            .collect()
    }

    fn paused(events: &[PauseEvent]) -> Vec<&Paused> {
        events
            .iter()
            .filter_map(|e| match e {
                PauseEvent::Paused(p) => Some(p),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn disconnect_pauses_and_reconnect_resumes() {
        let mut p = PauseCoordinator::new();
        assert!(!p.game_paused());
        let events = p.on_disconnect(2, 45_000, 1_000, 7);
        assert_eq!(events.len(), 1);
        let msg = paused(&events)[0];
        assert_eq!(msg.reason, PauseReason::Disconnect);
        assert_eq!(msg.who, 2);
        assert_eq!(msg.deadline_ms, 46_000);
        assert_eq!(msg.frame, 7);
        assert_eq!(msg.pending.len(), 1);
        assert_eq!(msg.pending[0].target_pid, 2);
        assert_eq!(msg.pending[0].deadline_ms, 46_000);
        assert_eq!(msg.pending[0].vote_round, 0);
        assert_eq!(msg.pending[0].vote_deadline_ms, None);
        assert_eq!(msg.pending[0].cooldown_until_ms, None);
        assert!(p.game_paused());
        // 重复掉线不重复登记/不产生新消息。
        assert!(p.on_disconnect(2, 45_000, 2_000, 7).is_empty());
        assert_eq!(p.pending_targets(), vec![2]);

        // 重连：关闭唯一事项 → 自动 resumed。
        let events = p.on_reconnect(2, 3_000, 9);
        assert_eq!(events, vec![PauseEvent::Resumed(Resumed { frame: 9 })]);
        assert!(!p.game_paused());
        assert!(p.on_reconnect(2, 4_000, 10).is_empty());
    }

    #[test]
    fn multi_disconnect_pending_updates_and_voter_disconnect_prunes_current_vote() {
        let players = humans(&[1, 2, 3]);
        let mut p = PauseCoordinator::new();
        p.on_disconnect(2, 45_000, 0, 1);
        let tick = p.tick(45_000, &players, 2);
        assert_eq!(votes(&tick.events).len(), 1);
        // tick 后 pending 状态变为 Voting（round=1、截止 65_000），随事件附带 paused 更新。
        let msg = paused(&tick.events)[0];
        assert_eq!(msg.pending[0].vote_round, 1);
        assert_eq!(msg.pending[0].vote_deadline_ms, Some(65_000));
        assert_eq!(msg.reason, PauseReason::Disconnect);

        // pid=1 投判负票（1/2 未过半），随后 pid=3 掉线：既被剔除出目标 2 的本轮，
        // 同时自己成为新 pending；此时目标 2 仅剩 pid=1 一票判负 → 严格过半判负并移除事项 2。
        p.decide(2, 1, 1, VoteChoice::Forfeit, 46_000, 3).unwrap();
        let events = p.on_disconnect(3, 45_000, 47_000, 4);
        let vs = votes(&events);
        assert!(matches!(vs[0], VoteEvent::VoteEligibleUpdate(_)));
        match vs[1] {
            VoteEvent::VoteResult(r) => {
                assert!(r.forfeit);
                assert_eq!(r.target_pid, 2);
                assert_eq!(r.early_closed_reason, Some(VoteEarlyCloseReason::Majority));
            }
            other => panic!("expected vote_result, got {other:?}"),
        }
        let msg = paused(&events)[0];
        // 目标 2 已判负移除，仅剩新掉线的 pid=3。
        assert_eq!(msg.reason, PauseReason::Disconnect);
        assert_eq!(msg.who, 3);
        assert_eq!(msg.pending.len(), 1);
        assert_eq!(msg.pending[0].target_pid, 3);
        assert_eq!(msg.pending[0].deadline_ms, 92_000);
        assert_eq!(p.pending_targets(), vec![3]);

        // 第二个掉线者：多事项列出 multi_disconnect。
        let events = p.on_disconnect(1, 45_000, 48_000, 5);
        let msg = paused(&events)[0];
        assert_eq!(msg.reason, PauseReason::MultiDisconnect);
        assert_eq!(
            msg.pending.iter().map(|x| x.target_pid).collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert!(p.game_paused());
    }

    #[test]
    fn forfeit_removes_pending_then_resumes_and_continue_cooldown_updates_pending() {
        let players = humans(&[1, 2]);
        let mut p = PauseCoordinator::new();
        p.on_disconnect(2, 45_000, 0, 1);
        p.tick(45_000, &players, 2);
        // 唯一投票人 pid=1 投继续等待 → all_voted、进入冷却；pending 更新带 cooldown_until_ms。
        let events = p
            .decide(2, 1, 1, VoteChoice::KeepWaiting, 46_000, 3)
            .unwrap();
        match votes(&events)[0] {
            VoteEvent::VoteResult(r) => {
                assert!(!r.forfeit);
                assert_eq!(r.early_closed_reason, Some(VoteEarlyCloseReason::AllVoted));
                assert_eq!(r.cooldown_until_ms, Some(76_000));
            }
            other => panic!("expected vote_result, got {other:?}"),
        }
        let msg = paused(&events)[0];
        assert_eq!(msg.pending[0].vote_round, 1);
        assert_eq!(msg.pending[0].cooldown_until_ms, Some(76_000));
        assert_eq!(msg.pending[0].vote_deadline_ms, None);
        assert!(p.game_paused());

        // 冷却期满后自动第 2 轮：paused 更新带上新的 vote_deadline_ms。
        let tick = p.tick(76_000, &players, 4);
        assert!(votes(&tick.events).iter().any(|e| matches!(
            e,
            VoteEvent::VoteStart(s) if s.vote_round == 2 && s.deadline_ms == 96_000
        )));
        let plist = paused(&tick.events);
        let msg = plist.last().unwrap();
        assert_eq!(msg.pending[0].vote_round, 2);
        assert_eq!(msg.pending[0].vote_deadline_ms, Some(96_000));

        // 投判负 → 唯一投票人 1/1 严格过半 → 事项移除 → resumed。
        let events = p.decide(2, 1, 2, VoteChoice::Forfeit, 77_000, 5).unwrap();
        assert!(matches!(&events[0], PauseEvent::Vote(VoteEvent::VoteResult(r)) if r.forfeit));
        assert_eq!(
            events.last(),
            Some(&PauseEvent::Resumed(Resumed { frame: 5 }))
        );
        assert!(!p.game_paused());
        assert!(p.pending_targets().is_empty());
    }

    #[test]
    fn relay_consent_pause_freezes_wait_vote_and_cooldown_timers() {
        let players = humans(&[1, 2]);
        let mut p = PauseCoordinator::new();
        p.on_disconnect(2, 45_000, 0, 1); // 等待截止 45_000

        // 40_000 进入中继同意暂停（上限 30 秒到 70_000）。
        assert!(p.relay_consent_begin(7, 40_000));
        assert!(!p.relay_consent_begin(8, 41_000));
        assert_eq!(p.relay_pause_request(), Some(7));
        assert!(p.game_paused());

        // 冻结期间即使墙钟越过原 45_000 截止，也不开投票、不产生事件。
        let frozen = p.tick(50_000, &players, 2);
        assert!(frozen.events.is_empty());
        assert_eq!(frozen.relay_consent_expired, None);
        assert!(p.tick(69_999, &players, 2).events.is_empty());

        // 70_000 达到 30 秒上限：先报告超时并解除冻结；逻辑时间仅从 40_000 → 40_000，
        // 等待截止顺延 30 秒到 75_000。
        let at_timeout = p.tick(70_000, &players, 3);
        assert_eq!(at_timeout.relay_consent_expired, Some(7));
        assert!(at_timeout.events.is_empty());
        assert_eq!(p.relay_pause_request(), None);
        assert!(p.game_paused()); // 中继暂停已解除，但掉线 pending 仍在，对局继续暂停
        assert_eq!(p.logical_now(70_000), 40_000);

        // 75_000 等待超时：投票窗口截止 = 逻辑 65_000 + 30_000 冻结偏移 = 95_000。
        let tick = p.tick(75_000, &players, 4);
        let s = votes(&tick.events)
            .into_iter()
            .find_map(|e| match e {
                VoteEvent::VoteStart(s) => Some(s.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(s.vote_round, 1);
        assert_eq!(s.deadline_ms, 95_000);
        let plist = paused(&tick.events);
        let msg = plist.last().unwrap();
        assert_eq!(msg.pending[0].vote_deadline_ms, Some(95_000));
        assert_eq!(msg.pending[0].deadline_ms, 75_000);

        // 投票中 pid=1 投继续等待：墙钟 85_000 对应逻辑 55_000，
        // 冷却逻辑截止 85_000，加冻结偏移 30_000 = 墙钟 115_000。
        let events = p
            .decide(2, 1, 1, VoteChoice::KeepWaiting, 85_000, 5)
            .unwrap();
        let cooldown = match votes(&events)[0] {
            VoteEvent::VoteResult(r) => r.cooldown_until_ms.unwrap(),
            other => panic!("expected vote_result, got {other:?}"),
        };
        assert_eq!(cooldown, 115_000);
        // 冷却期间再次进入中继暂停（10 秒后由候选回应解除），冷却不再流逝。
        assert!(p.relay_consent_begin(9, 90_000));
        let _ = p.relay_consent_end(100_000); // 冻结 10 秒，累计冻结 40 秒
        assert!(p.tick(124_999, &players, 6).events.is_empty());
        let tick = p.tick(125_000, &players, 7); // 原 115_000 + 10_000 = 125_000
        let s = votes(&tick.events)
            .into_iter()
            .find_map(|e| match e {
                VoteEvent::VoteStart(s) => Some(s),
                _ => None,
            })
            .unwrap();
        assert_eq!(s.vote_round, 2);
        assert_eq!(s.deadline_ms, 145_000);
    }

    #[test]
    fn relay_consent_end_caps_freeze_at_30s_and_roundtrip_keeps_pending_state() {
        let mut p = PauseCoordinator::new();
        p.on_disconnect(2, 45_000, 0, 1);
        assert_eq!(p.relay_consent_end(5_000), None);
        assert!(p.relay_consent_begin(11, 10_000));
        // 候选迟到 50 秒才回应：冻结封顶 30 秒，冻结总量不会超过 29_999 等边界。
        assert_eq!(p.relay_consent_end(60_000), Some(11));
        assert_eq!(p.logical_now(60_000), 30_000);
        assert_eq!(p.wall_offset(60_000), 30_000);
        assert!(p.game_paused()); // 掉线 pending 仍在

        // 已解除后再次 begin/end 正常累计。
        assert!(p.relay_consent_begin(12, 61_000));
        assert_eq!(p.relay_consent_end(66_000), Some(12));
        assert_eq!(p.logical_now(66_000), 31_000);
        assert_eq!(p.wall_offset(66_000), 35_000);

        // 中继暂停期间掉线：等待从解除后继续保留完整 wait_ms。
        assert!(p.relay_consent_begin(13, 70_000)); // 逻辑 35_000
        p.on_disconnect(3, 45_000, 71_000, 2); // 逻辑 35_000 + 45_000 = 80_000
        assert_eq!(p.reconnect_deadlines.get(&3), Some(&80_000));
        assert_eq!(p.relay_consent_end(80_000), Some(13)); // 冻结 10_000，累计 45_000
        assert_eq!(p.logical_now(80_000), 35_000);
        assert_eq!(p.wall_offset(80_000), 45_000);
        assert_eq!(p.reconnect_deadlines.get(&3), Some(&80_000));
    }
}
