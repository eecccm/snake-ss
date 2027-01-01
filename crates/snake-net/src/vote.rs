//! 对局内掉线超时投票状态机（纯离线、时间与玩家快照由调用方注入，无网络 IO）。
//!
//! 对应方案 R17 / R49 / R60–R62 / R81–R82 / R105 / R135 / R151 / R163、§8.3、§10.1、§10.2：
//! - 非主机玩家掉线先进入等待重连（`wait_ms` 由调用方按房间锁定配置 20~60 秒传入），期间对局暂停；
//!   等待超时后由其余**当前在线且未处于掉线等待中的真人**投票（AI 无票、不计入分母）；
//! - 每轮投票窗口固定 20 秒；所有有效投票人投完或“判负”票**严格过半**（`forfeit * 2 > eligible_count`）
//!   立即提前结束并广播 `vote_result`；窗口到期未投视为“继续等待”；
//! - “继续等待”后进入 30 秒冷却，冷却期满由主机自动开启下一轮 20 秒投票（无轮数上限）；
//! - 投票窗口内有效投票人掉线：立即从本轮 `eligible[]` 与分母剔除、其已投票作废并广播
//!   `vote_eligible_update`，随即重算：严格过半 → 判负；剩余全投完 → 继续等待并冷却；
//!   `eligible` 清空 → `vote_result(early_closed_reason=no_valid_voter)`、不进入冷却、保持暂停，
//!   待有投票权真人恢复在线后自动开启新一轮（被剔除者本轮内重连不回到当前轮，下一轮起参与）；
//! - 多人同时掉线各自独立事项/计时/投票；事项目标重连成功即关闭该事项并取消其冷却/待开启投票；
//! - `vote_request` 手动发起已取消，本模块不提供该入口。
//!
//! 边界：本模块只维护投票状态并生成 `vote_start` / `vote_eligible_update` / `vote_result` 消息体；
//! 不执行 `player_forfeit` 结算、不管理 `paused.pending[]` 广播、不处理中继同意暂停冻结（调用方
//! 可在冻结期间不推进时间/不调用 `tick`），也不做传输/落盘。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const VOTE_WINDOW_MS: u64 = 20_000;
pub const VOTE_COOLDOWN_MS: u64 = 30_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoteChoice {
    Forfeit,
    KeepWaiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoteEarlyCloseReason {
    AllVoted,
    Majority,
    NoValidVoter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoteRemovalReason {
    VoterDisconnected,
}

/// 投票人的只读房间快照（`is_human=false` 表示 AI，不参与投票也不计入分母）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VotePlayer {
    pub pid: u8,
    pub alive: bool,
    pub is_human: bool,
    pub online: bool,
}

/// 一名有投票权真人的一票（未投者 `choice=keep_waiting, voted=false`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoteBallot {
    pub voter_pid: u8,
    pub alive: bool,
    pub choice: VoteChoice,
    pub voted: bool,
}

/// `vote_start`：每轮投票窗口开始时广播。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoteStart {
    pub target_pid: u8,
    pub vote_round: u32,
    pub eligible: Vec<u8>,
    pub eligible_count: u32,
    pub deadline_ms: u64,
    pub frame: u64,
    /// 首轮由掉线超时触发为 `false`；冷却期满/无投票权恢复后的自动新轮为 `true`。
    pub auto: bool,
}

/// `vote_eligible_update`：窗口内有效投票人掉线被剔除时广播。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoteEligibleUpdate {
    pub target_pid: u8,
    pub vote_round: u32,
    pub eligible: Vec<u8>,
    pub eligible_count: u32,
    pub votes_received: u32,
    pub removed_pid: u8,
    pub reason: VoteRemovalReason,
    pub vote_deadline_ms: u64,
}

/// `vote_result`：本轮投票结束（判负/继续等待/超时/无有效投票人）时广播并写入录像事件流。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoteResult {
    pub target_pid: u8,
    pub vote_round: u32,
    /// 最终有效分母内每名投票人的票（未投者按继续等待展示，`voted=false`）。
    pub votes: Vec<VoteBallot>,
    pub eligible: Vec<u8>,
    pub eligible_count: u32,
    /// 窗口内掉线被剔除的投票人（票已作废，不再出现在 `votes`）。
    pub removed_voters: Vec<u8>,
    pub forfeit: bool,
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub early_closed_reason: Option<VoteEarlyCloseReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until_ms: Option<u64>,
}

