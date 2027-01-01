//! 连接保活与主动退出控制消息（`ping` / `pong` / `bye`，纯离线、无网络 IO、无时钟）。
//!
//! 对应方案 §8.1、§10.1 `ping`/`pong`/`bye` 行与 R35/R44：
//! - 心跳 1 秒/次（[`HEARTBEAT_INTERVAL_MS`]），3 秒无响应视为掉线（[`HEARTBEAT_TIMEOUT_MS`]）：
//!   [`HeartbeatMonitor`] 维护每条连接的发送节拍、待回显 `t` 集合、最近有效接收时刻与最近
//!   往返时延；`next_ping` 首次立即到期、此后每 1 秒到期；`on_pong` 仅在回显 `t` 对得上已发出
//!   且未回显的 `ping`（且不晚于本地当前时刻）时刷新存活时刻并返回 RTT；`on_ping` 回显同一 `t`
//!   并同样视为收到有效报文；`is_timeout` 距最近一次有效接收达到 3 秒返回 `true`（3 秒整即超时）；
//!   传输层在超时后应按 §8 进入掉线等待/暂停流程；`note_rx` 供传输层把任意已认证报文记为存活；
//! - [`classify_bye`] 给出 `bye(reason)` 的离线语义分类（不改大厅/席位/投票、不发送）：
//!   - 非房主玩家等待大厅 `leave_lobby` → [`ByeAction::LeaveLobby`]（不判负）；
//!   - 非房主玩家对局中 `active_quit` → [`ByeAction::VoluntaryForfeit`]（交 `ForfeitCoordinator`，
//!     其余玩家继续对局至正常结束）；
//!   - 房主 `leave_lobby` / `active_quit` → [`ByePolicyError::HostMustCloseRoom`]（房主走
//!     “结束房间”/“退出并解散房间”的 `room_closing`/`host_disbanded` 流程，不发普通 `bye`）；
//!   - 观众 `leave_lobby` → [`ByeAction::SpectatorLeave`]（仅离房、不判负；等待大厅与对局中都允许，
//!     对局中主动退出立即释放观战席位）；
//!   - `disconnect` 任意角色/阶段 → [`ByeAction::PeerDisconnected`]（按掉线等待/暂停流程处理，
//!     不等于主动退出，不走 `voluntary_forfeit`）；
//!   - 玩家在等待大厅 `active_quit` → [`ByePolicyError::ActiveQuitNotInMatch`]；玩家在对局中
//!     `leave_lobby` → [`ByePolicyError::LeaveLobbyNotInLobby`]；观众 `active_quit` →
//!     [`ByePolicyError::ActiveQuitRequiresPlayer`]。
//!
//! 边界：本模块不发送/加密消息、不维护连接集合、不执行 `Lobby` 成员变更/席位释放、
//! `ForfeitCoordinator`、`SpectatorExitCoordinator` 或 `PauseCoordinator` 状态变更，不处理
//! `room_closing` 与 `kicked`；`bye(reason=leave_lobby)` 的具体席位处理（休闲释放/系列赛保留）
//! 由调用方按大厅与系列赛规则执行；超时后连接销毁/重连由传输层与会话层负责。

use crate::Role;
use crate::lobby::RoomPhase;
use crate::messages::{ByeReason, Ping, Pong};
use std::collections::BTreeSet;

/// 心跳发送间隔（毫秒，方案 §8.1：1 秒/次）。
pub const HEARTBEAT_INTERVAL_MS: u64 = 1_000;
/// 心跳超时上限（毫秒，方案 §8.1：3 秒无响应视为掉线）。
pub const HEARTBEAT_TIMEOUT_MS: u64 = 3_000;

/// 单条连接的心跳监视器（纯离线；时间由调用方以单调毫秒注入）。
#[derive(Debug, Clone)]
pub struct HeartbeatMonitor {
    last_rx_ms: u64,
    last_ping_sent_ms: Option<u64>,
    pending_pings: BTreeSet<u64>,
    last_rtt_ms: Option<u64>,
    pings_sent: u64,
    pongs_received: u64,
}

impl HeartbeatMonitor {
    /// 建立连接时创建：以 `now_ms` 作为初始存活基准（握手完成即视为双方可达）。
    pub fn new(now_ms: u64) -> Self {
        Self {
            last_rx_ms: now_ms,
            last_ping_sent_ms: None,
            pending_pings: BTreeSet::new(),
            last_rtt_ms: None,
            pings_sent: 0,
            pongs_received: 0,
        }
    }

