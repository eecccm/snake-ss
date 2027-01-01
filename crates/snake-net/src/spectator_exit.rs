//! 观众离席/提前释放观战席位协调器（纯离线）：管理等待大厅掉线倒计时、房主
//! `release_spectator`、等待大厅超时与“关闭中途观战整局未重连回大厅释放”，并输出
//! `spectator_left(sid, reason)` 广播；房主提前释放者接入 `SpectatorQueue` 保留原令牌。
//!
//! 对应 v5.9 Q2/Q6、v6.2 Q8 C、v6.3 Q5 A/Q8 B、§10.1/§10.2：
//! - 等待大厅观众掉线：登记等待重连截止 `now + wait_ms`（默认 45 秒由调用方传入锁定配置）；
//!   `tick_lobby_timeout(now, phase=Lobby)` 到期输出 `spectator_left(reason="lobby_timeout")`
//!   并移出名单，不登记 `SpectatorQueue`（之后按新观众重入、不补发历史）；
//! - 等待大厅房主提前释放：`release_spectator(requester_pid, target_sid, now, phase)` 校验
//!   仅房主（否则 `NotHost`）、仅等待大厅（否则 `NotInLobby`）、目标必须是掉线等待中的观众
//!   （否则 `NotPendingSpectator`）；成功后立即清除席位/倒计时，输出
//!   `spectator_left(reason="host_released_disconnected")`，并在令牌未过期时登记
//!   `SpectatorQueue::release`，保留原 `sid`/令牌至原 `expires_at` 供同设备重连恢复；
//!   不拉黑、不消耗/作废票据；令牌已过期仍广播 left，但不登记队列；
//! - 对局中观众掉线：本局结束前保留观战身份与席位，不启动倒计时、不释放；
//!   `on_return_lobby(allow_midgame_spectate, now)`：若关闭中途观战则立即移除并输出
//!   `spectator_left(reason="round_end_unreconnected")`（不登记队列，之后按新观众）；
//!   若开启中途观战则从回大厅时刻起开始等待大厅 45 秒级倒计时，超时按 `lobby_timeout` 释放；
//! - `spectator_reconnected(sid, device_id)` 仅同设备匹配时取消待释放状态（换设备/未知返回 false）。
//!
//! 边界：不维护大厅完整成员列表/观战席计数/黑名单/票据；不改 `Lobby`/`RejoinBook`；
//! 不发送消息、不写录像、不处理踢出（`kick` 对 pending 观众应返回 `use_release_spectator`，
//! 由踢人层后续接线）；`on_slot_freed`/恢复广播仍由 `SpectatorQueue` 调用方处理。

use crate::lobby::RoomPhase;
use crate::messages::{SpectatorLeft, SpectatorLeftReason};
use crate::spectator_queue::SpectatorQueue;
use std::collections::BTreeMap;

/// 房主执行 `release_spectator` 的失败原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpectatorReleaseError {
    NotHost,
    NotInLobby,
    NotPendingSpectator,
}

#[derive(Debug, Clone)]
struct PendingSpectator {
    sid: u32,
    device_id: String,
    name: String,
    token_expires_at_ms: u64,
    wait_ms: u64,
    /// 掉线时是否处于等待大厅（对局中掉线者在回大厅前不启动倒计时）。
    disconnected_in_lobby: bool,
    deadline_ms: Option<u64>,
}

/// 观众离席协调器（持有被释放观众的恢复队列）。
#[derive(Debug)]
pub struct SpectatorExitCoordinator {
    host_pid: u8,
    pending: BTreeMap<u32, PendingSpectator>,
    queue: SpectatorQueue,
}

impl SpectatorExitCoordinator {
    pub fn new(host_pid: u8) -> Self {
        Self {
            host_pid,
            pending: BTreeMap::new(),
            queue: SpectatorQueue::new(),
        }
    }

    pub fn queue(&self) -> &SpectatorQueue {
        &self.queue
    }