/// 投票状态机产生的事件（调用方按协议广播/记录）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VoteEvent {
    VoteStart(VoteStart),
    VoteEligibleUpdate(VoteEligibleUpdate),
    VoteResult(VoteResult),
}

/// `decide` 被拒原因（与方案错误码对应：`already_voted` / `vote_closed` / `vote_cooldown`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoteError {
    NotPending,
    VoteClosed,
    AlreadyVoted,
    NotEligible,
    VoteCooldown,
}

/// 单个掉线事项的只读视图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoteMatterView {
    WaitingReconnect {
        deadline_ms: u64,
    },
    Voting {
        vote_round: u32,
        deadline_ms: u64,
        eligible: Vec<u8>,
        votes_received: u32,
    },
    Cooldown {
        vote_round: u32,
        cooldown_until_ms: u64,
    },
    WaitingForVoter {
        vote_round: u32,
    },
}

#[derive(Debug, Clone)]
enum Phase {
    WaitingReconnect {
        deadline_ms: u64,
    },
    Voting {
        deadline_ms: u64,
        eligible: Vec<u8>,
        alive: BTreeMap<u8, bool>,
        votes: BTreeMap<u8, VoteChoice>,
    },
    Cooldown {
        cooldown_until_ms: u64,
    },
    WaitingForVoter,
}

#[derive(Debug, Clone)]
struct Matter {
    target_pid: u8,
    /// 已开启的最后一轮编号（0 表示尚未开过投票）。
    round: u32,
    phase: Phase,
    removed_voters: Vec<u8>,
}

/// 掉线超时投票总状态机（多事项独立）。
#[derive(Debug, Default)]
pub struct VoteBoard {
    matters: Vec<Matter>,
}

impl VoteBoard {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一名玩家掉线并进入等待重连；重复调用返回 `false`。
    pub fn disconnect(&mut self, target_pid: u8, wait_ms: u64, now_ms: u64) -> bool {
        if self.is_pending(target_pid) {
            return false;
        }
        self.matters.push(Matter {
            target_pid,
            round: 0,
            phase: Phase::WaitingReconnect {
                deadline_ms: now_ms.saturating_add(wait_ms),
            },
            removed_voters: Vec::new(),
        });
        self.matters.sort_by_key(|m| m.target_pid);
        true
    }

    pub fn is_pending(&self, target_pid: u8) -> bool {
        self.matters.iter().any(|m| m.target_pid == target_pid)
    }

    pub fn has_pending(&self) -> bool {
        !self.matters.is_empty()
    }

    pub fn pending_targets(&self) -> Vec<u8> {
        self.matters.iter().map(|m| m.target_pid).collect()
    }

    pub fn view(&self, target_pid: u8) -> Option<VoteMatterView> {
        let m = self.matters.iter().find(|m| m.target_pid == target_pid)?;
        Some(match &m.phase {
            Phase::WaitingReconnect { deadline_ms } => VoteMatterView::WaitingReconnect {
                deadline_ms: *deadline_ms,
            },
            Phase::Voting {
                deadline_ms,
                eligible,
                votes,
                ..
            } => VoteMatterView::Voting {
                vote_round: m.round,
                deadline_ms: *deadline_ms,
                eligible: eligible.clone(),
                votes_received: votes.len() as u32,
            },
            Phase::Cooldown { cooldown_until_ms } => VoteMatterView::Cooldown {
                vote_round: m.round,
                cooldown_until_ms: *cooldown_until_ms,
            },
            Phase::WaitingForVoter => VoteMatterView::WaitingForVoter {
                vote_round: m.round,
            },
        })
    }

    /// 掉线者重连成功：关闭该事项并取消其冷却/待开启投票，返回是否存在该事项。
    /// 不修改其他事项当前轮次已经固定的 `eligible[]`（下一轮起才会纳入该玩家）。
    pub fn reconnected(&mut self, target_pid: u8) -> bool {
        let before = self.matters.len();
        self.matters.retain(|m| m.target_pid != target_pid);
        self.matters.len() != before
    }