    /// 最近一次收到有效报文/有效 `pong` 的本地时刻（毫秒）。
    pub fn last_rx_ms(&self) -> u64 {
        self.last_rx_ms
    }

    /// 最近一次有效 `pong` 的往返时延（毫秒）。
    pub fn last_rtt_ms(&self) -> Option<u64> {
        self.last_rtt_ms
    }

    /// 已发送的 `ping` 总数。
    pub fn pings_sent(&self) -> u64 {
        self.pings_sent
    }

    /// 已接受的有效 `pong` 总数。
    pub fn pongs_received(&self) -> u64 {
        self.pongs_received
    }

    /// 尚未等到有效 `pong` 的 `ping` 数量。
    pub fn outstanding_pings(&self) -> usize {
        self.pending_pings.len()
    }

    /// 从 `now_ms` 到心跳超时的剩余毫秒数（已超时返回 0）。
    pub fn timeout_remaining_ms(&self, now_ms: u64) -> u64 {
        HEARTBEAT_TIMEOUT_MS.saturating_sub(now_ms.saturating_sub(self.last_rx_ms))
    }

    /// 距最近一次有效接收已达到 3 秒即视为超时（3 秒整返回 `true`）。
    pub fn is_timeout(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.last_rx_ms) >= HEARTBEAT_TIMEOUT_MS
    }

    /// 是否仍在超时上限内。
    pub fn is_alive(&self, now_ms: u64) -> bool {
        !self.is_timeout(now_ms)
    }

    /// 收到任意已认证报文时由传输层调用，刷新存活时刻（不改变待回显 `ping`）。
    pub fn note_rx(&mut self, now_ms: u64) {
        self.last_rx_ms = self.last_rx_ms.max(now_ms);
    }

    /// 到期则返回下一次 `ping`：首次调用立即发送，此后距上次发送满 1 秒再次到期。
    pub fn next_ping(&mut self, now_ms: u64) -> Option<Ping> {
        if let Some(last) = self.last_ping_sent_ms
            && now_ms.saturating_sub(last) < HEARTBEAT_INTERVAL_MS
        {
            return None;
        }
        self.last_ping_sent_ms = Some(now_ms);
        self.pending_pings.insert(now_ms);
        self.pings_sent += 1;
        Some(Ping { t: now_ms })
    }

    /// 收到对端 `ping`：回显同一 `t` 并刷新存活时刻。
    pub fn on_ping(&mut self, ping: &Ping, now_ms: u64) -> Pong {
        self.note_rx(now_ms);
        Pong { t: ping.t }
    }

    /// 收到对端 `pong`：仅当 `t` 对应已发出且尚未回显的 `ping` 且不晚于当前时刻才接受，
    /// 刷新存活时刻、记录 RTT 并返回 `Some(rtt_ms)`；重复、未知、未来时间戳一律忽略且不刷新存活。
    pub fn on_pong(&mut self, pong: &Pong, now_ms: u64) -> Option<u64> {
        if pong.t > now_ms || !self.pending_pings.remove(&pong.t) {
            return None;
        }
        self.note_rx(now_ms);
        let rtt_ms = now_ms - pong.t;
        self.last_rtt_ms = Some(rtt_ms);
        self.pongs_received += 1;
        Some(rtt_ms)
    }
}

/// `bye(reason)` 的离线处理分类（由调用方分派到对应协调器/大厅流程）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByeAction {
    /// 非房主玩家等待大厅主动退出：不判负（休闲/独立释放席位，系列赛按规则保留）。
    LeaveLobby,
    /// 非房主玩家对局中主动退出：立即判负离房（`voluntary_forfeit`），其余玩家继续。
    VoluntaryForfeit,
    /// 观众主动离房：不判负；对局中主动退出立即释放观战席位。
    SpectatorLeave,
    /// 连接断开通知：按掉线等待/暂停流程处理，不是主动退出。
    PeerDisconnected,
}

