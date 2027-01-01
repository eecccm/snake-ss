//! 强制释放保留席位（`release_reserved_seat` / `seat_released`）离线协调器
//! （纯离线，无网络 IO / 无时钟）：把大厅的席位状态整理成二次确认框内容，执行强释并
//! 生成可 JSON 往返的 `seat_released` 广播、倒计时联动结果与后续接线提示。
//!
//! 对应方案 R171 / R176 / R177 / R191 / R193 / R205 / R214 / R215、§6.1、§7.1、§10.1、§10.2：
//! - 仅房主（`not_host`）、仅等待大厅（`not_in_lobby`）、仅针对“掉线等待超时保留席位的离线玩家”
//!   或“已主动退出/被判负/`withdrawn` 且当前未以玩家身份在线”的保留席位；目标在线（重连先成功）
//!   返回 `seat_not_releasable(reason="target_online")`，释放后只剩房主一人返回
//!   `seat_not_releasable(reason="would_leave_only_host")`，其余不可释放目标统一
//!   `seat_not_releasable(reason="seat_not_releasable")`；
//! - 同设备当前有观众会话（在线或占位）时，确认框必须列出其昵称与 `sid` 并勾选“我已知晓”，
//!   未勾选返回 `same_device_ack_required`；强释只释放玩家保留席位，不影响该设备观众会话、
//!   不拉黑、不消耗票据；
//! - 成功后广播 `seat_released(target_pid, reason="host_force_release", remaining_players, seats_free)`，
//!   原 `rejoin_token` 立即失效（由注入的 `RejoinBook` 撤销），不写入 `forfeited_by[]`（非本局判负），
//!   写审计事件 `seat_force_released(pid, round_no=null)`；
//! - 系列赛会计：注入的 `SeriesLedger` 把目标标为 `withdrawn=true`（保留已有胜场/积分、失去冠军
//!   资格）；若此后只剩 1 名有冠军资格真人，`series_choice_prompt` 返回该 pid，供调用方立即按
//!   既有 30 秒规则发送 `series_last_choice_req`（唯一有资格者为 AI 时账本自行结算，不返回）；
//! - 倒计时联动：3 秒 `auto_start_countdown` 期间强释成功时由 `Lobby` 立即输出
//!   `auto_start_cancelled(reason="seat_released")`，并按新名单决定是否重新倒计时
//!   （`countdown_cancelled` / `countdown_rearmed_start_at_ms`）；释放后若仍不满足 R158/R159
//!   开局门禁，`start_gate` 为 `Unmet`（开始按钮置灰并列出缺员/未就绪名单）。
//!
//! 边界：不发送/加密消息，不改观战席与黑名单，不管理隐身观战会话（仅在确认框给出
//! `invisible_spectator_allowed` 口径），不写 `SeriesLedger` 的 `force_released` 展示标记
//! （`series.rs` 的 `SeriesStanding` 尚无该字段，后续随录像/摘要落盘一并接线）。

use crate::lobby::{
    AutoStartCancelReason, HOST_PID, Lobby, LobbyError, LobbyEvent, RoomPhase, SeatStatus,
};
use crate::messages::{SeatReleaseReason, SeatReleased};
use crate::rejoin::{RejoinBook, RejoinSeat};
use crate::series::SeriesLedger;
use serde::{Deserialize, Serialize};

/// 强释被拒的细分原因（`seat_not_releasable.reason` 口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatReleaseBlock {
    /// 目标不存在、目标为房主，或席位状态不满足可释放条件。
    SeatNotReleasable,
    /// 目标当前在线（重连先成功，按主机串行裁决拒绝强释，R215）。
    TargetOnline,
    /// 释放后房内只剩房主一人（无其他真人/AI 席位，R176）。
    WouldLeaveOnlyHost,
}