    /// 推进计时器（等待重连超时、冷却期满自动开轮、投票窗口到期结算、无投票权恢复自动开轮）。
    pub fn tick(&mut self, now_ms: u64, players: &[VotePlayer], frame: u64) -> Vec<VoteEvent> {
        let mut events = Vec::new();
        for idx in 0..self.matters.len() {
            let phase = self.matters[idx].phase.clone();
            match phase {
                Phase::WaitingReconnect { deadline_ms } => {
                    if now_ms >= deadline_ms {
                        self.open_or_wait(idx, now_ms, players, frame, false, &mut events);
                    }
                }
                Phase::WaitingForVoter => {
                    if !self.eligible_for(idx, players).is_empty() {
                        self.open_or_wait(idx, now_ms, players, frame, true, &mut events);
                    }
                }
                Phase::Cooldown { cooldown_until_ms } => {
                    if now_ms >= cooldown_until_ms {
                        self.open_or_wait(idx, now_ms, players, frame, true, &mut events);
                    }
                }
                Phase::Voting { deadline_ms, .. } => {
                    if now_ms >= deadline_ms {
                        let ev = self.finish_round(idx, now_ms, true, None);
                        events.extend(ev);
                    }
                }
            }
        }
        events
    }

    /// 处理一条 `decide`（`choice: forfeit / keep_waiting`）。
    pub fn vote(
        &mut self,
        target_pid: u8,
        voter_pid: u8,
        vote_round: u32,
        choice: VoteChoice,
        now_ms: u64,
    ) -> Result<Vec<VoteEvent>, VoteError> {
        let idx = self
            .matters
            .iter()
            .position(|m| m.target_pid == target_pid)
            .ok_or(VoteError::VoteClosed)?;
        let Matter { round, phase, .. } = &self.matters[idx];
        let round = *round;
        match phase {
            // 冷却期只对“即将开启的下一轮”返回 vote_cooldown；已结束轮次的迟到票/重复票为 vote_closed。
            Phase::Cooldown { cooldown_until_ms }
                if now_ms < *cooldown_until_ms && vote_round == round.saturating_add(1) =>
            {
                return Err(VoteError::VoteCooldown);
            }
            Phase::Voting { deadline_ms, .. } if now_ms < *deadline_ms && vote_round == round => {}
            _ => return Err(VoteError::VoteClosed),
        }
        let Phase::Voting {
            deadline_ms,
            eligible,
            votes,
            ..
        } = &mut self.matters[idx].phase
        else {
            return Err(VoteError::VoteClosed);
        };
        if now_ms >= *deadline_ms {
            return Err(VoteError::VoteClosed);
        }
        if !eligible.contains(&voter_pid) {
            return Err(VoteError::NotEligible);
        }
        if votes.contains_key(&voter_pid) {
            return Err(VoteError::AlreadyVoted);
        }
        votes.insert(voter_pid, choice);

        let (eligible_count, votes_received, forfeit_votes) = match &self.matters[idx].phase {
            Phase::Voting {
                eligible, votes, ..
            } => (
                eligible.len(),
                votes.len(),
                votes
                    .values()
                    .filter(|c| **c == VoteChoice::Forfeit)
                    .count(),
            ),
            _ => unreachable!(),
        };

        if forfeit_votes * 2 > eligible_count {
            return Ok(self.finish_round(idx, now_ms, false, Some(VoteEarlyCloseReason::Majority)));
        }
        if votes_received == eligible_count {
            return Ok(self.finish_round(idx, now_ms, false, Some(VoteEarlyCloseReason::AllVoted)));
        }
        Ok(Vec::new())
    }

