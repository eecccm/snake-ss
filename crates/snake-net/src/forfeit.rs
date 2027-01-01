//! 对局中玩家判负离房（`player_forfeit`）协调器（纯离线，无网络 IO）：维护本局在房玩家名册、
//! 已判负集合与 `forfeited_by[]`，在主动退出 / 掉线投票判负 / 同设备踢出联动时生成
//! `player_forfeit` 广播并给出“其余玩家是否继续 / 是否只剩 1 人（`last_player_remaining`）”结论。
//!
//! 对应 v4.5 Q4 B、v4.8 Q1、v4.9 Q6 A、v5.0 Q3 A/Q5 A、v5.9 Q4 B、v6.4 Q24 A，§8.3/§10.2：
//! - 非房主玩家对局中主动退出（按钮“退出房间”，含已死亡玩家，v6.4 Q24 A）→
//!   `player_forfeit(pid, reason="voluntary_forfeit", reserved_seat=true)`：直接判负离房，蛇移除
//!   （不触发碰撞死亡的身体/尸体判定），其余玩家继续对局至正常结束；不拉黑、不判负等待大厅退出。
//! - 掉线超时投票判负（`vote_result.forfeit=true`）→ `player_forfeit(pid, reason="disconnect_forfeit")`：
//!   立即结束本局（`continued=false`，不附 `last_player_remaining`，由结算层按
//!   `end(reason="disconnect_forfeit", forfeited_by=[...])` 对剩余存活玩家按当前分数结算，
//!   见 `settle`）；席位与积分处理同主动退出（保留原 pid/昵称/原席位与当前系列赛积分，
//!   不拉黑，席位占玩家名额）。
//! - 同设备踢出联动（`kick::LinkedEffect::PlayerMatchForfeit`）→
//!   `player_forfeit(pid, reason="voluntary_forfeit", via_same_device_kick=true)`（v5.9 Q4 B）。
//! - 判负后仍在房玩家为名册减去已判负集合（升序）：主动退出/同设备联动（`voluntary_forfeit`）
//!   下 `continued = remaining > 1`；`remaining == 1` 时 `continued=false` 并附
//!   `last_player_remaining=Some(true)`，表示立即停止 tick 进入结算（最终胜负仍由统一 `decide`
//!   判定，本模块不计算分数/名次）；`remaining == 0` 时 `continued=false` 且不附
//!   `last_player_remaining`。掉线投票判负（`disconnect_forfeit`）总是 `continued=false`
//!   且不附 `last_player_remaining`（v5.0 Q3 A：立即以 `disconnect_forfeit` 结束本局）。
//! - 房主（`host_pid`）不适用 `player_forfeit`：对局中房主按钮是“退出并解散房间”，走
//!   `end(reason=host_disbanded, forfeited_by=[1])` + `room_closing` 流程，本模块返回
//!   `HostMustDisband`（`host_disband_required`）。
//! - 等待大厅退出/观众离席不判负：未开局（`RoomPhase::Lobby`）或非本局名册的 pid 返回 `NotInMatch`。
//!
//! 边界：不计算对局胜负/分数/系列赛积分（`series_score_before` 由 `SeriesLedger` 提供），
//! 不改 `Lobby`/`RejoinBook` 的席位状态（保留席位与 `rejoin_token` 由大厅/重连层按“不释放”处理），
//! 不执行 `end` 结算、不写录像、不发送网络消息；`PlayerForfeit` 消息体由本模块生成，发送由调用方完成。

use crate::lobby::RoomPhase;
use crate::messages::{ForfeitReason, PlayerForfeit};
use std::collections::BTreeSet;

/// 执行 `forfeit` 的失败原因（`code()` 为线协议错误码口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForfeitError {
    /// 当前不在对局中（等待大厅退出不判负；观众离席不判负）。
    NotInMatch,
    /// `pid` 不在本局玩家名册内。
    UnknownPlayer,
    /// 该玩家本局已判负离房，重复请求忽略。
    AlreadyForfeited,
    /// 房主对局中不能走 `player_forfeit`，应走“退出并解散房间”（`host_disbanded`）。
    HostMustDisband,
}

impl ForfeitError {
    pub const fn code(self) -> &'static str {
        match self {
            ForfeitError::NotInMatch => "not_in_match",
            ForfeitError::UnknownPlayer => "unknown_player",
            ForfeitError::AlreadyForfeited => "already_forfeited",
            ForfeitError::HostMustDisband => "host_disband_required",
        }
    }
}