impl SeatReleaseBlock {
    /// 与 `Lobby` 一致的 `seat_not_releasable.reason` 字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            SeatReleaseBlock::SeatNotReleasable => "seat_not_releasable",
            SeatReleaseBlock::TargetOnline => "target_online",
            SeatReleaseBlock::WouldLeaveOnlyHost => "would_leave_only_host",
        }
    }
}

/// 强制释放失败原因（`code()` 为线协议错误码）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeatReleaseError {
    /// 请求者不是房主。
    NotHost,
    /// 当前不在等待大厅。
    NotInLobby,
    /// 目标不可释放（细分见 [`SeatReleaseError::block`]）。
    SeatNotReleasable(SeatReleaseBlock),
    /// 同设备有观众会话但未勾选“我已知晓”（`ack_same_device_spectator=false`）。
    SameDeviceAckRequired,
}

impl SeatReleaseError {
    pub const fn code(self) -> &'static str {
        match self {
            SeatReleaseError::NotHost => "not_host",
            SeatReleaseError::NotInLobby => "not_in_lobby",
            SeatReleaseError::SeatNotReleasable(_) => "seat_not_releasable",
            SeatReleaseError::SameDeviceAckRequired => "same_device_ack_required",
        }
    }

    /// 仅 `seat_not_releasable` 时给出细分原因（对应 `seat_not_releasable.reason`）。
    pub const fn block(self) -> Option<SeatReleaseBlock> {
        match self {
            SeatReleaseError::SeatNotReleasable(block) => Some(block),
            _ => None,
        }
    }
}

impl From<SeatReleaseError> for &'static str {
    fn from(e: SeatReleaseError) -> Self {
        e.code()
    }
}

fn map_lobby_error(err: LobbyError) -> SeatReleaseError {
    match err {
        LobbyError::NotHost => SeatReleaseError::NotHost,
        LobbyError::NotInLobby => SeatReleaseError::NotInLobby,
        LobbyError::SameDeviceAckRequired => SeatReleaseError::SameDeviceAckRequired,
        LobbyError::SeatNotReleasable { reason } => {
            SeatReleaseError::SeatNotReleasable(match reason.as_str() {
                "target_online" => SeatReleaseBlock::TargetOnline,
                "would_leave_only_host" => SeatReleaseBlock::WouldLeaveOnlyHost,
                _ => SeatReleaseBlock::SeatNotReleasable,
            })
        }
        _ => SeatReleaseError::SeatNotReleasable(SeatReleaseBlock::SeatNotReleasable),
    }
}

/// 同设备在本房的观众会话条目（强释确认框必须列出昵称与 `sid`，R205）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SameDeviceSpectator {
    pub sid: u32,
    pub name: String,
    /// 观众当前是否在线（掉线等待期间的观众席位同样占位并列出）。
    pub online: bool,
}

/// 强释前可保留的系列赛成绩（由注入的 `SeriesLedger` 读出；强释后仍保留但不具冠军资格）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreservedSeriesScore {
    pub wins: u32,
    pub points: u32,
}

/// 强释二次确认框内容（客户端据此展示“释放席位、token 失效、不拉黑、不解绑观众会话”等声明）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatReleaseConfirmation {
    pub target_pid: u8,
    pub target_name: String,
    /// 目标当前席位状态（`reserved` / `withdrawn` / 掉线中的 `active`）。
    pub target_seat: SeatStatus,
    /// 恒为 `true`：原 `rejoin_token` 强释后立即失效。
    pub rejoin_token_invalidated: bool,
    /// 恒为 `false`：强释不把设备加入拉黑名单。
    pub device_banned: bool,
    /// 恒为 `true`：只释放玩家保留席位，不影响该设备当前的观众会话/票据。
    pub spectator_session_unaffected: bool,
    /// 进行中系列赛里目标的已有胜场/积分（`None` 表示非系列赛或未注入账本）。
    pub series_score_preserved: Option<PreservedSeriesScore>,
    /// 当前系列赛是否锁定（`lobby.series_locked`）。
    pub series_locked: bool,
    /// 系列赛未锁定时，释放后可按新玩家重新加入（新 pid、新 `join_seq`、积分 0）。
    pub can_rejoin_as_new_player: bool,
    /// 恒为 `true`：释放后可按新观众重新观战（不拉黑、不消耗票据）。
    pub can_rejoin_as_new_spectator: bool,
    /// 系列赛锁定期间（同系列赛未结束）被强释者可按普通观战入口进入“隐身观战”（R214）。
    pub invisible_spectator_allowed: bool,
    /// 同设备当前在本房的观众会话（无则为空）。
    pub same_device_spectators: Vec<SameDeviceSpectator>,
    /// 为 `true` 时必须勾选“我已知晓”并随请求发送 `ack_same_device_spectator=true`。
    pub requires_same_device_ack: bool,
}