    /// 窗口内某有效投票人掉线：从所有进行中的投票轮剔除、作废其票、广播更新并立即重算。
    pub fn on_voter_disconnected(&mut self, voter_pid: u8, now_ms: u64) -> Vec<VoteEvent> {
        let mut events = Vec::new();
        let mut idx = 0;
        while idx < self.matters.len() {
            let in_round = match &mut self.matters[idx].phase {
                Phase::Voting {
                    deadline_ms,
                    eligible,
                    votes,
                    ..
                } => {
                    if now_ms >= *deadline_ms {
                        // 已到期尚未 tick：先按到期结算（到期票按未投继续等待）。
                        let ev = self.finish_round(idx, now_ms, true, None);
                        events.extend(ev);
                        None
                    } else {
                        let Some(pos) = eligible.iter().position(|p| *p == voter_pid) else {
                            idx += 1;
                            continue;
                        };
                        eligible.remove(pos);
                        votes.remove(&voter_pid);
                        let deadline = *deadline_ms;
                        let eligible_now = eligible.clone();
                        let votes_received = votes.len() as u32;
                        let round = self.matters[idx].round;
                        self.matters[idx].removed_voters.push(voter_pid);
                        events.push(VoteEvent::VoteEligibleUpdate(VoteEligibleUpdate {
                            target_pid: self.matters[idx].target_pid,
                            vote_round: round,
                            eligible: eligible_now.clone(),
                            eligible_count: eligible_now.len() as u32,
                            votes_received,
                            removed_pid: voter_pid,
                            reason: VoteRemovalReason::VoterDisconnected,
                            vote_deadline_ms: deadline,
                        }));
                        Some((eligible_now, votes_received))
                    }
                }
                _ => None,
            };
            let Some((eligible, votes_received)) = in_round else {
                idx += 1;
                continue;
            };
            if eligible.is_empty() {
                let ev =
                    self.finish_round(idx, now_ms, false, Some(VoteEarlyCloseReason::NoValidVoter));
                events.extend(ev);
                idx += 1;
                continue;
            }
            let forfeit_votes = match &self.matters[idx].phase {
                Phase::Voting { votes, .. } => votes
                    .values()
                    .filter(|c| **c == VoteChoice::Forfeit)
                    .count(),
                _ => 0,
            };
            if forfeit_votes * 2 > eligible.len() {
                let ev =
                    self.finish_round(idx, now_ms, false, Some(VoteEarlyCloseReason::Majority));
                events.extend(ev);
            } else if votes_received as usize == eligible.len() {
                let ev =
                    self.finish_round(idx, now_ms, false, Some(VoteEarlyCloseReason::AllVoted));
                events.extend(ev);
                idx += 1;
            } else {
                idx += 1;
            }
            // 判负/无有效投票人场景可能保留或移除事项，循环条件会重新检查长度。
        }
        events
    }

    /// 当前时刻是否应保持对局暂停（只要还有任何未决掉线事项即为 true）。
    pub fn paused(&self) -> bool {
        !self.matters.is_empty()
    }

    fn eligible_for(&self, idx: usize, players: &[VotePlayer]) -> Vec<(u8, bool)> {
        let target = self.matters[idx].target_pid;
        let mut out: Vec<(u8, bool)> = players
            .iter()
            .filter(|p| {
                p.is_human
                    && p.online
                    && p.pid != target
                    && !self.matters.iter().any(|m| m.target_pid == p.pid)
            })
            .map(|p| (p.pid, p.alive))
            .collect();
        out.sort_by_key(|(pid, _)| *pid);
        out.dedup_by_key(|(pid, _)| *pid);
        out
    }

    fn open_or_wait(
        &mut self,
        idx: usize,
        now_ms: u64,
        players: &[VotePlayer],
        frame: u64,
        auto: bool,
        events: &mut Vec<VoteEvent>,
    ) {
        let eligible_info = self.eligible_for(idx, players);
        if eligible_info.is_empty() {
            self.matters[idx].phase = Phase::WaitingForVoter;
            return;
        }
        let eligible: Vec<u8> = eligible_info.iter().map(|(pid, _)| *pid).collect();
        let alive: BTreeMap<u8, bool> = eligible_info.into_iter().collect();
        let deadline_ms = now_ms.saturating_add(VOTE_WINDOW_MS);
        self.matters[idx].round += 1;
        let vote_round = self.matters[idx].round;
        let target_pid = self.matters[idx].target_pid;
        self.matters[idx].phase = Phase::Voting {
            deadline_ms,
            eligible: eligible.clone(),
            alive,
            votes: BTreeMap::new(),
        };
        self.matters[idx].removed_voters.clear();
        events.push(VoteEvent::VoteStart(VoteStart {
            target_pid,
            vote_round,
            eligible_count: eligible.len() as u32,
            eligible,
            deadline_ms,
            frame,
            auto,
        }));
    }