/// `bye` 语义分类失败原因（离线分类口径，不直接等同线协议 `error.code`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByePolicyError {
    /// 房主不能发普通 `bye` 离房，应走“结束房间”（`room_closing(host_closed)`）或
    /// 对局中“退出并解散房间”（`host_disbanded` + `room_closing`）。
    HostMustCloseRoom,
    /// 非房主玩家在非对局阶段发送 `active_quit`（等待大厅退出应发 `leave_lobby`）。
    ActiveQuitNotInMatch,
    /// 非房主玩家在对局中发送 `leave_lobby`（对局中主动退出应发 `active_quit`）。
    LeaveLobbyNotInLobby,
    /// 观众没有 `active_quit` 语义（主动离房使用 `leave_lobby`）。
    ActiveQuitRequiresPlayer,
}

impl ByePolicyError {
    pub const fn code(self) -> &'static str {
        match self {
            ByePolicyError::HostMustCloseRoom => "host_must_close_room",
            ByePolicyError::ActiveQuitNotInMatch => "active_quit_not_in_match",
            ByePolicyError::LeaveLobbyNotInLobby => "leave_lobby_not_in_lobby",
            ByePolicyError::ActiveQuitRequiresPlayer => "active_quit_requires_player",
        }
    }

    pub const fn message_text(self) -> &'static str {
        match self {
            ByePolicyError::HostMustCloseRoom => "房主请结束房间或退出并解散房间",
            ByePolicyError::ActiveQuitNotInMatch => "当前不在对局中，不能使用对局退出",
            ByePolicyError::LeaveLobbyNotInLobby => "对局中主动退出请使用对局退出",
            ByePolicyError::ActiveQuitRequiresPlayer => "观众离开房间请使用普通退出",
        }
    }
}