/// 仅查询目标同设备在本房的观众会话（确认框与 `requires_same_device_ack` 共用）。
pub fn same_device_spectators(lobby: &Lobby, target_pid: u8) -> Vec<SameDeviceSpectator> {
    let Some(target) = lobby.players.iter().find(|p| p.pid == target_pid) else {
        return Vec::new();
    };
    let Some(dev) = target.device_id.as_deref() else {
        return Vec::new();
    };
    lobby
        .spectators
        .iter()
        .filter(|s| s.device_id.as_deref() == Some(dev))
        .map(|s| SameDeviceSpectator {
            sid: s.sid,
            name: s.name.clone(),
            online: s.online,
        })
        .collect()
}

/// 目标当前是否满足“可被强释”的大厅条件（不含同设备观众确认）。
fn eligibility_block(lobby: &Lobby, target_pid: u8) -> Option<SeatReleaseBlock> {
    let Some(target) = lobby.players.iter().find(|p| p.pid == target_pid) else {
        return Some(SeatReleaseBlock::SeatNotReleasable);
    };
    if target.is_host {
        return Some(SeatReleaseBlock::SeatNotReleasable);
    }
    // 与 `Lobby::force_release_seat` 同口径：仅离线且席位为 Active（掉线等待中）/Reserved/Withdrawn。
    let eligible = !target.online
        && matches!(
            target.seat,
            SeatStatus::Active | SeatStatus::Reserved | SeatStatus::Withdrawn
        );
    if !eligible {
        return Some(if target.online {
            SeatReleaseBlock::TargetOnline
        } else {
            SeatReleaseBlock::SeatNotReleasable
        });
    }
    if lobby.players.len() == 2 {
        return Some(SeatReleaseBlock::WouldLeaveOnlyHost);
    }
    None
}

/// 生成强释二次确认框内容（只读，不改任何状态；拒绝口径与 [`release_reserved_seat`] 一致）。
pub fn seat_release_confirmation(
    lobby: &Lobby,
    ledger: Option<&SeriesLedger>,
    requester_pid: u8,
    target_pid: u8,
) -> Result<SeatReleaseConfirmation, SeatReleaseError> {
    if requester_pid != HOST_PID {
        return Err(SeatReleaseError::NotHost);
    }
    if lobby.phase != RoomPhase::Lobby {
        return Err(SeatReleaseError::NotInLobby);
    }
    if let Some(block) = eligibility_block(lobby, target_pid) {
        return Err(SeatReleaseError::SeatNotReleasable(block));
    }
    let target = lobby.players.iter().find(|p| p.pid == target_pid).ok_or(
        SeatReleaseError::SeatNotReleasable(SeatReleaseBlock::SeatNotReleasable),
    )?;
    let preserved = ledger.and_then(|led| {
        led.players()
            .iter()
            .find(|p| p.pid == target_pid)
            .map(|p| PreservedSeriesScore {
                wins: p.wins,
                points: p.points,
            })
    });
    let same_device_spectators = same_device_spectators(lobby, target_pid);
    let requires_same_device_ack = !same_device_spectators.is_empty();
    let series_locked = lobby.series_locked;
    Ok(SeatReleaseConfirmation {
        target_pid,
        target_name: target.name.clone(),
        target_seat: target.seat,
        rejoin_token_invalidated: true,
        device_banned: false,
        spectator_session_unaffected: true,
        series_score_preserved: preserved,
        series_locked,
        can_rejoin_as_new_player: !series_locked,
        can_rejoin_as_new_spectator: true,
        invisible_spectator_allowed: series_locked,
        same_device_spectators,
        requires_same_device_ack,
    })
}