    pub fn queue_mut(&mut self) -> &mut SpectatorQueue {
        &mut self.queue
    }

    /// 处于掉线等待（尚未重连/释放）的观众 `sid` 列表（升序）。
    pub fn pending_sids(&self) -> Vec<u32> {
        self.pending.keys().copied().collect()
    }

    /// 登记观众掉线。`phase` 为掉线时房间阶段；等待大厅掉线立即启动 `wait_ms` 倒计时，
    /// 对局中掉线保留至回大厅（`deadline_ms` 为 `None`）。已在等待中的同一 `sid` 不重复登记。
    #[allow(clippy::too_many_arguments)]
    pub fn spectator_disconnected(
        &mut self,
        sid: u32,
        device_id: impl Into<String>,
        name: impl Into<String>,
        token_expires_at_ms: u64,
        wait_ms: u64,
        now_ms: u64,
        phase: RoomPhase,
    ) -> bool {
        if self.pending.contains_key(&sid) {
            return false;
        }
        let disconnected_in_lobby = phase == RoomPhase::Lobby;
        let deadline_ms = disconnected_in_lobby.then(|| now_ms.saturating_add(wait_ms));
        self.pending.insert(
            sid,
            PendingSpectator {
                sid,
                device_id: device_id.into(),
                name: name.into(),
                token_expires_at_ms,
                wait_ms,
                disconnected_in_lobby,
                deadline_ms,
            },
        );
        true
    }

    /// 同设备观众重连：取消等待/倒计时；换设备或不存在返回 `false` 且不修改记录。
    pub fn spectator_reconnected(&mut self, sid: u32, device_id: &str) -> bool {
        let Some(p) = self.pending.get(&sid) else {
            return false;
        };
        if p.device_id != device_id {
            return false;
        }
        self.pending.remove(&sid);
        true
    }

    /// 房主提前释放等待大厅中处于掉线重连倒计时的观众（`release_spectator`）。
    pub fn release_spectator(
        &mut self,
        requester_pid: u8,
        target_sid: u32,
        now_ms: u64,
        phase: RoomPhase,
    ) -> Result<SpectatorLeft, SpectatorReleaseError> {
        if requester_pid != self.host_pid {
            return Err(SpectatorReleaseError::NotHost);
        }
        if phase != RoomPhase::Lobby {
            return Err(SpectatorReleaseError::NotInLobby);
        }
        let Some(p) = self.pending.get(&target_sid) else {
            return Err(SpectatorReleaseError::NotPendingSpectator);
        };
        if p.deadline_ms.is_none() {
            // 仅对局中掉线、尚未进入等待大厅倒计时的观众不可走 release_spectator。
            return Err(SpectatorReleaseError::NotPendingSpectator);
        }
        let p = self.pending.remove(&target_sid).expect("checked above");
        // 保留原观战令牌至原 expires_at；过期令牌无法恢复原 sid，不登记队列。
        let _ = self
            .queue
            .release(p.sid, p.device_id, p.name, p.token_expires_at_ms, now_ms);
        Ok(SpectatorLeft {
            sid: target_sid,
            reason: SpectatorLeftReason::HostReleasedDisconnected,
        })
    }

    /// 等待大厅倒计时到期：输出 `spectator_left(lobby_timeout)`（按 sid 升序），不登记恢复队列。
    /// 对局中（`phase=Playing`）不推进任何等待大厅倒计时。
    pub fn tick_lobby_timeout(&mut self, now_ms: u64, phase: RoomPhase) -> Vec<SpectatorLeft> {
        if phase != RoomPhase::Lobby {
            return Vec::new();
        }
        let expired: Vec<u32> = self
            .pending
            .values()
            .filter(|p| p.deadline_ms.is_some_and(|d| now_ms >= d))
            .map(|p| p.sid)
            .collect();
        expired
            .into_iter()
            .map(|sid| {
                self.pending.remove(&sid);
                SpectatorLeft {
                    sid,
                    reason: SpectatorLeftReason::LobbyTimeout,
                }
            })
            .collect()
    }