/// 按角色、是否房主、房间阶段与 `bye.reason` 判定离线处理动作（不修改任何状态）。
///
/// 规则见模块文档；`ByeReason::Disconnect` 对任意角色/阶段都返回
/// [`ByeAction::PeerDisconnected`]。
pub fn classify_bye(
    role: Role,
    is_host: bool,
    phase: RoomPhase,
    reason: ByeReason,
) -> Result<ByeAction, ByePolicyError> {
    if reason == ByeReason::Disconnect {
        return Ok(ByeAction::PeerDisconnected);
    }
    match role {
        Role::Player => match reason {
            ByeReason::LeaveLobby => {
                if is_host {
                    Err(ByePolicyError::HostMustCloseRoom)
                } else if phase != RoomPhase::Lobby {
                    Err(ByePolicyError::LeaveLobbyNotInLobby)
                } else {
                    Ok(ByeAction::LeaveLobby)
                }
            }
            ByeReason::ActiveQuit => {
                if is_host {
                    Err(ByePolicyError::HostMustCloseRoom)
                } else if phase != RoomPhase::Playing {
                    Err(ByePolicyError::ActiveQuitNotInMatch)
                } else {
                    Ok(ByeAction::VoluntaryForfeit)
                }
            }
            ByeReason::Disconnect => Ok(ByeAction::PeerDisconnected),
        },
        Role::Spectator => match reason {
            ByeReason::LeaveLobby => Ok(ByeAction::SpectatorLeave),
            ByeReason::ActiveQuit => Err(ByePolicyError::ActiveQuitRequiresPlayer),
            ByeReason::Disconnect => Ok(ByeAction::PeerDisconnected),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::ProtocolMessage;

    #[test]
    fn monitor_sends_ping_immediately_then_every_second() {
        let mut monitor = HeartbeatMonitor::new(1_000);
        assert_eq!(monitor.pings_sent(), 0);
        assert_eq!(monitor.outstanding_pings(), 0);

        // 首次立即发送，之后 1 秒内不重复。
        let first = monitor.next_ping(1_000).unwrap();
        assert_eq!(first, Ping { t: 1_000 });
        assert_eq!(monitor.next_ping(1_000), None);
        assert_eq!(monitor.next_ping(1_999), None);
        let second = monitor.next_ping(2_000).unwrap();
        assert_eq!(second, Ping { t: 2_000 });
        assert_eq!(monitor.pings_sent(), 2);
        assert_eq!(monitor.outstanding_pings(), 2);

        // 时间回退不触发发送。
        assert_eq!(monitor.next_ping(1_500), None);

        let third = monitor.next_ping(3_000).unwrap();
        assert_eq!(third, Ping { t: 3_000 });
        assert_eq!(monitor.pings_sent(), 3);
        // 三次 ping 均未回显，待回显数为 3。
        assert_eq!(monitor.outstanding_pings(), 3);
    }

    #[test]
    fn peer_echoes_ping_and_sender_records_rtt() {
        let mut local = HeartbeatMonitor::new(0);
        let mut remote = HeartbeatMonitor::new(0);

        let ping = local.next_ping(0).unwrap();
        let pong = remote.on_ping(&ping, 50);
        assert_eq!(pong, Pong { t: 0 });
        assert_eq!(remote.last_rx_ms(), 50);

        let rtt = local.on_pong(&pong, 120);
        assert_eq!(rtt, Some(120));
        assert_eq!(local.last_rtt_ms(), Some(120));
        assert_eq!(local.pongs_received(), 1);
        assert_eq!(local.outstanding_pings(), 0);
        assert_eq!(local.last_rx_ms(), 120);
    }

    #[test]
    fn timeout_triggers_at_three_seconds_without_response() {
        let mut monitor = HeartbeatMonitor::new(0);
        assert!(!monitor.is_timeout(0));
        assert_eq!(monitor.timeout_remaining_ms(0), HEARTBEAT_TIMEOUT_MS);
        assert_eq!(monitor.timeout_remaining_ms(1_234), 1_766);
        assert!(!monitor.is_timeout(2_999));
        assert_eq!(monitor.timeout_remaining_ms(2_999), 1);
        assert!(monitor.is_timeout(3_000));
        assert!(!monitor.is_alive(3_000));
        assert_eq!(monitor.timeout_remaining_ms(3_000), 0);
        assert_eq!(monitor.timeout_remaining_ms(10_000), 0);

        // 收到任意已认证报文刷新存活时刻。
        monitor.note_rx(4_000);
        assert_eq!(monitor.timeout_remaining_ms(4_000), 3_000);
        assert!(!monitor.is_timeout(6_999));
        assert!(monitor.is_timeout(7_000));

        // 收到对端 ping 也刷新存活（对端仍在活动）。
        let pong = monitor.on_ping(&Ping { t: 42 }, 8_000);
        assert_eq!(pong, Pong { t: 42 });
        assert_eq!(monitor.last_rx_ms(), 8_000);
        assert!(!monitor.is_timeout(10_999));
        assert!(monitor.is_timeout(11_000));
    }

    #[test]
    fn unsolicited_duplicate_future_and_stale_pongs_are_ignored() {
        let mut monitor = HeartbeatMonitor::new(0);
        let p0 = monitor.next_ping(0).unwrap();
        let p1 = monitor.next_ping(1_000).unwrap();
        assert_eq!((p0.t, p1.t), (0, 1_000));

        // 未知 t 的 pong 不刷新存活。
        assert_eq!(monitor.on_pong(&Pong { t: 999 }, 1_100), None);
        assert_eq!(monitor.last_rx_ms(), 0);
        assert_eq!(monitor.outstanding_pings(), 2);

        // 未来时间戳的 pong 忽略且不消耗待回显项。
        assert_eq!(monitor.on_pong(&Pong { t: 5_000 }, 1_200), None);
        assert_eq!(monitor.last_rx_ms(), 0);
        assert_eq!(monitor.outstanding_pings(), 2);

        // 较早 ping 的 pong 迟到但仍有效（回显对得上已发出的 t）。
        assert_eq!(monitor.on_pong(&Pong { t: 0 }, 1_500), Some(1_500));
        assert_eq!(monitor.last_rtt_ms(), Some(1_500));
        assert_eq!(monitor.last_rx_ms(), 1_500);
        assert_eq!(monitor.outstanding_pings(), 1);

        // 同一 pong 重复到达：忽略且不刷新存活/不覆盖 RTT。
        assert_eq!(monitor.on_pong(&Pong { t: 0 }, 1_600), None);
        assert_eq!(monitor.last_rx_ms(), 1_500);
        assert_eq!(monitor.last_rtt_ms(), Some(1_500));
        assert_eq!(monitor.pongs_received(), 1);

        // 较新 ping 的 pong 正常接受，RTT 以本地时钟差计算。
        assert_eq!(monitor.on_pong(&Pong { t: 1_000 }, 2_600), Some(1_600));
        assert_eq!(monitor.last_rx_ms(), 2_600);
        assert_eq!(monitor.last_rtt_ms(), Some(1_600));
        assert_eq!(monitor.pongs_received(), 2);
        assert_eq!(monitor.outstanding_pings(), 0);
        assert!(!monitor.is_timeout(5_599));
        assert!(monitor.is_timeout(5_600));
    }

    #[test]
    fn bye_policy_matrix_covers_roles_host_and_phase() {
        use ByeAction::*;
        use ByePolicyError::*;

        // 非房主玩家：等待大厅 leave_lobby 不判负；对局中 active_quit 判负离房。
        assert_eq!(
            classify_bye(Role::Player, false, RoomPhase::Lobby, ByeReason::LeaveLobby),
            Ok(LeaveLobby)
        );
        assert_eq!(
            classify_bye(
                Role::Player,
                false,
                RoomPhase::Playing,
                ByeReason::ActiveQuit
            ),
            Ok(VoluntaryForfeit)
        );
        // 非房主玩家阶段错配被拒。
        assert_eq!(
            classify_bye(Role::Player, false, RoomPhase::Lobby, ByeReason::ActiveQuit),
            Err(ActiveQuitNotInMatch)
        );
        assert_eq!(
            classify_bye(
                Role::Player,
                false,
                RoomPhase::Playing,
                ByeReason::LeaveLobby
            ),
            Err(LeaveLobbyNotInLobby)
        );

        // 房主不走普通 bye 离房：等待大厅走“结束房间”，对局中走“退出并解散房间”。
        for reason in [ByeReason::LeaveLobby, ByeReason::ActiveQuit] {
            for phase in [RoomPhase::Lobby, RoomPhase::Playing] {
                assert_eq!(
                    classify_bye(Role::Player, true, phase, reason),
                    Err(HostMustCloseRoom)
                );
            }
        }
        assert_eq!(
            classify_bye(
                Role::Player,
                true,
                RoomPhase::Playing,
                ByeReason::Disconnect
            ),
            Ok(PeerDisconnected)
        );

        // 观众：等待大厅与对局中均可主动离房（不判负）；没有 active_quit。
        for phase in [RoomPhase::Lobby, RoomPhase::Playing] {
            assert_eq!(
                classify_bye(Role::Spectator, false, phase, ByeReason::LeaveLobby),
                Ok(SpectatorLeave)
            );
            assert_eq!(
                classify_bye(Role::Spectator, false, phase, ByeReason::ActiveQuit),
                Err(ActiveQuitRequiresPlayer)
            );
            assert_eq!(
                classify_bye(Role::Spectator, false, phase, ByeReason::Disconnect),
                Ok(PeerDisconnected)
            );
        }

        // disconnect 对任意玩家/房主/阶段都按掉线处理，不是主动退出。
        for phase in [RoomPhase::Lobby, RoomPhase::Playing] {
            for is_host in [false, true] {
                assert_eq!(
                    classify_bye(Role::Player, is_host, phase, ByeReason::Disconnect),
                    Ok(PeerDisconnected)
                );
            }
        }

        // 错误码与提示文案稳定。
        assert_eq!(HostMustCloseRoom.code(), "host_must_close_room");
        assert_eq!(ActiveQuitNotInMatch.code(), "active_quit_not_in_match");
        assert_eq!(LeaveLobbyNotInLobby.code(), "leave_lobby_not_in_lobby");
        assert_eq!(
            ActiveQuitRequiresPlayer.code(),
            "active_quit_requires_player"
        );
        assert!(!HostMustCloseRoom.message_text().is_empty());
    }

    #[test]
    fn bye_wire_messages_match_policy_reasons() {
        // 分类用到的三种 reason 均能通过 ProtocolMessage 往返（线消息本体由 messages 测试覆盖形状）。
        for reason in [
            ByeReason::LeaveLobby,
            ByeReason::ActiveQuit,
            ByeReason::Disconnect,
        ] {
            let msg = ProtocolMessage::Bye(crate::messages::Bye { reason });
            let json = serde_json::to_string(&msg).unwrap();
            let back: ProtocolMessage = serde_json::from_str(&json).unwrap();
            assert_eq!(back, msg);
            assert_eq!(
                reason.as_str(),
                serde_json::to_value(reason).unwrap().as_str().unwrap()
            );
        }
    }
}