    fn finish_round(
        &mut self,
        idx: usize,
        now_ms: u64,
        timed_out: bool,
        early: Option<VoteEarlyCloseReason>,
    ) -> Vec<VoteEvent> {
        let (target_pid, vote_round, eligible, alive, votes) = {
            let m = &self.matters[idx];
            let Phase::Voting {
                eligible,
                alive,
                votes,
                ..
            } = &m.phase
            else {
                return Vec::new();
            };
            (
                m.target_pid,
                m.round,
                eligible.clone(),
                alive.clone(),
                votes.clone(),
            )
        };
        let forfeit_votes = votes
            .values()
            .filter(|c| **c == VoteChoice::Forfeit)
            .count();
        let forfeit =
            early == Some(VoteEarlyCloseReason::Majority) && forfeit_votes * 2 > eligible.len();
        let no_valid_voter = early == Some(VoteEarlyCloseReason::NoValidVoter);

        let ballots: Vec<VoteBallot> = eligible
            .iter()
            .map(|pid| {
                let voted = votes.get(pid).copied();
                VoteBallot {
                    voter_pid: *pid,
                    alive: *alive.get(pid).unwrap_or(&false),
                    choice: voted.unwrap_or(VoteChoice::KeepWaiting),
                    voted: voted.is_some(),
                }
            })
            .collect();

        let cooldown_until_ms = if forfeit || no_valid_voter {
            None
        } else {
            Some(now_ms.saturating_add(VOTE_COOLDOWN_MS))
        };
        let result = VoteResult {
            target_pid,
            vote_round,
            votes: ballots,
            eligible_count: eligible.len() as u32,
            eligible,
            removed_voters: self.matters[idx].removed_voters.clone(),
            forfeit,
            timed_out,
            early_closed_reason: early,
            cooldown_until_ms,
        };

        if forfeit {
            self.matters.remove(idx);
        } else if no_valid_voter {
            self.matters[idx].phase = Phase::WaitingForVoter;
        } else {
            self.matters[idx].phase = Phase::Cooldown {
                cooldown_until_ms: cooldown_until_ms.unwrap_or(now_ms),
            };
        }
        vec![VoteEvent::VoteResult(result)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn humans(pids: &[u8], online: &[u8], alive: &[u8]) -> Vec<VotePlayer> {
        pids.iter()
            .map(|pid| VotePlayer {
                pid: *pid,
                alive: alive.contains(pid),
                is_human: true,
                online: online.contains(pid),
            })
            .collect()
    }

    fn starts(events: &[VoteEvent]) -> Vec<&VoteStart> {
        events
            .iter()
            .filter_map(|e| match e {
                VoteEvent::VoteStart(s) => Some(s),
                _ => None,
            })
            .collect()
    }

    fn results(events: &[VoteEvent]) -> Vec<&VoteResult> {
        events
            .iter()
            .filter_map(|e| match e {
                VoteEvent::VoteResult(r) => Some(r),
                _ => None,
            })
            .collect()
    }

    fn updates(events: &[VoteEvent]) -> Vec<&VoteEligibleUpdate> {
        events
            .iter()
            .filter_map(|e| match e {
                VoteEvent::VoteEligibleUpdate(u) => Some(u),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn single_voter_majority_early_close_and_vote_validation() {
        let mut board = VoteBoard::new();
        assert!(board.disconnect(2, 45_000, 1_000));
        assert!(!board.disconnect(2, 45_000, 1_100));
        assert!(board.paused());

        // 等待期未到不触发。
        let players = humans(&[1, 2, 3], &[1, 2, 3], &[1, 3]);
        assert!(board.tick(45_999, &players, 10).is_empty());

        // 等待超时：除目标 pid=2 外，在线真人只有 pid=1（AI pid=3 无票）。
        let players = vec![
            humans(&[1, 2], &[1, 2], &[1])[0],
            humans(&[1, 2], &[1, 2], &[1])[1],
            VotePlayer {
                pid: 3,
                alive: true,
                is_human: false,
                online: true,
            },
        ];
        let events = board.tick(46_000, &players, 11);
        let s = starts(&events);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].target_pid, 2);
        assert_eq!(s[0].vote_round, 1);
        assert_eq!(s[0].eligible, vec![1]);
        assert_eq!(s[0].eligible_count, 1);
        assert_eq!(s[0].deadline_ms, 66_000);
        assert_eq!(s[0].frame, 11);
        assert!(!s[0].auto);

        // 非 eligible、轮次不符均拒绝。
        assert_eq!(
            board.vote(2, 3, 1, VoteChoice::Forfeit, 47_000),
            Err(VoteError::NotEligible)
        );
        assert_eq!(
            board.vote(2, 1, 2, VoteChoice::Forfeit, 47_000),
            Err(VoteError::VoteClosed)
        );
        // 唯一投票人投“判负” → 1/1 严格过半，立即提前结束。
        let events = board.vote(2, 1, 1, VoteChoice::Forfeit, 47_000).unwrap();
        let r = results(&events);
        assert_eq!(r.len(), 1);
        assert!(r[0].forfeit);
        assert!(!r[0].timed_out);
        assert_eq!(
            r[0].early_closed_reason,
            Some(VoteEarlyCloseReason::Majority)
        );
        assert_eq!(r[0].eligible_count, 1);
        assert_eq!(r[0].cooldown_until_ms, None);
        assert_eq!(
            r[0].votes,
            vec![VoteBallot {
                voter_pid: 1,
                alive: true,
                choice: VoteChoice::Forfeit,
                voted: true,
            }]
        );
        assert!(!board.is_pending(2));
        assert!(!board.paused());
        assert_eq!(
            board.vote(2, 1, 1, VoteChoice::KeepWaiting, 47_100),
            Err(VoteError::VoteClosed)
        );
    }

    #[test]
    fn strict_majority_all_voted_and_cooldown_auto_round() {
        let players = humans(&[1, 2, 3, 4], &[1, 2, 3, 4], &[1, 3, 4]);
        let mut board = VoteBoard::new();
        board.disconnect(2, 45_000, 0);
        let start = board.tick(45_000, &players, 1);
        let s = starts(&start);
        assert_eq!(s[0].eligible, vec![1, 3, 4]);
        assert_eq!(s[0].eligible_count, 3);

        // 一张判负票占 1/3 未严格过半；重复投票拒绝；继续等票不判负。
        assert_eq!(
            board
                .vote(2, 1, 1, VoteChoice::Forfeit, 46_000)
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            board.vote(2, 1, 1, VoteChoice::KeepWaiting, 46_100),
            Err(VoteError::AlreadyVoted)
        );
        assert_eq!(
            board
                .vote(2, 3, 1, VoteChoice::KeepWaiting, 46_200)
                .unwrap()
                .len(),
            0
        );
        // 第三人投完 → 全部有效投票人已投，继续等待并进入 30 秒冷却。
        let events = board
            .vote(2, 4, 1, VoteChoice::KeepWaiting, 46_300)
            .unwrap();
        let r = results(&events);
        assert_eq!(
            r[0].early_closed_reason,
            Some(VoteEarlyCloseReason::AllVoted)
        );
        assert!(!r[0].forfeit);
        assert!(!r[0].timed_out);
        assert_eq!(r[0].cooldown_until_ms, Some(76_300));
        assert_eq!(r[0].eligible_count, 3);

        // 冷却期内拒绝投票；未到冷却期不自动开新轮。
        assert_eq!(
            board.vote(2, 1, 2, VoteChoice::Forfeit, 47_000),
            Err(VoteError::VoteCooldown)
        );
        assert!(board.tick(76_299, &players, 2).is_empty());
        assert!(matches!(
            board.view(2),
            Some(VoteMatterView::Cooldown { vote_round: 1, .. })
        ));

        // 冷却期满自动开启第 2 轮（20 秒窗口，auto=true）。
        let events = board.tick(76_300, &players, 3);
        let s = starts(&events);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].vote_round, 2);
        assert!(s[0].auto);
        assert_eq!(s[0].deadline_ms, 96_300);

        // 3 人中 2 票判负（2*2 > 3）→ 提前过半判负。
        assert!(
            board
                .vote(2, 1, 2, VoteChoice::Forfeit, 77_000)
                .unwrap()
                .is_empty()
        );
        let events = board.vote(2, 4, 2, VoteChoice::Forfeit, 77_100).unwrap();
        let r = results(&events);
        assert!(r[0].forfeit);
        assert_eq!(
            r[0].early_closed_reason,
            Some(VoteEarlyCloseReason::Majority)
        );
        assert!(!board.is_pending(2));
    }

    #[test]
    fn timeout_counts_unvoted_as_keep_waiting_and_enters_cooldown() {
        // pid=1 存活，pid=3 已死亡但在线仍有投票权（投票与存活状态等权）。
        let players = humans(&[1, 2, 3], &[1, 2, 3], &[1]);
        let mut board = VoteBoard::new();
        board.disconnect(2, 45_000, 0);
        let _ = board.tick(45_000, &players, 5);
        assert!(
            board
                .vote(2, 1, 1, VoteChoice::Forfeit, 46_000)
                .unwrap()
                .is_empty()
        );

        // 20 秒到期：未投的 pid=3 视为继续等待，1/2 不严格过半 → continue + 30s 冷却。
        let events = board.tick(65_000, &players, 9);
        let r = results(&events);
        assert_eq!(r.len(), 1);
        assert!(!r[0].forfeit);
        assert!(r[0].timed_out);
        assert_eq!(r[0].early_closed_reason, None);
        assert_eq!(r[0].eligible_count, 2);
        assert_eq!(r[0].cooldown_until_ms, Some(95_000));
        let votes = &r[0].votes;
        assert!(
            votes
                .iter()
                .any(|b| b.voter_pid == 1 && b.voted && b.choice == VoteChoice::Forfeit)
        );
        // pid=3 的 alive=false 来自回合初始快照；到点未投按继续等待展示。
        assert!(votes.iter().any(|b| {
            b.voter_pid == 3 && !b.voted && b.choice == VoteChoice::KeepWaiting && !b.alive
        }));

        // 到期后直接投票被拒（窗口已关，等待 tick 开下一轮）。
        assert_eq!(
            board.vote(2, 3, 1, VoteChoice::KeepWaiting, 65_100),
            Err(VoteError::VoteClosed)
        );
        // 冷却期满自动下一轮，窗口重新从当前时刻起 20 秒。
        let events = board.tick(95_000, &players, 10);
        let s = starts(&events);
        assert_eq!(s[0].vote_round, 2);
        assert_eq!(s[0].deadline_ms, 115_000);
        assert!(s[0].auto);
    }

    #[test]
    fn voter_disconnect_prunes_votes_and_recalculates() {
        // 场景 A：3 人轮，某投票人掉线后票作废并广播 update；剩余全投完 → 继续等待并冷却。
        let players = humans(&[1, 2, 3, 4], &[1, 2, 3, 4], &[1, 3, 4]);
        let mut board = VoteBoard::new();
        board.disconnect(2, 45_000, 0);
        let _ = board.tick(45_000, &players, 1);
        board.vote(2, 1, 1, VoteChoice::Forfeit, 46_000).unwrap();
        board
            .vote(2, 4, 1, VoteChoice::KeepWaiting, 46_100)
            .unwrap();
        // pid=1 掉线：其判负票作废，剩余 [3,4]，已投 1（4 的继续等待），未过半且未全投。
        let events = board.on_voter_disconnected(1, 46_200);
        let u = updates(&events);
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].removed_pid, 1);
        assert_eq!(u[0].eligible, vec![3, 4]);
        assert_eq!(u[0].eligible_count, 2);
        assert_eq!(u[0].votes_received, 1);
        assert_eq!(u[0].reason, VoteRemovalReason::VoterDisconnected);
        assert_eq!(u[0].vote_deadline_ms, 65_000);
        assert!(results(&events).is_empty());
        // 被剔除者本轮重连不回到当前轮：即使玩家快照恢复在线，当前 eligible 仍只有 [3,4]。
        let players_with_1 = humans(&[1, 2, 3, 4], &[1, 2, 3, 4], &[1, 3, 4]);
        let events = board.tick(46_300, &players_with_1, 2);
        assert!(events.is_empty());