/// 强释后写入录像/审计流的事件（`seat_force_released(pid, round_no=null)`，非本局判负）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SeatReleaseAuditEvent {
    SeatForceReleased { pid: u8, round_no: Option<u32> },
}

impl SeatReleaseAuditEvent {
    pub const fn seat_force_released(pid: u8) -> Self {
        Self::SeatForceReleased {
            pid,
            round_no: None,
        }
    }
}

/// 强释后的开局门禁状态（`Unmet` 时客户端把开始按钮置灰并就地显示缺员/未就绪名单）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum StartGateStatus {
    Ready,
    Unmet {
        /// 仍缺多少名在线真人/AI 才达到最少 2 人开局（0 表示人数已够，只是有人未就绪/未归）。
        need_more_players: u8,
        /// 尚未回到等待大厅并 `ready` 的非房主真人玩家 pid（升序）。
        unready_pids: Vec<u8>,
    },
}

/// 强释成功后的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatReleaseOutcome {
    /// 广播用 `seat_released` 消息体。
    pub message: SeatReleased,
    /// 是否因本次强释取消了正在进行的 3 秒倒计时（`auto_start_cancelled(reason="seat_released")`）。
    pub countdown_cancelled: bool,
    /// 若新名单满足条件自动重新进入倒计时，给出新的 `start_at_ms`。
    pub countdown_rearmed_start_at_ms: Option<u64>,
    /// 释放后的开局门禁状态（R158/R159）。
    pub start_gate: StartGateStatus,
    /// 注入 `RejoinBook` 时：是否确实撤销了目标的原 `rejoin_token`（无账本时为 `None`）。
    pub rejoin_token_revoked: Option<bool>,
    /// 注入 `SeriesLedger` 且目标在名册内时：强释后唯一有冠军资格真人的 pid（R191，
    /// 调用方据此立即发送 `series_last_choice_req`）；无此情形为 `None`。
    pub series_choice_prompt: Option<u8>,
    /// 写入录像/审计流的事件。
    pub audit_event: SeatReleaseAuditEvent,
    /// 大厅原始事件（含 `members_updated` 等，供调用方按既有事件流转发）。
    pub events: Vec<LobbyEvent>,
}

