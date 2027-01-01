//! 被提前释放观众的恢复与 FIFO 优先等待队列（纯离线状态机，无网络 IO）。
//!
//! 对应方案 v6.3 Q8 B / v6.4 Q3–Q6、R192 / R203 / R204：
//! - `release_spectator` 保留原观战 `rejoin_token` 到其原 `expires_at_ms`；本模块记录被释放
//!   观众的 `sid/name/device_id/token_expires_at`，不占观战名额；
//! - 持令牌回来时：等待大厅或允许中途观战且席位未满 → 立即恢复原 `sid`（`reason=rejoin`）；
//!   已开局且 `allow_midgame_spectate=false` → 进入观战等待态（`waiting_next_lobby=true`，不占位，
//!   等 `return_lobby` 自动恢复，`reason=next_lobby`）；原席已满 → 进入 FIFO 优先等待队列
//!   （不占名额，`reason=seat_full`），有观众离开空出位置时按入队顺序自动恢复原 `sid`
//!   （`reason=wait_queue`）；
//! - 恢复统一标记 `network_reconnect=true`（调用方按同设备同身份掉线重连补发等待大厅最近 40 条）；
//!   `SpectatorRestored.lobby_backfilled` 在等待大厅恢复时预置为 `true`，若聊天层实际无缓冲/关闭
//!   大厅频道，由调用方回填为 `false`；
//! - token 到期边界 `now_ms >= token_expires_at` 即过期：待重连记录静默移除，已入队记录产生
//!   `spectator_wait_cancelled(reason=token_expired)`；主动取消/退出分别产生 `cancelled`/`left`；
//! - 本模块不管理 `Lobby` 观战席、不改大厅成员列表、不做 token 签验/网络传输，也不决定
//!   `spectator_left(reason=host_released_disconnected)` 的广播；与 `RejoinBook`/`RoomSession`
//!   的接线由上层完成。

use crate::lobby::RoomPhase;
use crate::messages::{
    SpectatorQueued, SpectatorRestoreReason, SpectatorRestored, SpectatorWaitCancelReason,
    SpectatorWaitCancelled,
};

/// 队列操作失败原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueError {
    /// 记录令牌已过期（`now_ms >= expires_at_ms`），不会入队。
    TokenExpired,
    /// 同一 `sid` 已在释放/等待记录中。
    AlreadyTracked,
}

/// 一次持原令牌回来的裁决结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RejoinDecision {
    /// 可立即恢复原 `sid`（席位可用或回到等待大厅）；`reason=rejoin` 或 `wait_queue`。
    RestoreNow {
        restored: SpectatorRestored,
        network_reconnect: bool,
        lobby_backfilled: bool,
    },
    /// 原席已满或禁中途观战，进入优先等待队列。
    Queued(SpectatorQueued),
    /// 令牌已过期并移出记录（调用方按新观众规则处理）。
    Expired,
    /// 未找到记录或与设备不匹配（不修改已有记录）。
    Invalid,
}

/// 席位变化/回到等待大厅触发的队列事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueEvent {
    Restored(SpectatorRestored),
    WaitCancelled(SpectatorWaitCancelled),
}

/// 对外只读快照（不暴露内部排序序号）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueEntrySnapshot {
    pub sid: u32,
    pub name: String,
    pub device_id: String,
    pub token_expires_at: u64,
    pub released_at_ms: u64,
    pub queued: bool,
    /// 1 起始 FIFO 位置；尚未重新连接入队时为 `None`。
    pub position: Option<u32>,
    pub waiting_next_lobby: bool,
}

#[derive(Debug, Clone)]
struct QueuedState {
    seq: u64,
    waiting_next_lobby: bool,
}

#[derive(Debug, Clone)]
struct Entry {
    sid: u32,
    name: String,
    device_id: String,
    token_expires_at: u64,
    released_at_ms: u64,
    queued: Option<QueuedState>,
}

/// 被提前释放观众的恢复/等待队列。
#[derive(Debug, Default)]
pub struct SpectatorQueue {
    entries: Vec<Entry>,
    next_seq: u64,
}