        // pid=3 投继续等待 → 剩余全部已投 → 提前结束继续等待并冷却。
        let events = board
            .vote(2, 3, 1, VoteChoice::KeepWaiting, 46_400)
            .unwrap();
        let r = results(&events);
        assert_eq!(
            r[0].early_closed_reason,
            Some(VoteEarlyCloseReason::AllVoted)
        );
        assert!(!r[0].forfeit);
        assert_eq!(r[0].removed_voters, vec![1]);
        assert_eq!(r[0].eligible, vec![3, 4]);
        assert_eq!(r[0].eligible_count, 2);

        // 下一轮起 pid=1 才重新参与（pid=1 已重连恢复在线，目标 2 仍 pending）。
        assert!(board.is_pending(2));
        let events = board.tick(76_400, &players_with_1, 3);
        let s = starts(&events);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].vote_round, 2);
        assert_eq!(s[0].eligible, vec![1, 3, 4]);
        assert!(s[0].auto);
    }

    #[test]
    fn no_valid_voter_stays_paused_without_cooldown_and_restarts_when_voter_returns() {
        let players = humans(&[1, 2], &[1, 2], &[1]);
        let mut board = VoteBoard::new();
        board.disconnect(2, 45_000, 0);
        let events = board.tick(45_000, &players, 1);
        assert_eq!(starts(&events)[0].eligible, vec![1]);

        // pid=1 投完前掉线 → 本轮无有效投票人：结束、不冷却、事项保留且保持暂停。
        let events = board.on_voter_disconnected(1, 46_000);
        let u = updates(&events);
        assert_eq!(u[0].eligible_count, 0);
        let r = results(&events);
        assert_eq!(
            r[0].early_closed_reason,
            Some(VoteEarlyCloseReason::NoValidVoter)
        );
        assert!(!r[0].forfeit);
        assert_eq!(r[0].cooldown_until_ms, None);
        assert!(board.is_pending(2));
        assert!(board.paused());
        assert!(matches!(
            board.view(2),
            Some(VoteMatterView::WaitingForVoter { vote_round: 1 })
        ));

        // 没有在线真人时不自动开轮（pid=1 仍处于掉线快照）。
        let players_1_offline = humans(&[1, 2], &[2], &[1]);
        assert!(board.tick(60_000, &players_1_offline, 2).is_empty());

        // pid=1 恢复在线 → 自动开启新一轮（round=2，auto=true，20 秒窗口）。
        let players_back = humans(&[1, 2], &[1, 2], &[1]);
        let events = board.tick(60_001, &players_back, 3);
        let s = starts(&events);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].vote_round, 2);
        assert!(s[0].auto);
        assert_eq!(s[0].deadline_ms, 80_001);
    }

    #[test]
    fn multi_pending_independent_and_reconnect_current_round_exclusion() {
        let players = humans(&[1, 2, 3, 4], &[1, 2, 3, 4], &[1, 4]);
        let mut board = VoteBoard::new();
        board.disconnect(2, 45_000, 0);
        board.disconnect(3, 45_000, 0);
        assert_eq!(board.pending_targets(), vec![2, 3]);

        let events = board.tick(45_000, &players, 1);
        let s = starts(&events);
        assert_eq!(s.len(), 2);
        // 各事项只排除自己：目标 2 的 eligible 为 [1,4]，目标 3 也是 [1,4]（另一 pending 不在分母）。
        assert_eq!(s[0].target_pid, 2);
        assert_eq!(s[0].eligible, vec![1, 4]);
        assert_eq!(s[1].target_pid, 3);
        assert_eq!(s[1].eligible, vec![1, 4]);

        // 目标 3 重连：关闭目标 3 事项，不影响目标 2 的当前轮 eligible/截止时间。
        assert!(board.reconnected(3));
        assert!(!board.reconnected(3));
        assert!(board.is_pending(2));
        let players_3_back = humans(&[1, 2, 3, 4], &[1, 2, 3, 4], &[1, 3, 4]);
        let events = board.tick(46_000, &players_3_back, 2);
        assert!(events.is_empty());
        assert!(matches!(
            board.view(2),
            Some(VoteMatterView::Voting { eligible, .. }) if eligible == vec![1, 4]
        ));

        // 全员投完进入冷却；冷却期满下一轮才纳入重连的 pid=3。
        board
            .vote(2, 1, 1, VoteChoice::KeepWaiting, 47_000)
            .unwrap();
        let events = board
            .vote(2, 4, 1, VoteChoice::KeepWaiting, 47_100)
            .unwrap();
        assert_eq!(
            results(&events)[0].early_closed_reason,
            Some(VoteEarlyCloseReason::AllVoted)
        );
        let events = board.tick(77_100, &players_3_back, 3);
        let s = starts(&events);
        assert_eq!(s[0].vote_round, 2);
        assert_eq!(s[0].eligible, vec![1, 3, 4]);
        assert!(s[0].auto);
    }

    #[test]
    fn no_human_voter_initial_timeout_waits_then_auto_starts() {
        let ai_only = vec![VotePlayer {
            pid: 3,
            alive: true,
            is_human: false,
            online: true,
        }];
        let mut board = VoteBoard::new();
        board.disconnect(2, 45_000, 0);
        let events = board.tick(45_000, &ai_only, 1);
        assert!(events.is_empty());
        assert!(matches!(
            board.view(2),
            Some(VoteMatterView::WaitingForVoter { vote_round: 0 })
        ));
        assert!(board.paused());

        // 唯一真人 pid=1 上线（非 pending）→ 自动开启首轮。
        let players = humans(&[1], &[1], &[1]);
        let events = board.tick(50_000, &players, 2);
        let s = starts(&events);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].vote_round, 1);
        assert!(s[0].auto);
        assert_eq!(s[0].eligible, vec![1]);
        assert_eq!(s[0].deadline_ms, 70_000);
    }
}