    /// 对局结束回等待大厅：对局中掉线且未重连的观众——
    /// `allow_midgame_spectate=false` 时立即释放并输出 `round_end_unreconnected`（不登记队列）；
    /// `allow_midgame_spectate=true` 时从 `now_ms` 起启动等待大厅 `wait_ms` 倒计时。
    pub fn on_return_lobby(
        &mut self,
        allow_midgame_spectate: bool,
        now_ms: u64,
    ) -> Vec<SpectatorLeft> {
        let sid_list: Vec<u32> = self
            .pending
            .values()
            .filter(|p| !p.disconnected_in_lobby)
            .map(|p| p.sid)
            .collect();
        let mut left = Vec::new();
        for sid in sid_list {
            if !allow_midgame_spectate {
                self.pending.remove(&sid);
                left.push(SpectatorLeft {
                    sid,
                    reason: SpectatorLeftReason::RoundEndUnreconnected,
                });
            } else if let Some(p) = self.pending.get_mut(&sid) {
                p.disconnected_in_lobby = true;
                p.deadline_ms = Some(now_ms.saturating_add(p.wait_ms));
            }
        }
        left
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spectator_queue::RejoinDecision;

    fn coordinator() -> SpectatorExitCoordinator {
        SpectatorExitCoordinator::new(1)
    }

    #[test]
    fn host_release_validation_preserves_seat_in_queue_and_ignores_other_device() {
        let mut c = coordinator();
        assert_eq!(
            c.release_spectator(2, 10, 1_000, RoomPhase::Lobby),
            Err(SpectatorReleaseError::NotHost)
        );
        assert_eq!(
            c.release_spectator(1, 10, 1_000, RoomPhase::Lobby),
            Err(SpectatorReleaseError::NotPendingSpectator)
        );
        assert!(c.spectator_disconnected(
            10,
            "dev-a",
            "Alice",
            100_000,
            45_000,
            1_000,
            RoomPhase::Lobby
        ));
        // 重复掉线不重置倒计时。
        assert!(!c.spectator_disconnected(
            10,
            "dev-a",
            "Alice",
            100_000,
            45_000,
            2_000,
            RoomPhase::Lobby
        ));
        assert_eq!(
            c.release_spectator(1, 10, 3_000, RoomPhase::Playing),
            Err(SpectatorReleaseError::NotInLobby)
        );
        let left = c.release_spectator(1, 10, 4_000, RoomPhase::Lobby).unwrap();
        assert_eq!(left.sid, 10);
        assert_eq!(left.reason, SpectatorLeftReason::HostReleasedDisconnected);
        assert!(c.pending_sids().is_empty());
        // 已释放后重连/再次释放均无效。
        assert!(!c.spectator_reconnected(10, "dev-a"));
        assert_eq!(
            c.release_spectator(1, 10, 5_000, RoomPhase::Lobby),
            Err(SpectatorReleaseError::NotPendingSpectator)
        );
        // 队列保留原令牌至原 expires_at：原席位空时可恢复原 sid。
        assert!(matches!(
            c.queue_mut().request_rejoin(
                10,
                "dev-a",
                10_000,
                RoomPhase::Lobby,
                true,
                0,
                6
            ),
            RejoinDecision::RestoreNow { restored, .. } if restored.sid == 10
        ));
    }

    #[test]
    fn host_release_with_expired_token_still_broadcasts_left_without_queue_entry() {
        let mut c = coordinator();
        c.spectator_disconnected(11, "dev-b", "Bob", 5_000, 45_000, 1_000, RoomPhase::Lobby);
        let left = c.release_spectator(1, 11, 8_000, RoomPhase::Lobby).unwrap();
        assert_eq!(left.reason, SpectatorLeftReason::HostReleasedDisconnected);
        assert_eq!(
            c.queue_mut()
                .request_rejoin(11, "dev-b", 8_000, RoomPhase::Lobby, true, 0, 6),
            RejoinDecision::Invalid
        );
    }

    #[test]
    fn lobby_timeout_emits_left_without_queue_and_reconnect_cancels_it() {
        let mut c = coordinator();
        c.spectator_disconnected(5, "dev-5", "Eve", 100_000, 45_000, 0, RoomPhase::Lobby);
        c.spectator_disconnected(6, "dev-6", "Frank", 100_000, 45_000, 0, RoomPhase::Lobby);
        // 换设备不能取消等待。
        assert!(!c.spectator_reconnected(5, "dev-other"));
        // 对局阶段不触发大厅倒计时。
        assert!(c.tick_lobby_timeout(100_000, RoomPhase::Playing).is_empty());
        assert!(c.tick_lobby_timeout(44_999, RoomPhase::Lobby).is_empty());
        let left = c.tick_lobby_timeout(45_000, RoomPhase::Lobby);
        assert_eq!(
            left,
            vec![
                SpectatorLeft {
                    sid: 5,
                    reason: SpectatorLeftReason::LobbyTimeout
                },
                SpectatorLeft {
                    sid: 6,
                    reason: SpectatorLeftReason::LobbyTimeout
                }
            ]
        );
        // 不二次结算、不登记恢复队列。
        assert!(c.tick_lobby_timeout(46_000, RoomPhase::Lobby).is_empty());
        assert_eq!(
            c.queue_mut()
                .request_rejoin(5, "dev-5", 46_000, RoomPhase::Lobby, true, 0, 6),
            RejoinDecision::Invalid
        );
        // 重连在超时前会取消倒计时。
        c.spectator_disconnected(
            7,
            "dev-7",
            "Grace",
            100_000,
            45_000,
            50_000,
            RoomPhase::Lobby,
        );
        assert!(c.spectator_reconnected(7, "dev-7"));
        assert!(c.tick_lobby_timeout(95_000, RoomPhase::Lobby).is_empty());
        assert_eq!(
            c.release_spectator(1, 7, 60_000, RoomPhase::Lobby),
            Err(SpectatorReleaseError::NotPendingSpectator)
        );
    }

    #[test]
    fn match_disconnect_disabled_midgame_released_at_return_lobby() {
        let mut c = coordinator();
        c.spectator_disconnected(8, "dev-8", "Heidi", 100_000, 45_000, 0, RoomPhase::Playing);
        // 对局中掉线：不启动倒计时、不能 release_spectator。
        assert!(c.tick_lobby_timeout(999_999, RoomPhase::Playing).is_empty());
        assert_eq!(
            c.release_spectator(1, 8, 1_000, RoomPhase::Lobby),
            Err(SpectatorReleaseError::NotPendingSpectator)
        );
        let left = c.on_return_lobby(false, 60_000);
        assert_eq!(
            left,
            vec![SpectatorLeft {
                sid: 8,
                reason: SpectatorLeftReason::RoundEndUnreconnected
            }]
        );
        assert!(c.pending_sids().is_empty());
        // 未登记恢复队列，之后按新观众。
        assert_eq!(
            c.queue_mut()
                .request_rejoin(8, "dev-8", 61_000, RoomPhase::Lobby, true, 0, 6),
            RejoinDecision::Invalid
        );
    }

    #[test]
    fn match_disconnect_enabled_midgame_starts_lobby_countdown_on_return() {
        let mut c = coordinator();
        c.spectator_disconnected(9, "dev-9", "Ivan", 100_000, 45_000, 0, RoomPhase::Playing);
        assert!(c.on_return_lobby(true, 60_000).is_empty());
        assert!(c.pending_sids() == vec![9]);
        assert!(c.tick_lobby_timeout(104_999, RoomPhase::Lobby).is_empty());
        let left = c.tick_lobby_timeout(105_000, RoomPhase::Lobby);
        assert_eq!(
            left,
            vec![SpectatorLeft {
                sid: 9,
                reason: SpectatorLeftReason::LobbyTimeout
            }]
        );
    }
}