/// 一次判负的结果：广播消息体 + 本局累计 `forfeited_by[]`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForfeitOutcome {
    /// 立即广播的 `player_forfeit` 消息体。
    pub message: PlayerForfeit,
    /// 其余玩家是否继续对局（`false` 表示只剩 0~1 名在房玩家，停止 tick 进入结算）。
    pub continued: bool,
    /// 是否恰剩 1 名在房玩家（`end.reason=last_player_remaining` 结算）。
    pub last_player_remaining: bool,
    /// `!continued` 的同义字段：本局立即进入结算。
    pub match_ended: bool,
    /// 本局截至当前的 `forfeited_by[]`（升序去重）。
    pub forfeited_by: Vec<u8>,
}

/// 对局判负协调器：持有本局名册、已判负集合与房间阶段（等待大厅 / 对局中）。
#[derive(Debug)]
pub struct ForfeitCoordinator {
    host_pid: u8,
    phase: RoomPhase,
    roster: BTreeSet<u8>,
    forfeited: BTreeSet<u8>,
}

impl ForfeitCoordinator {
    /// 初始为等待大厅阶段、空名册。
    pub fn new(host_pid: u8) -> Self {
        Self {
            host_pid,
            phase: RoomPhase::Lobby,
            roster: BTreeSet::new(),
            forfeited: BTreeSet::new(),
        }
    }

    pub fn host_pid(&self) -> u8 {
        self.host_pid
    }

    pub fn phase(&self) -> RoomPhase {
        self.phase
    }

    pub fn in_match(&self) -> bool {
        self.phase == RoomPhase::Playing
    }

    /// 开局：登记本局在房玩家名册（含房主与 AI 席位持有者），清空上一局判负记录。
    pub fn begin_match(&mut self, pids: impl IntoIterator<Item = u8>) {
        self.phase = RoomPhase::Playing;
        self.roster = pids.into_iter().collect();
        self.forfeited.clear();
    }

    /// 结算后回到等待大厅：清空本局名册与判负记录（等待大厅退出不判负）。
    pub fn return_to_lobby(&mut self) {
        self.phase = RoomPhase::Lobby;
        self.roster.clear();
        self.forfeited.clear();
    }

    /// 本局名册（升序）。
    pub fn roster(&self) -> Vec<u8> {
        self.roster.iter().copied().collect()
    }

    /// 本局已判负者（升序），即 `end.forfeited_by[]` 当前内容。
    pub fn forfeited_by(&self) -> Vec<u8> {
        self.forfeited.iter().copied().collect()
    }

    /// 当前仍在房的玩家（升序）：已判负/退出者不计入，已死亡但仍留房者计入。
    pub fn remaining_players(&self) -> Vec<u8> {
        self.roster.difference(&self.forfeited).copied().collect()
    }

    pub fn is_forfeited(&self, pid: u8) -> bool {
        self.forfeited.contains(&pid)
    }

    /// 是否仍在房（在名册且未判负）。
    pub fn is_active(&self, pid: u8) -> bool {
        self.roster.contains(&pid) && !self.forfeited.contains(&pid)
    }

    /// 玩家主动退出对局（`bye(active_quit)`，含已死亡玩家）或被掉线投票判负后的 `player_forfeit`。
    /// `VoluntaryForfeit`：其余玩家继续对局（只剩 1 人时 `continued=false` + `last_player_remaining=true`）；
    /// `DisconnectForfeit`：立即结束本局（`continued=false`，不附 `last_player_remaining`）。
    pub fn forfeit(
        &mut self,
        pid: u8,
        reason: ForfeitReason,
        frame: u64,
        series_score_before: Option<u32>,
    ) -> Result<ForfeitOutcome, ForfeitError> {
        self.apply(pid, reason, frame, series_score_before, false)
    }

    /// 同设备踢出联动判负：固定 `reason="voluntary_forfeit"` 且 `via_same_device_kick=true`（v5.9 Q4 B）。
    pub fn forfeit_via_same_device_kick(
        &mut self,
        pid: u8,
        frame: u64,
        series_score_before: Option<u32>,
    ) -> Result<ForfeitOutcome, ForfeitError> {
        self.apply(
            pid,
            ForfeitReason::VoluntaryForfeit,
            frame,
            series_score_before,
            true,
        )
    }