/// 房主强制释放保留席位（等待大厅）。
///
/// 串行裁决（R215）：目标已重连回原席（`online=true`）时返回 `seat_not_releasable(target_online)`
/// 且不改变任何状态；强释先成功则撤销原 `rejoin_token`，随后重连被拒。
/// `rejoin` / `ledger` 为可选注入（`None` 时跳过对应账本操作，`rejoin_token_revoked=None`）。
pub fn release_reserved_seat(
    lobby: &mut Lobby,
    requester_pid: u8,
    target_pid: u8,
    ack_same_device_spectator: bool,
    now_ms: u64,
    rejoin: Option<&mut RejoinBook>,
    ledger: Option<&mut SeriesLedger>,
) -> Result<SeatReleaseOutcome, SeatReleaseError> {
    let events = lobby
        .force_release_seat(requester_pid, target_pid, ack_same_device_spectator, now_ms)
        .map_err(map_lobby_error)?;

    let mut message: Option<SeatReleased> = None;
    let mut countdown_cancelled = false;
    let mut countdown_rearmed_start_at_ms = None;
    for event in &events {
        match event {
            LobbyEvent::SeatReleased {
                target_pid: pid,
                remaining_players,
                seats_free,
            } => {
                message = Some(SeatReleased {
                    target_pid: *pid,
                    reason: SeatReleaseReason::HostForceRelease,
                    remaining_players: *remaining_players,
                    seats_free: *seats_free,
                });
            }
            LobbyEvent::AutoStartCancelled {
                reason: AutoStartCancelReason::SeatReleased,
            } => countdown_cancelled = true,
            LobbyEvent::AutoStartCountdown { start_at_ms, .. } => {
                countdown_rearmed_start_at_ms = Some(*start_at_ms);
            }
            _ => {}
        }
    }
    let message = message.ok_or(SeatReleaseError::SeatNotReleasable(
        SeatReleaseBlock::SeatNotReleasable,
    ))?;

    let start_gate = match lobby.start_gate() {
        Ok(()) => StartGateStatus::Ready,
        Err(LobbyError::StartRequirementsUnmet {
            need_more_players,
            unready_pids,
            ..
        }) => StartGateStatus::Unmet {
            need_more_players,
            unready_pids,
        },
        Err(_) => StartGateStatus::Unmet {
            need_more_players: 0,
            unready_pids: Vec::new(),
        },
    };

    let rejoin_token_revoked =
        rejoin.map(|book| book.revoke(RejoinSeat::Player { pid: target_pid }));

    let mut series_choice_prompt = None;
    if let Some(led) = ledger
        && led.players().iter().any(|p| p.pid == target_pid)
    {
        // 保留已有胜场/积分并标 withdrawn=true（不具冠军资格）；未知玩家不出现在账本时不改动。
        let _ = led.set_withdrawn(target_pid, true);
        series_choice_prompt = led.last_choice_prompt();
    }

    Ok(SeatReleaseOutcome {
        message,
        countdown_cancelled,
        countdown_rearmed_start_at_ms,
        start_gate,
        rejoin_token_revoked,
        series_choice_prompt,
        audit_event: SeatReleaseAuditEvent::seat_force_released(target_pid),
        events,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lobby::RoomConfig;
    use crate::messages::SeriesMode;
    use crate::series::{RoundInput, SeriesConfig};

    fn lobby_with(non_host_players: usize) -> Lobby {
        let mut l = Lobby::new(
            RoomConfig::default(),
            "ROOM01",
            "房主",
            Some("dev-h".into()),
        )
        .unwrap();
        for i in 0..non_host_players {
            l.join_human(
                &format!("玩家{}", i + 2),
                Some(format!("dev-p{}", i + 2)),
                100 + i as u64,
            )
            .unwrap();
        }
        l
    }

    fn ledger_three() -> SeriesLedger {
        let mut led = SeriesLedger::new(
            "s-1",
            SeriesConfig {
                mode: SeriesMode::FirstToN,
                target_n: 3,
                rounds: 3,
            },
        )
        .unwrap();
        for pid in 1..=3 {
            led.add_player(pid, false);
        }
        led
    }

    #[test]
    fn confirmation_lists_same_device_spectator_and_preserved_score() {
        let mut l = lobby_with(2); // 房主 + pid 2 + pid 3（释放后不会只剩房主）
        l.series_locked = true;
        l.series_active = true;
        l.join_spectator("观众甲", Some("dev-p2".into()), 120)
            .unwrap();
        l.withdraw_player(2, 130).unwrap();
        assert_eq!(l.players[1].seat, SeatStatus::Withdrawn);

        let mut led = ledger_three();
        led.record_round(RoundInput {
            match_id: "m-1".into(),
            winner: Some(2),
            alive: vec![2],
            active: vec![1, 2, 3],
            forfeited_by: vec![],
        })
        .unwrap();

        let c = seat_release_confirmation(&l, Some(&led), 1, 2).unwrap();
        assert_eq!(c.target_pid, 2);
        assert_eq!(c.target_name, "玩家2");
        assert_eq!(c.target_seat, SeatStatus::Withdrawn);
        assert!(c.rejoin_token_invalidated);
        assert!(!c.device_banned);
        assert!(c.spectator_session_unaffected);
        assert_eq!(
            c.series_score_preserved,
            Some(PreservedSeriesScore { wins: 1, points: 1 })
        );
        assert!(c.series_locked);
        assert!(!c.can_rejoin_as_new_player);
        assert!(c.can_rejoin_as_new_spectator);
        assert!(c.invisible_spectator_allowed);
        assert_eq!(
            c.same_device_spectators,
            vec![SameDeviceSpectator {
                sid: 1,
                name: "观众甲".into(),
                online: true,
            }]
        );
        assert!(c.requires_same_device_ack);

        // 非锁定、无同设备观众：可作新玩家重入、无需额外勾选。
        let mut l2 = lobby_with(2);
        l2.withdraw_player(2, 130).unwrap();
        let c2 = seat_release_confirmation(&l2, None, 1, 2).unwrap();
        assert_eq!(c2.target_seat, SeatStatus::Reserved);
        assert!(c2.series_score_preserved.is_none());
        assert!(!c2.series_locked);
        assert!(c2.can_rejoin_as_new_player);
        assert!(!c2.invisible_spectator_allowed);
        assert!(c2.same_device_spectators.is_empty());
        assert!(!c2.requires_same_device_ack);
    }

    #[test]
    fn release_rejects_non_host_and_playing_phase() {
        let mut l = lobby_with(1);
        l.player_disconnected(2, 110).unwrap();

        assert_eq!(
            seat_release_confirmation(&l, None, 2, 2).unwrap_err(),
            SeatReleaseError::NotHost
        );
        let err = release_reserved_seat(&mut l, 2, 2, false, 200, None, None).unwrap_err();
        assert_eq!(err, SeatReleaseError::NotHost);
        assert_eq!(err.code(), "not_host");

        // 进入对局（AI 补位满足人数，再手动开始）。
        let mut l = lobby_with(1);
        l.add_ai(1, crate::lobby::AiDifficulty::Normal, 140)
            .unwrap();
        l.set_ready(2, true, 150).unwrap();
        l.start_manual(1, 200).unwrap();
        assert_eq!(l.phase, RoomPhase::Playing);
        let err = release_reserved_seat(&mut l, 1, 3, false, 300, None, None).unwrap_err();
        assert_eq!(err, SeatReleaseError::NotInLobby);
        assert_eq!(err.code(), "not_in_lobby");
    }

    #[test]
    fn release_requires_same_device_ack_then_succeeds() {
        let mut l = lobby_with(2); // 房主 + pid2 + pid3
        l.join_spectator("观众甲", Some("dev-p2".into()), 120)
            .unwrap();
        l.withdraw_player(2, 130).unwrap();
        l.set_ready(3, true, 140).unwrap();

        let err = release_reserved_seat(&mut l, 1, 2, false, 200, None, None).unwrap_err();
        assert_eq!(err, SeatReleaseError::SameDeviceAckRequired);
        assert_eq!(err.code(), "same_device_ack_required");
        // 被拒时状态完全不变。
        assert!(l.players.iter().any(|p| p.pid == 2));
        assert_eq!(l.spectators.len(), 1);

        let out = release_reserved_seat(&mut l, 1, 2, true, 200, None, None).unwrap();
        assert_eq!(
            out.message,
            SeatReleased {
                target_pid: 2,
                reason: SeatReleaseReason::HostForceRelease,
                remaining_players: 2,
                seats_free: 2,
            }
        );
        let v = serde_json::to_value(&out.message).unwrap();
        assert_eq!(v["target_pid"], 2);
        assert_eq!(v["reason"], "host_force_release");
        // 强释后：玩家席位移除并记入 standings（withdrawn + force_released），观众会话保留。
        assert!(!l.players.iter().any(|p| p.pid == 2));
        assert!(
            l.standings
                .iter()
                .any(|s| s.pid == 2 && s.withdrawn && s.force_released)
        );
        assert_eq!(l.spectators.len(), 1);
        assert!(l.spectators[0].online);
        // 不写入本局判负名单：事件只有席位释放与成员刷新（无 player_forfeit 语义）。
        assert!(out.events.contains(&LobbyEvent::SeatReleased {
            target_pid: 2,
            remaining_players: 2,
            seats_free: 2,
        }));
        assert!(out.events.contains(&LobbyEvent::MembersUpdated));
        assert!(!out.events.iter().any(|e| matches!(
            e,
            LobbyEvent::StartMatch { .. } | LobbyEvent::AutoStartCountdown { .. }
        )));
        // 剩余房主（在线）+ pid3（已就绪）→ 门禁满足。
        assert_eq!(out.start_gate, StartGateStatus::Ready);
        assert!(!out.countdown_cancelled);
        assert_eq!(out.countdown_rearmed_start_at_ms, None);
        assert_eq!(out.rejoin_token_revoked, None);
        assert_eq!(out.series_choice_prompt, None);
        let ev = serde_json::to_value(&out.audit_event).unwrap();
        assert_eq!(
            ev,
            serde_json::json!({"type": "seat_force_released", "pid": 2, "round_no": null})
        );
    }

    #[test]
    fn release_refusals_cover_online_host_unknown_and_only_host() {
        let mut l = lobby_with(1); // 房主 + pid2（在线）
        // 目标在线：重连先成功，强释串行裁决失败。
        let err = release_reserved_seat(&mut l, 1, 2, false, 200, None, None).unwrap_err();
        assert_eq!(
            err,
            SeatReleaseError::SeatNotReleasable(SeatReleaseBlock::TargetOnline)
        );
        assert_eq!(err.code(), "seat_not_releasable");
        assert_eq!(err.block().unwrap().as_str(), "target_online");
        assert!(l.players.iter().any(|p| p.pid == 2));

        // 释放后只剩房主一人。
        l.player_disconnected(2, 210).unwrap();
        let err = release_reserved_seat(&mut l, 1, 2, false, 220, None, None).unwrap_err();
        assert_eq!(
            err,
            SeatReleaseError::SeatNotReleasable(SeatReleaseBlock::WouldLeaveOnlyHost)
        );
        assert_eq!(err.block().unwrap().as_str(), "would_leave_only_host");
        assert!(l.players.iter().any(|p| p.pid == 2));

        // 目标为房主 / 不存在：统一 seat_not_releasable。
        let mut l = lobby_with(2);
        l.player_disconnected(2, 210).unwrap();
        for target in [1u8, 99u8] {
            let err = release_reserved_seat(&mut l, 1, target, true, 220, None, None).unwrap_err();
            assert_eq!(
                err,
                SeatReleaseError::SeatNotReleasable(SeatReleaseBlock::SeatNotReleasable)
            );
            assert_eq!(err.block().unwrap().as_str(), "seat_not_releasable");
        }
        assert_eq!(l.players.len(), 3);
    }

    #[test]
    fn release_cancels_running_countdown_and_reports_unmet_gate() {
        let config = RoomConfig {
            auto_start_on_ready: true,
            ..RoomConfig::default()
        };
        let mut l = Lobby::new(config, "ROOM01", "房主", Some("dev-h".into())).unwrap();
        l.join_human("玩家二", Some("dev-p2".into()), 100).unwrap();
        l.join_human("玩家三", Some("dev-p3".into()), 110).unwrap();
        l.set_ready(2, true, 120).unwrap();
        l.set_ready(3, true, 130).unwrap();
        assert!(l.countdown.is_some());
        // 构造“倒计时进行中且存在可强释离线保留席位”的并发态（名单已满足门禁后 pid3 离线）。
        l.countdown = Some(crate::lobby::Countdown {
            start_at_ms: 5_000,
            paused: None,
        });
        l.players[2].online = false;
        l.players[2].ready = false;
        l.players[2].seat = SeatStatus::Reserved;

        let out = release_reserved_seat(&mut l, 1, 3, false, 1_000, None, None).unwrap();
        assert!(out.countdown_cancelled);
        assert!(out.events.iter().any(|e| matches!(
            e,
            LobbyEvent::AutoStartCancelled {
                reason: AutoStartCancelReason::SeatReleased
            }
        )));
        assert!(out.events.iter().any(|e| matches!(
            e,
            LobbyEvent::AutoStartCountdown {
                start_at_ms: 4_000,
                ..
            }
        )));
        assert_eq!(out.countdown_rearmed_start_at_ms, Some(4_000));
        assert_eq!(l.countdown.as_ref().map(|c| c.start_at_ms), Some(4_000));
        assert_eq!(l.players.len(), 2);
        assert_eq!(out.message.remaining_players, 2);
        assert_eq!(out.message.seats_free, 2);
        // 新名单只剩房主 + 已就绪的 pid2：门禁满足，故才可能自动重新倒计时。
        assert_eq!(out.start_gate, StartGateStatus::Ready);
    }

    #[test]
    fn release_revokes_rejoin_token_and_marks_series_withdrawn() {
        let mut l = lobby_with(2); // 房主 + pid2 + pid3
        l.series_locked = true;
        l.series_active = true;
        l.withdraw_player(2, 120).unwrap();
        l.withdraw_player(3, 130).unwrap();
        assert_eq!(l.players[1].seat, SeatStatus::Withdrawn);
        assert_eq!(l.players[2].seat, SeatStatus::Withdrawn);

        // 系列赛：pid2 赢过一局；pid3 已 withdrawn；强释 pid2 后只剩房主 pid1 有资格 → 需要 30 秒选择。
        let mut led = ledger_three();
        led.record_round(RoundInput {
            match_id: "m-1".into(),
            winner: Some(2),
            alive: vec![2],
            active: vec![1, 2, 3],
            forfeited_by: vec![],
        })
        .unwrap();
        led.set_withdrawn(3, true).unwrap();
        assert_eq!(led.last_choice_prompt(), None);

        let mut book = RejoinBook::new();
        let token = book.issue(RejoinSeat::Player { pid: 2 }, "dev-p2").unwrap();

        let out = release_reserved_seat(&mut l, 1, 2, false, 200, Some(&mut book), Some(&mut led))
            .unwrap();
        assert_eq!(out.rejoin_token_revoked, Some(true));
        assert!(book.resolve(&token, "dev-p2").is_none());
        assert!(book.token_for(RejoinSeat::Player { pid: 2 }).is_none());
        // 系列赛账本：积分保留、标 withdrawn、冠军资格只剩 pid1。
        let p2 = led.players().iter().find(|p| p.pid == 2).unwrap();
        assert_eq!((p2.wins, p2.points, p2.withdrawn), (1, 1, true));
        assert_eq!(led.qualified_pids(), vec![1]);
        assert_eq!(out.series_choice_prompt, Some(1));
        assert_eq!(out.message.remaining_players, 2);
        assert_eq!(out.message.seats_free, 2);
        // 剩余：房主（在线）+ pid3（withdrawn 离线未就绪）→ 门禁不满足（缺 1 名在线真人/AI，且 pid3 未归）。
        assert_eq!(
            out.start_gate,
            StartGateStatus::Unmet {
                need_more_players: 1,
                unready_pids: vec![3],
            }
        );

        // 无原令牌时撤销返回 false；未注入账本时 series_choice_prompt 为 None。
        let mut l2 = lobby_with(2);
        l2.series_active = true;
        l2.withdraw_player(2, 120).unwrap();
        let mut book = RejoinBook::new();
        let out = release_reserved_seat(&mut l2, 1, 2, false, 200, Some(&mut book), None).unwrap();
        assert_eq!(out.rejoin_token_revoked, Some(false));
        assert_eq!(out.series_choice_prompt, None);
    }
}