impl SpectatorQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// `release_spectator` 成功后登记被释放观众（保留原观战令牌至 `token_expires_at_ms`）。
    pub fn release(
        &mut self,
        sid: u32,
        device_id: impl Into<String>,
        name: impl Into<String>,
        token_expires_at_ms: u64,
        now_ms: u64,
    ) -> Result<(), QueueError> {
        if now_ms >= token_expires_at_ms {
            return Err(QueueError::TokenExpired);
        }
        if self.entries.iter().any(|e| e.sid == sid) {
            return Err(QueueError::AlreadyTracked);
        }
        self.entries.push(Entry {
            sid,
            name: name.into(),
            device_id: device_id.into(),
            token_expires_at: token_expires_at_ms,
            released_at_ms: now_ms,
            queued: None,
        });
        Ok(())
    }

    /// 持原 `rejoin_token`（这里只校验 sid/device 绑定）回来。
    ///
    /// `occupied` 为当前在线/占席的观战人数，`max_spectators` 为配置上限。
    /// 重复请求：未入队则按首次裁决；已入队则返回当前排队位置，或在出现空位/回大厅后恢复。
    #[allow(clippy::too_many_arguments)]
    pub fn request_rejoin(
        &mut self,
        sid: u32,
        device_id: &str,
        now_ms: u64,
        phase: RoomPhase,
        allow_midgame_spectate: bool,
        occupied: u8,
        max_spectators: u8,
    ) -> RejoinDecision {
        let Some(idx) = self.entries.iter().position(|e| e.sid == sid) else {
            return RejoinDecision::Invalid;
        };
        if self.entries[idx].device_id != device_id {
            return RejoinDecision::Invalid;
        }
        if now_ms >= self.entries[idx].token_expires_at {
            self.entries.remove(idx);
            return RejoinDecision::Expired;
        }

        let was_queued = self.entries[idx].queued.is_some();
        let waiting_next_lobby = self.entries[idx]
            .queued
            .as_ref()
            .is_some_and(|q| q.waiting_next_lobby);
        let in_lobby = phase == RoomPhase::Lobby;
        let blocked_by_midgame = phase == RoomPhase::Playing && !allow_midgame_spectate;
        let seat_free = occupied < max_spectators;

        // 已标记只能等本局结束回大厅的记录，在对局中不恢复；其他情况有位置即可恢复。
        let eligible_to_restore =
            if in_lobby || (phase == RoomPhase::Playing && allow_midgame_spectate) {
                !waiting_next_lobby || in_lobby
            } else {
                false
            };

        if eligible_to_restore && seat_free {
            let entry = self.entries.remove(idx);
            let reason = if was_queued {
                SpectatorRestoreReason::WaitQueue
            } else {
                SpectatorRestoreReason::Rejoin
            };
            let lobby_backfilled = in_lobby;
            return RejoinDecision::RestoreNow {
                restored: SpectatorRestored::new(
                    entry.sid,
                    entry.name,
                    entry.sid,
                    reason,
                    lobby_backfilled,
                ),
                network_reconnect: true,
                lobby_backfilled,
            };
        }

        let want_next_lobby = blocked_by_midgame;
        if was_queued {
            // 已在队列中：重复请求不改变入队顺序；若禁令状态变化则更新等待标记。
            if let Some(q) = self.entries[idx].queued.as_mut() {
                q.waiting_next_lobby = q.waiting_next_lobby || want_next_lobby;
            }
        } else {
            let seq = self.next_seq;
            self.next_seq += 1;
            self.entries[idx].queued = Some(QueuedState {
                seq,
                waiting_next_lobby: want_next_lobby,
            });
        }
        let position = self.position(sid).unwrap_or(1);
        let waiting_next_lobby_now = self.entries[idx]
            .queued
            .as_ref()
            .is_some_and(|q| q.waiting_next_lobby);
        RejoinDecision::Queued(SpectatorQueued::new(
            sid,
            position,
            self.entries[idx].token_expires_at,
            waiting_next_lobby_now,
        ))
    }

    /// 观战席空出时调用：先把过期入队记录转为 `wait_cancelled(token_expired)`，
    /// 再按 FIFO 在允许观战的阶段逐一恢复原 `sid`，直到席位用尽或队列为空。
    ///
    /// 对局中且 `allow_midgame_spectate=false` 时只清理过期记录，不恢复任何等待态记录。
    pub fn on_slot_freed(
        &mut self,
        now_ms: u64,
        phase: RoomPhase,
        allow_midgame_spectate: bool,
        occupied: u8,
        max_spectators: u8,
    ) -> Vec<QueueEvent> {
        let mut events = self.expire(now_ms);
        if phase == RoomPhase::Playing && !allow_midgame_spectate {
            return events;
        }
        let mut occupied = occupied;
        loop {
            if occupied >= max_spectators {
                break;
            }
            let Some(idx) = self.next_restorable(phase) else {
                break;
            };
            let entry = self.entries.remove(idx);
            events.push(QueueEvent::Restored(SpectatorRestored::new(
                entry.sid,
                entry.name,
                entry.sid,
                SpectatorRestoreReason::WaitQueue,
                phase == RoomPhase::Lobby,
            )));
            occupied += 1;
        }
        events
    }

    /// 本局结束回到等待大厅：先清理过期记录，再按 FIFO 自动恢复所有等待态/排队记录，
    /// 直到席位用尽；`waiting_next_lobby` 记录以 `reason=next_lobby` 恢复，排空后剩余记录
    /// 转为普通 `seat_full` 队列（`waiting_next_lobby=false`），可等待后续空位恢复。
    pub fn on_return_lobby(
        &mut self,
        now_ms: u64,
        occupied: u8,
        max_spectators: u8,
    ) -> Vec<QueueEvent> {
        let mut events = self.expire(now_ms);
        let mut occupied = occupied;
        while occupied < max_spectators {
            let Some(idx) = self.next_restorable(RoomPhase::Lobby) else {
                break;
            };
            let entry = self.entries.remove(idx);
            let reason = if entry.queued.as_ref().is_some_and(|q| q.waiting_next_lobby) {
                SpectatorRestoreReason::NextLobby
            } else {
                SpectatorRestoreReason::WaitQueue
            };
            events.push(QueueEvent::Restored(SpectatorRestored::new(
                entry.sid, entry.name, entry.sid, reason, true,
            )));
            occupied += 1;
        }
        // 已回到大厅但席位仍满：剩余的“等下一局大厅”标记失效，转为普通满席排队。
        for entry in &mut self.entries {
            if let Some(q) = entry.queued.as_mut() {
                q.waiting_next_lobby = false;
            }
        }
        events
    }

    /// 主动取消或主动退出等待：匹配设备时移除记录；仅已入队记录返回 `wait_cancelled`。
    pub fn cancel(
        &mut self,
        sid: u32,
        device_id: &str,
        reason: SpectatorWaitCancelReason,
        _now_ms: u64,
    ) -> Option<SpectatorWaitCancelled> {
        let idx = self
            .entries
            .iter()
            .position(|e| e.sid == sid && e.device_id == device_id)?;
        let entry = self.entries.remove(idx);
        if entry.queued.is_some() {
            // 取消/退出由调用方显式给出原因；允许 TokenExpired 仅用于统一接口。
            return Some(SpectatorWaitCancelled::new(entry.sid, reason));
        }
        None
    }

    /// 清理所有过期记录：待重连未入队记录静默移除；已入队记录产生 `token_expired`。
    pub fn expire(&mut self, now_ms: u64) -> Vec<QueueEvent> {
        let mut events = Vec::new();
        let mut kept = Vec::with_capacity(self.entries.len());
        for entry in self.entries.drain(..) {
            if now_ms >= entry.token_expires_at {
                if entry.queued.is_some() {
                    events.push(QueueEvent::WaitCancelled(SpectatorWaitCancelled::new(
                        entry.sid,
                        SpectatorWaitCancelReason::TokenExpired,
                    )));
                }
            } else {
                kept.push(entry);
            }
        }
        self.entries = kept;
        events
    }

    /// 同一设备以新观众身份重新加入时，清理旧被释放/排队记录，避免旧令牌日后重复恢复。
    pub fn forget_device(&mut self, device_id: &str) -> Vec<u32> {
        let mut removed = Vec::new();
        self.entries.retain(|e| {
            if e.device_id == device_id {
                removed.push(e.sid);
                false
            } else {
                true
            }
        });
        removed
    }

    /// 当前 1 起始 FIFO 位置（仅已入队记录）。
    pub fn position(&self, sid: u32) -> Option<u32> {
        let mut queued: Vec<(u64, u32)> = self
            .entries
            .iter()
            .filter_map(|e| e.queued.as_ref().map(|q| (q.seq, e.sid)))
            .collect();
        queued.sort_by_key(|(seq, _)| *seq);
        queued
            .iter()
            .position(|(_, s)| *s == sid)
            .map(|i| i as u32 + 1)
    }

    pub fn get(&self, sid: u32) -> Option<QueueEntrySnapshot> {
        let entry = self.entries.iter().find(|e| e.sid == sid)?;
        Some(QueueEntrySnapshot {
            sid: entry.sid,
            name: entry.name.clone(),
            device_id: entry.device_id.clone(),
            token_expires_at: entry.token_expires_at,
            released_at_ms: entry.released_at_ms,
            queued: entry.queued.is_some(),
            position: self.position(sid),
            waiting_next_lobby: entry.queued.as_ref().is_some_and(|q| q.waiting_next_lobby),
        })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 已入队（含 `waiting_next_lobby`）记录数。
    pub fn queued_len(&self) -> usize {
        self.entries.iter().filter(|e| e.queued.is_some()).count()
    }

    /// 仅登记被释放、尚未重连入队记录数。
    pub fn pending_reconnect_len(&self) -> usize {
        self.entries.iter().filter(|e| e.queued.is_none()).count()
    }

    fn next_restorable(&self, phase: RoomPhase) -> Option<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                let Some(q) = e.queued.as_ref() else {
                    return false;
                };
                if phase == RoomPhase::Lobby {
                    true
                } else {
                    !q.waiting_next_lobby
                }
            })
            .min_by_key(|(_, e)| e.queued.as_ref().map(|q| q.seq).unwrap_or(u64::MAX))
            .map(|(i, _)| i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::{SpectatorQueueReason, SpectatorWaitCancelReason as CancelReason};

    fn released_free_seat(queue: &mut SpectatorQueue) {
        queue.release(3, "dev-s3", "观众三", 10_000, 1_000).unwrap();
    }

    #[test]
    fn release_and_rejoin_free_seat_restores_original_sid_with_backfill_flag() {
        let mut q = SpectatorQueue::new();
        released_free_seat(&mut q);
        assert_eq!(q.pending_reconnect_len(), 1);
        assert_eq!(q.queued_len(), 0);

        let decision = q.request_rejoin(3, "dev-s3", 2_000, RoomPhase::Lobby, true, 1, 6);
        match decision {
            RejoinDecision::RestoreNow {
                restored,
                network_reconnect,
                lobby_backfilled,
            } => {
                assert_eq!(restored.sid, 3);
                assert_eq!(restored.original_sid, 3);
                assert_eq!(restored.name, "观众三");
                assert_eq!(restored.reason, SpectatorRestoreReason::Rejoin);
                assert!(restored.lobby_backfilled);
                assert!(network_reconnect);
                assert!(lobby_backfilled);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(q.is_empty());

        // 对局中允许中途观战且有席位：立即恢复但不预置大厅补发。
        q.release(4, "dev-s4", "观众四", 10_000, 1_000).unwrap();
        match q.request_rejoin(4, "dev-s4", 2_000, RoomPhase::Playing, true, 0, 2) {
            RejoinDecision::RestoreNow {
                restored,
                lobby_backfilled,
                ..
            } => {
                assert_eq!(restored.reason, SpectatorRestoreReason::Rejoin);
                assert!(!restored.lobby_backfilled);
                assert!(!lobby_backfilled);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn full_seats_queue_fifo_and_slot_freed_restores_in_order() {
        let mut q = SpectatorQueue::new();
        q.release(3, "dev-s3", "观众三", 20_000, 1_000).unwrap();
        q.release(5, "dev-s5", "观众五", 20_000, 1_100).unwrap();

        // 两人在满席时先后回来，按到达顺序排队。
        let d3 = q.request_rejoin(3, "dev-s3", 2_000, RoomPhase::Lobby, true, 1, 1);
        let q3 = match d3 {
            RejoinDecision::Queued(q) => q,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(q3.sid, 3);
        assert_eq!(q3.position, 1);
        assert_eq!(q3.reason, SpectatorQueueReason::SeatFull);
        assert_eq!(q3.token_expires_at, 20_000);
        assert_eq!(q3.waiting_next_lobby, None);

        let q5 = match q.request_rejoin(5, "dev-s5", 2_100, RoomPhase::Lobby, true, 1, 1) {
            RejoinDecision::Queued(q) => q,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(q5.position, 2);
        assert_eq!(q.queued_len(), 2);
        assert_eq!(q.position(3), Some(1));
        assert_eq!(q.position(5), Some(2));

        // 重复请求不改变入队顺序。
        let again = q.request_rejoin(3, "dev-s3", 2_200, RoomPhase::Lobby, true, 1, 1);
        assert!(matches!(again, RejoinDecision::Queued(q) if q.position == 1));

        // 空出一席：只恢复最早入队的 sid=3，sid=5 顺位变 1。
        let events = q.on_slot_freed(2_300, RoomPhase::Lobby, true, 0, 1);
        assert_eq!(events.len(), 1);
        match &events[0] {
            QueueEvent::Restored(r) => {
                assert_eq!(r.sid, 3);
                assert_eq!(r.original_sid, 3);
                assert_eq!(r.reason, SpectatorRestoreReason::WaitQueue);
                assert!(r.lobby_backfilled);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(q.position(5), Some(1));
        assert_eq!(q.position(3), None);

        // 再空出一席：恢复 sid=5。
        let events = q.on_slot_freed(2_400, RoomPhase::Lobby, true, 0, 1);
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], QueueEvent::Restored(r) if r.sid == 5));
        assert!(q.is_empty());
    }

    #[test]
    fn midgame_disabled_waits_next_lobby_and_restores_on_return_lobby() {
        let mut q = SpectatorQueue::new();
        q.release(3, "dev-s3", "观众三", 20_000, 1_000).unwrap();
        q.release(4, "dev-s4", "观众四", 20_000, 1_100).unwrap();

        // 已开局且禁止中途观战：即使席位空也进入等待态，不占席。
        let queued = match q.request_rejoin(3, "dev-s3", 2_000, RoomPhase::Playing, false, 0, 2) {
            RejoinDecision::Queued(q) => q,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(queued.position, 1);
        assert_eq!(queued.waiting_next_lobby, Some(true));
        assert_eq!(q.queued_len(), 1);

        // 对局中即使空位出现也不恢复 waiting_next_lobby 记录。
        let events = q.on_slot_freed(2_100, RoomPhase::Playing, false, 0, 2);
        assert!(events.is_empty());
        assert_eq!(q.position(3), Some(1));

        // 第二人满席进入同队列，位置 2。
        let q4 = match q.request_rejoin(4, "dev-s4", 2_200, RoomPhase::Playing, false, 0, 2) {
            RejoinDecision::Queued(q) => q,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(q4.position, 2);

        // 回到等待大厅：容量只有 1，FIFO 先恢复 sid=3（next_lobby），sid=4 留队并清除等待标记。
        let events = q.on_return_lobby(3_000, 0, 1);
        assert_eq!(events.len(), 1);
        match &events[0] {
            QueueEvent::Restored(r) => {
                assert_eq!(r.sid, 3);
                assert_eq!(r.reason, SpectatorRestoreReason::NextLobby);
                assert!(r.lobby_backfilled);
            }
            other => panic!("unexpected {other:?}"),
        }
        let snap = q.get(4).unwrap();
        assert!(snap.queued);
        assert_eq!(snap.position, Some(1));
        assert!(!snap.waiting_next_lobby);

        // 大厅席位空出：剩余记录以 wait_queue 恢复。
        let events = q.on_slot_freed(3_100, RoomPhase::Lobby, false, 0, 1);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            QueueEvent::Restored(r)
                if r.sid == 4 && r.reason == SpectatorRestoreReason::WaitQueue
        ));
        assert!(q.is_empty());
    }

    #[test]
    fn expiry_boundary_cancel_exit_and_device_mismatch() {
        let mut q = SpectatorQueue::new();
        assert_eq!(
            q.release(3, "dev-s3", "观众三", 10_000, 10_000),
            Err(QueueError::TokenExpired)
        );
        q.release(3, "dev-s3", "观众三", 10_000, 1_000).unwrap();
        assert_eq!(
            q.release(3, "dev-s-other", "重复", 20_000, 1_100),
            Err(QueueError::AlreadyTracked)
        );

        // 换设备不能恢复且不删记录；原设备在到期边界 now == expires 即过期。
        assert_eq!(
            q.request_rejoin(3, "dev-other", 2_000, RoomPhase::Lobby, true, 0, 6),
            RejoinDecision::Invalid
        );
        assert_eq!(q.len(), 1);
        assert_eq!(
            q.request_rejoin(3, "dev-s3", 10_000, RoomPhase::Lobby, true, 0, 6),
            RejoinDecision::Expired
        );
        assert!(q.is_empty());

        // 已入队记录到期产生 wait_cancelled(token_expired)；未入队记录静默移除。
        q.release(4, "dev-s4", "观众四", 20_000, 1_000).unwrap();
        let _ = q.request_rejoin(4, "dev-s4", 1_100, RoomPhase::Lobby, true, 1, 1);
        let events = q.expire(20_000);
        assert_eq!(
            events,
            vec![QueueEvent::WaitCancelled(SpectatorWaitCancelled::new(
                4,
                CancelReason::TokenExpired
            ))]
        );
        assert!(q.is_empty());

        // 主动取消/主动退出：仅入队记录返回 wait_cancelled；未入队取消返回 None。
        q.release(5, "dev-s5", "观众五", 30_000, 1_000).unwrap();
        assert_eq!(q.cancel(5, "dev-s5", CancelReason::Cancelled, 1_100), None);
        assert!(q.is_empty());

        q.release(6, "dev-s6", "观众六", 30_000, 1_000).unwrap();
        let _ = q.request_rejoin(6, "dev-s6", 1_100, RoomPhase::Lobby, true, 1, 1);
        assert_eq!(q.cancel(6, "dev-other", CancelReason::Left, 1_200), None);
        assert_eq!(q.queued_len(), 1);
        assert_eq!(
            q.cancel(6, "dev-s6", CancelReason::Left, 1_300),
            Some(SpectatorWaitCancelled::new(6, CancelReason::Left))
        );
        assert!(q.is_empty());
    }

    #[test]
    fn forget_device_drops_tracked_entries_and_slot_freed_skips_waiting_next_lobby_midgame() {
        let mut q = SpectatorQueue::new();
        q.release(3, "dev-s3", "观众三", 20_000, 1_000).unwrap();
        q.release(4, "dev-s4", "观众四", 20_000, 1_000).unwrap();
        let _ = q.request_rejoin(4, "dev-s4", 1_100, RoomPhase::Playing, false, 2, 2);
        let _ = q.request_rejoin(3, "dev-s3", 1_200, RoomPhase::Playing, true, 2, 2);
        // sid=4 先入队（waiting_next_lobby）；sid=3 后入队（允许中途观战但满席）。
        assert_eq!(q.position(4), Some(1));
        assert_eq!(q.position(3), Some(2));

        let removed = q.forget_device("dev-s4");
        assert_eq!(removed, vec![4]);
        assert_eq!(q.forget_device("不存在"), Vec::<u32>::new());
        assert_eq!(q.position(3), Some(1));
        assert_eq!(q.len(), 1);
        assert_eq!(q.pending_reconnect_len(), 0);
    }
}