    fn apply(
        &mut self,
        pid: u8,
        reason: ForfeitReason,
        frame: u64,
        series_score_before: Option<u32>,
        via_same_device_kick: bool,
    ) -> Result<ForfeitOutcome, ForfeitError> {
        if self.phase != RoomPhase::Playing {
            return Err(ForfeitError::NotInMatch);
        }
        if !self.roster.contains(&pid) {
            return Err(ForfeitError::UnknownPlayer);
        }
        // 房主对局中不发送普通 bye/判负：走“退出并解散房间”的 host_disbanded 结算与 room_closing。
        if pid == self.host_pid {
            return Err(ForfeitError::HostMustDisband);
        }
        if self.forfeited.contains(&pid) {
            return Err(ForfeitError::AlreadyForfeited);
        }
        self.forfeited.insert(pid);

        let remaining_players = self.remaining_players();
        // v5.0 Q3 A：掉线投票判负（disconnect_forfeit）立即结束本局；主动退出（voluntary_forfeit）
        // 仅当其余在房玩家 <= 1 时才结束（last_player_remaining）。
        let ends_now = reason == ForfeitReason::DisconnectForfeit || remaining_players.len() <= 1;
        let continued = !ends_now;
        let last_player_remaining =
            reason == ForfeitReason::VoluntaryForfeit && remaining_players.len() == 1;
        let message = PlayerForfeit {
            pid,
            reason,
            continued,
            frame,
            series_score_before,
            remaining_players,
            reserved_seat: true,
            via_same_device_kick: via_same_device_kick.then_some(true),
            last_player_remaining: last_player_remaining.then_some(true),
        };
        Ok(ForfeitOutcome {
            continued,
            last_player_remaining,
            match_ended: !continued,
            message,
            forfeited_by: self.forfeited_by(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coordinator_in_match(pids: &[u8]) -> ForfeitCoordinator {
        let mut c = ForfeitCoordinator::new(1);
        c.begin_match(pids.iter().copied());
        c
    }

    #[test]
    fn voluntary_forfeit_continues_and_keeps_reserved_seat() {
        let mut c = coordinator_in_match(&[1, 2, 3, 4]);
        assert!(c.in_match());
        assert_eq!(c.roster(), vec![1, 2, 3, 4]);
        assert_eq!(c.remaining_players(), vec![1, 2, 3, 4]);

        let out = c
            .forfeit(2, ForfeitReason::VoluntaryForfeit, 120, Some(1))
            .unwrap();
        assert!(out.continued);
        assert!(!out.last_player_remaining);
        assert!(!out.match_ended);
        assert_eq!(out.forfeited_by, vec![2]);
        let m = &out.message;
        assert_eq!(m.pid, 2);
        assert_eq!(m.reason, ForfeitReason::VoluntaryForfeit);
        assert!(m.continued);
        assert_eq!(m.frame, 120);
        assert_eq!(m.series_score_before, Some(1));
        assert_eq!(m.remaining_players, vec![1, 3, 4]);
        assert!(m.reserved_seat);
        assert_eq!(m.via_same_device_kick, None);
        assert_eq!(m.last_player_remaining, None);
        assert!(c.is_forfeited(2));
        assert!(!c.is_active(2));
        assert!(c.is_active(3));
        assert_eq!(c.remaining_players(), vec![1, 3, 4]);
        assert_eq!(c.forfeited_by(), vec![2]);
    }

    #[test]
    fn forfeit_rejections_for_lobby_host_unknown_and_duplicate() {
        let mut c = ForfeitCoordinator::new(1);
        // 等待大厅退出不判负。
        assert_eq!(
            c.forfeit(2, ForfeitReason::VoluntaryForfeit, 1, None),
            Err(ForfeitError::NotInMatch)
        );
        assert_eq!(ForfeitError::NotInMatch.code(), "not_in_match");

        c.begin_match([1, 2, 3]);
        assert_eq!(
            c.forfeit(9, ForfeitReason::VoluntaryForfeit, 2, None),
            Err(ForfeitError::UnknownPlayer)
        );
        assert_eq!(ForfeitError::UnknownPlayer.code(), "unknown_player");
        // 房主对局中只能“退出并解散房间”，不走 player_forfeit。
        assert_eq!(
            c.forfeit(1, ForfeitReason::VoluntaryForfeit, 3, None),
            Err(ForfeitError::HostMustDisband)
        );
        assert_eq!(
            c.forfeit(1, ForfeitReason::DisconnectForfeit, 3, None),
            Err(ForfeitError::HostMustDisband)
        );
        assert_eq!(
            ForfeitError::HostMustDisband.code(),
            "host_disband_required"
        );
        assert!(!c.is_forfeited(1));

        c.forfeit(2, ForfeitReason::VoluntaryForfeit, 4, None)
            .unwrap();
        assert_eq!(
            c.forfeit(2, ForfeitReason::VoluntaryForfeit, 5, None),
            Err(ForfeitError::AlreadyForfeited)
        );
        assert_eq!(ForfeitError::AlreadyForfeited.code(), "already_forfeited");
        assert_eq!(c.forfeited_by(), vec![2]);
    }

    #[test]
    fn last_player_remaining_ends_match_when_one_left() {
        let mut c = coordinator_in_match(&[1, 2, 3]);
        let first = c
            .forfeit(3, ForfeitReason::VoluntaryForfeit, 10, None)
            .unwrap();
        assert!(first.continued);
        assert_eq!(first.message.remaining_players, vec![1, 2]);

        let second = c
            .forfeit(2, ForfeitReason::VoluntaryForfeit, 20, Some(0))
            .unwrap();
        assert!(!second.continued);
        assert!(second.last_player_remaining);
        assert!(second.match_ended);
        assert_eq!(second.forfeited_by, vec![2, 3]);
        let m = &second.message;
        assert!(!m.continued);
        assert_eq!(m.remaining_players, vec![1]);
        assert_eq!(m.last_player_remaining, Some(true));
        assert!(m.reserved_seat);
        assert_eq!(c.remaining_players(), vec![1]);
    }

    #[test]
    fn disconnect_forfeit_ends_match_immediately_and_accumulates() {
        let mut c = coordinator_in_match(&[1, 2, 3, 4]);
        // 掉线投票判负：立即结束本局（continued=false），不附 last_player_remaining。
        let out = c
            .forfeit(3, ForfeitReason::DisconnectForfeit, 300, None)
            .unwrap();
        assert!(!out.continued);
        assert!(out.match_ended);
        assert!(!out.last_player_remaining);
        assert_eq!(out.message.reason, ForfeitReason::DisconnectForfeit);
        assert_eq!(out.message.series_score_before, None);
        assert_eq!(out.message.via_same_device_kick, None);
        assert!(out.message.reserved_seat);
        assert_eq!(out.message.remaining_players, vec![1, 2, 4]);
        assert_eq!(out.message.last_player_remaining, None);
        assert_eq!(out.forfeited_by, vec![3]);

        // 此前已主动退出者保留在累计 forfeited_by[] 中（升序）。
        let mut c = coordinator_in_match(&[1, 2, 3, 4]);
        let quit = c
            .forfeit(4, ForfeitReason::VoluntaryForfeit, 10, Some(2))
            .unwrap();
        assert!(quit.continued);
        assert_eq!(quit.forfeited_by, vec![4]);
        let out = c
            .forfeit(2, ForfeitReason::DisconnectForfeit, 340, None)
            .unwrap();
        assert!(!out.continued);
        assert_eq!(out.message.remaining_players, vec![1, 3]);
        assert_eq!(out.message.last_player_remaining, None);
        assert_eq!(out.forfeited_by, vec![2, 4]);
    }

    #[test]
    fn same_device_kick_forfeit_marks_flag_and_uses_voluntary_reason() {
        let mut c = coordinator_in_match(&[1, 2, 3]);
        let out = c.forfeit_via_same_device_kick(2, 55, Some(3)).unwrap();
        let m = &out.message;
        assert_eq!(m.reason, ForfeitReason::VoluntaryForfeit);
        assert_eq!(m.via_same_device_kick, Some(true));
        assert_eq!(m.series_score_before, Some(3));
        assert_eq!(m.frame, 55);
        assert!(m.continued);
        assert_eq!(m.remaining_players, vec![1, 3]);
        assert!(m.reserved_seat);
        assert_eq!(m.last_player_remaining, None);
        assert_eq!(out.forfeited_by, vec![2]);

        // 联动判负也只算一次，重复返回 AlreadyForfeited。
        assert_eq!(
            c.forfeit_via_same_device_kick(2, 56, None),
            Err(ForfeitError::AlreadyForfeited)
        );
        // 房主同样不适用。
        assert_eq!(
            c.forfeit_via_same_device_kick(1, 57, None),
            Err(ForfeitError::HostMustDisband)
        );
    }

    #[test]
    fn return_to_lobby_resets_and_new_match_clears_forfeited() {
        let mut c = coordinator_in_match(&[1, 2, 3]);
        c.forfeit(3, ForfeitReason::VoluntaryForfeit, 1, None)
            .unwrap();
        assert_eq!(c.forfeited_by(), vec![3]);

        c.return_to_lobby();
        assert_eq!(c.phase(), RoomPhase::Lobby);
        assert!(c.roster().is_empty());
        assert!(c.forfeited_by().is_empty());
        assert!(c.remaining_players().is_empty());
        assert_eq!(
            c.forfeit(2, ForfeitReason::VoluntaryForfeit, 2, None),
            Err(ForfeitError::NotInMatch)
        );

        c.begin_match([1, 2, 3]);
        assert!(c.forfeited_by().is_empty());
        assert!(c.is_active(3));
        assert_eq!(c.remaining_players(), vec![1, 2, 3]);
        let out = c
            .forfeit(2, ForfeitReason::VoluntaryForfeit, 3, None)
            .unwrap();
        assert_eq!(out.forfeited_by, vec![2]);
    }
}
