//! 开局（`start`）、回到等待大厅（`return_lobby`）与新系列赛（`new_series`）离线流程规则
//! （纯离线，无网络 IO / 无时钟）：把 `Lobby` 与注入的 `WelcomeContext`/`SeriesSnapshot`
//! 组装成可 JSON 往返的线协议消息，并给出席位锁定/开始按钮可用性口径。
//!
//! 对应方案 R38 / R48 / R158 / R159、§6.1、§7.1、§9.4.3、§10.2：
//! - `start`：要求 `lobby.phase == Playing`（即已由 `Lobby::start_manual` / 倒计时到期产生
//!   `LobbyEvent::StartMatch`）且 `WelcomeContext.match_id`/`seed` 已注入；`room_kind` 按本局
//!   真人数量动态固化（≥2 真人 `multiplayer`，否则 `human_vs_ai`）；`spawn_assignments[]`
//!   由 `snake_core::assign_spawns` 按 §9.4.3（`join_seq + pid` 基础顺序 + `spawn_seed` 洗牌）
//!   为全部在座（`SeatStatus::Active`）玩家计算，预留/已退出席位不参赛；
//!   `frame=0`，`round_no` 取 `lobby.round_no`；
//! - 系列赛字段：仅“进行中的 `first_to_n`/`fixed_rounds` 系列赛（`series_id` 存在、未完成）”
//!   在 `start` 中携带 `series_locked=true`、`series_round_no = 已打局数 + 1` 与累计积分；
//!   `casual` 携带 `series_mode=casual` 但 `series_id=null`、`series_round_no=0`、`series_score=[]`、
//!   `series_locked=false`；`standalone` 或系列赛已结束/中止后的“开始下一局”一律降级为
//!   `series_id=null, series_mode=standalone, series_round_no=0, series_score=[], series_locked=false`
//!   （v4.9 Q4 C：必须另发 `new_series` 才开新系列赛）；
//! - `return_lobby`：要求 `lobby.phase == Lobby`（即已调用 `Lobby::return_to_lobby`）；下发成员
//!   列表、观战列表与积分榜记录；`series_locked = 进行中的 first_to_n/fixed_rounds 且未完成`；
//!   `allow_spectator_to_player = !series_locked && 有空余玩家席位`；
//!   `can_start_new_series = !series_locked`；`can_start_standalone = true`（等待大厅总可开一局
//!   独立对局，v4.9 Q4 C）；`withdrawn[]` 为 `SeatStatus::Withdrawn` 玩家 pid（升序）；
//! - `new_series`：仅等待大厅可发；模式只能是 `first_to_n`（1~7 胜）或 `fixed_rounds`（2~9 局），
//!   按 `series::SeriesConfig::validate` 校验范围；`series_round_no=0`、`series_score=[]`、
//!   `series_status=active`、`series_locked=true`；`series_target_n`/`series_rounds` 只填对应模式所需项。
//!
//! 边界：不推进 tick、不写录像、不改 `Lobby` 状态、不生成 `match_id`/`frame_seed`（由调用方
//! 注入 `WelcomeContext`），不计算系列赛积分（`SeriesLedger` 负责），不发送消息；未包含
//! `return_lobby.series_champion` 展示字段（方案仅在消息表出现一次，冠军由 `series_winner` 与
//! `standings`/`series_score` 推导展示）。

use crate::lobby::{Lobby, RoomKind, RoomPhase, SeatStatus};
use crate::messages::Board;
use crate::messages::{
    NewSeriesMessage, ReturnLobbyMessage, SeriesMode, SeriesSnapshot, SeriesStatus, StartMessage,
    WelcomeContext, WelcomePlayer, WelcomeSpectator,
};
use crate::series::SeriesConfig;
use snake_core::{
    GameConfig, PlayerConfig, PlayerKind as CorePlayerKind, SpawnAssignment, assign_spawns,
};

/// 构建开局/回大厅/新系列赛消息时的失败原因（`code()` 为离线错误码口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundFlowError {
    /// 当前不在等待大厅（如正在对局中调用 `build_return_lobby`/`build_new_series`）。
    NotInLobby,
    /// 当前不在对局中（未开局就调用 `build_start`）。
    NotInMatch,
    /// `WelcomeContext` 缺少已注入的 `match_id` 或 `seed`（或 `match_id` 为空串）。
    MissingMatchContext,
    /// 没有足够的参赛者生成出生槽位（在座玩家不足 2 人或没有真人）。
    NotEnoughPlayers,
    /// 新系列赛模式/参数不合法（`casual`/`standalone`、胜场不在 1~7、局数不在 2~9）。
    InvalidSeriesConfig,
}

impl RoundFlowError {
    pub const fn code(self) -> &'static str {
        match self {
            RoundFlowError::NotInLobby => "not_in_lobby",
            RoundFlowError::NotInMatch => "not_in_match",
            RoundFlowError::MissingMatchContext => "missing_match_context",
            RoundFlowError::NotEnoughPlayers => "not_enough_players",
            RoundFlowError::InvalidSeriesConfig => "invalid_series_config",
        }
    }
}

impl From<RoundFlowError> for &'static str {
    fn from(e: RoundFlowError) -> Self {
        e.code()
    }
}

/// 仅“进行中的 `first_to_n`/`fixed_rounds` 系列赛（有 `series_id` 且未完成/未中止）”锁定席位。
pub fn is_series_locked(series: &SeriesSnapshot) -> bool {
    matches!(
        series.series_mode,
        SeriesMode::FirstToN | SeriesMode::FixedRounds
    ) && series.series_id.is_some()
        && series.series_status == SeriesStatus::Active
}

/// 组装 `start` 消息体（调用前须已由 `Lobby` 开局进入 `Playing` 并注入 `WelcomeContext`）。
pub fn build_start(lobby: &Lobby, ctx: &WelcomeContext) -> Result<StartMessage, RoundFlowError> {
    if lobby.phase != RoomPhase::Playing {
        return Err(RoundFlowError::NotInMatch);
    }
    let match_id = ctx
        .match_id
        .as_deref()
        .filter(|m| !m.is_empty())
        .ok_or(RoundFlowError::MissingMatchContext)?;
    let frame_seed = ctx.seed.ok_or(RoundFlowError::MissingMatchContext)?;

    // 仅本局在座玩家参赛（保留席位/已退出不参赛）。
    let roster: Vec<&crate::lobby::PlayerSlot> = lobby
        .players
        .iter()
        .filter(|p| p.seat == SeatStatus::Active)
        .collect();
    let humans = roster
        .iter()
        .filter(|p| p.kind == crate::lobby::PlayerKind::Human)
        .count();
    let ais = roster.len().saturating_sub(humans);
    if roster.len() < 2 || humans == 0 || (humans < 2 && ais == 0) {
        return Err(RoundFlowError::NotEnoughPlayers);
    }
    let room_kind = if humans >= 2 {
        RoomKind::Multiplayer
    } else {
        RoomKind::HumanVsAi
    };

    let game_config = GameConfig {
        width: ctx.board.w,
        height: ctx.board.h,
        tick_ms: ctx.tick_ms,
        frame_seed,
        match_id: match_id.to_owned(),
        round_no: lobby.round_no,
        ..GameConfig::default()
    };
    let core_players: Vec<PlayerConfig> = roster
        .iter()
        .map(|p| PlayerConfig {
            pid: p.pid,
            name: p.name.clone(),
            join_seq: u64::from(p.join_seq),
            kind: match p.kind {
                crate::lobby::PlayerKind::Human => CorePlayerKind::Human,
                crate::lobby::PlayerKind::Ai => CorePlayerKind::Ai,
            },
            ai_difficulty: None,
        })
        .collect();
    let spawn_assignments: Vec<SpawnAssignment> = assign_spawns(&game_config, &core_players);

    let (series_id, series_mode, series_round_no, series_score, series_locked) =
        start_series_fields(&ctx.series);

    Ok(StartMessage {
        match_id: match_id.to_owned(),
        round_no: lobby.round_no,
        frame: 0,
        frame_seed,
        series_id,
        series_mode,
        series_round_no,
        series_score,
        series_locked,
        room_kind,
        spawn_assignments,
    })
}

fn start_series_fields(
    series: &SeriesSnapshot,
) -> (Option<String>, SeriesMode, u32, Vec<u32>, bool) {
    if is_series_locked(series) {
        (
            series.series_id.clone(),
            series.series_mode,
            series.series_round_no.saturating_add(1),
            series.series_score.clone(),
            true,
        )
    } else if series.series_mode == SeriesMode::Casual && series.series_id.is_none() {
        (None, SeriesMode::Casual, 0, Vec::new(), false)
    } else {
        (None, SeriesMode::Standalone, 0, Vec::new(), false)
    }
}

/// 组装 `return_lobby` 消息体（`end` 结算并调用 `Lobby::return_to_lobby` 之后）。
pub fn build_return_lobby(
    lobby: &Lobby,
    after_match_id: &str,
    series: &SeriesSnapshot,
    series_winner: Option<u8>,
) -> Result<ReturnLobbyMessage, RoundFlowError> {
    if lobby.phase != RoomPhase::Lobby {
        return Err(RoundFlowError::NotInLobby);
    }
    let locked = is_series_locked(series);
    let competitive = matches!(
        series.series_mode,
        SeriesMode::FirstToN | SeriesMode::FixedRounds
    ) && series.series_id.is_some();
    let (series_id, series_mode, series_round_no, series_score, series_complete, series_status) =
        if competitive {
            (
                series.series_id.clone(),
                series.series_mode,
                series.series_round_no,
                series.series_score.clone(),
                series.series_status == SeriesStatus::Completed,
                series.series_status,
            )
        } else {
            // 非系列赛（casual/standalone）：回大厅时无系列赛数据。
            (
                None,
                series.series_mode,
                0,
                Vec::new(),
                false,
                SeriesStatus::Active,
            )
        };
    let mut withdrawn: Vec<u8> = lobby
        .players
        .iter()
        .filter(|p| p.seat == SeatStatus::Withdrawn)
        .map(|p| p.pid)
        .collect();
    withdrawn.sort_unstable();
    withdrawn.dedup();

    let seats_free = lobby.seats_free();
    Ok(ReturnLobbyMessage {
        after_match_id: after_match_id.to_owned(),
        room_phase: RoomPhase::Lobby,
        players: lobby.players.iter().map(WelcomePlayer::from_slot).collect(),
        spectators: lobby
            .spectators
            .iter()
            .map(WelcomeSpectator::from_slot)
            .collect(),
        standings: lobby.standings.clone(),
        series_id,
        series_mode,
        series_round_no,
        series_score,
        series_complete,
        series_status,
        series_locked: locked,
        series_winner,
        withdrawn,
        allow_spectator_to_player: !locked && seats_free > 0,
        can_start_new_series: !locked,
        can_start_standalone: true,
    })
}

/// 组装 `new_series` 消息体：仅等待大厅、仅 `first_to_n`/`fixed_rounds` 且参数在合法范围。
pub fn build_new_series(
    lobby: &Lobby,
    series_id: impl Into<String>,
    mode: SeriesMode,
    target_n: Option<u8>,
    rounds: Option<u8>,
) -> Result<NewSeriesMessage, RoundFlowError> {
    if lobby.phase != RoomPhase::Lobby {
        return Err(RoundFlowError::NotInLobby);
    }
    let config = match mode {
        SeriesMode::FirstToN => {
            let mut c = SeriesConfig::for_mode(SeriesMode::FirstToN);
            if let Some(n) = target_n {
                c.target_n = n;
            }
            c
        }
        SeriesMode::FixedRounds => {
            let mut c = SeriesConfig::for_mode(SeriesMode::FixedRounds);
            if let Some(r) = rounds {
                c.rounds = r;
            }
            if target_n.is_some() {
                return Err(RoundFlowError::InvalidSeriesConfig);
            }
            c
        }
        SeriesMode::Casual | SeriesMode::Standalone => {
            return Err(RoundFlowError::InvalidSeriesConfig);
        }
    };
    if mode == SeriesMode::FirstToN && rounds.is_some() {
        return Err(RoundFlowError::InvalidSeriesConfig);
    }
    if config.validate().is_err() {
        return Err(RoundFlowError::InvalidSeriesConfig);
    }
    Ok(NewSeriesMessage {
        series_id: series_id.into(),
        series_mode: mode,
        series_target_n: (mode == SeriesMode::FirstToN).then_some(config.target_n),
        series_rounds: (mode == SeriesMode::FixedRounds).then_some(config.rounds),
        series_round_no: 0,
        series_score: Vec::new(),
        series_status: SeriesStatus::Active,
        series_locked: true,
    })
}

/// `start.spawn_assignments[]` 的只读副本，供测试与界面快速核对（不参与序列化）。
pub fn spawn_summary(start: &StartMessage) -> Vec<SpawnAssignment> {
    start.spawn_assignments.clone()
}

/// 默认棋盘尺寸（32×24；`Board` 的默认值，供调用方构造 `WelcomeContext` 时使用）。
pub fn default_board() -> Board {
    Board::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lobby::AiDifficulty;

    fn base_lobby() -> Lobby {
        let mut l = Lobby::new(
            RoomConfig::default(),
            "ROOM01",
            "房主",
            Some("dev-h".into()),
        )
        .unwrap();
        l.join_human("玩家二", Some("dev-p2".into()), 100).unwrap();
        l
    }

    use crate::lobby::RoomConfig;

    fn ctx_with(
        series: SeriesSnapshot,
        seed: Option<u64>,
        match_id: Option<&str>,
    ) -> WelcomeContext {
        WelcomeContext {
            tick_ms: 100,
            match_id: match_id.map(str::to_owned),
            seed,
            board: Board::default(),
            cipher: crate::CipherSuite::ChaCha20Poly1305,
            config_digest: "00".into(),
            series,
        }
    }

    fn active_series(mode: SeriesMode) -> SeriesSnapshot {
        SeriesSnapshot {
            series_id: Some("s-1".into()),
            series_mode: mode,
            series_target_n: Some(3),
            series_rounds: Some(3),
            series_round_no: 1,
            series_locked: true,
            series_score: vec![1, 0],
            series_status: SeriesStatus::Active,
        }
    }

    fn started(lobby: &mut Lobby) {
        let pids: Vec<u8> = lobby
            .players
            .iter()
            .filter(|p| !p.is_host && p.kind == crate::lobby::PlayerKind::Human)
            .map(|p| p.pid)
            .collect();
        for pid in pids {
            lobby.set_ready(pid, true, 150).unwrap();
        }
        lobby.start_manual(1, 200).unwrap();
    }

    #[test]
    fn start_carries_series_fields_and_deterministic_spawns() {
        let mut l = base_lobby();
        started(&mut l);
        let ctx = ctx_with(active_series(SeriesMode::FirstToN), Some(42), Some("m-2"));
        let start = build_start(&l, &ctx).unwrap();
        assert_eq!(start.match_id, "m-2");
        assert_eq!(start.round_no, l.round_no);
        assert_eq!(start.round_no, 1);
        assert_eq!(start.frame, 0);
        assert_eq!(start.frame_seed, 42);
        assert_eq!(start.series_id.as_deref(), Some("s-1"));
        assert_eq!(start.series_mode, SeriesMode::FirstToN);
        assert_eq!(start.series_round_no, 2);
        assert_eq!(start.series_score, vec![1, 0]);
        assert!(start.series_locked);
        assert_eq!(start.room_kind, RoomKind::Multiplayer);
        assert_eq!(start.spawn_assignments.len(), 2);
        let mut pids: Vec<u8> = start.spawn_assignments.iter().map(|s| s.pid).collect();
        pids.sort_unstable();
        assert_eq!(pids, vec![1, 2]);
        let mut slots: Vec<u8> = start.spawn_assignments.iter().map(|s| s.slot).collect();
        slots.sort_unstable();
        assert_eq!(slots, vec![0, 1]);
        // 与 snake_core::assign_spawns 同输入完全一致（可复算）。
        let g = GameConfig {
            width: 32,
            height: 24,
            tick_ms: 100,
            frame_seed: 42,
            match_id: "m-2".into(),
            round_no: 1,
            ..GameConfig::default()
        };
        let players: Vec<PlayerConfig> = l
            .players
            .iter()
            .map(|p| PlayerConfig {
                pid: p.pid,
                name: p.name.clone(),
                join_seq: u64::from(p.join_seq),
                kind: match p.kind {
                    crate::lobby::PlayerKind::Human => CorePlayerKind::Human,
                    crate::lobby::PlayerKind::Ai => CorePlayerKind::Ai,
                },
                ai_difficulty: None,
            })
            .collect();
        assert_eq!(start.spawn_assignments, assign_spawns(&g, &players));
        assert_eq!(spawn_summary(&start).len(), 2);
        assert_eq!(default_board(), Board::default());
    }

    #[test]
    fn start_casual_and_closed_series_and_human_vs_ai() {
        // 房主 + AI：human_vs_ai；休闲连打带 series_mode=casual 但不锁席位。
        let mut l = Lobby::new(RoomConfig::default(), "ROOM01", "房主", None).unwrap();
        l.add_ai(1, AiDifficulty::Hard, 50).unwrap();
        started(&mut l);
        let casual = SeriesSnapshot {
            series_mode: SeriesMode::Casual,
            ..SeriesSnapshot::default()
        };
        let ctx = ctx_with(casual.clone(), Some(7), Some("m-3"));
        let start = build_start(&l, &ctx).unwrap();
        assert_eq!(start.room_kind, RoomKind::HumanVsAi);
        assert_eq!(start.series_id, None);
        assert_eq!(start.series_mode, SeriesMode::Casual);
        assert_eq!(start.series_round_no, 0);
        assert!(start.series_score.is_empty());
        assert!(!start.series_locked);
        assert_eq!(start.spawn_assignments.len(), 2);

        // 系列赛已完成/中止后的“开始下一局”降级为 standalone。
        for status in [SeriesStatus::Completed, SeriesStatus::Aborted] {
            let mut l = base_lobby();
            started(&mut l);
            let mut s = active_series(SeriesMode::FixedRounds);
            s.series_status = status;
            let ctx = ctx_with(s, Some(9), Some("m-4"));
            let start = build_start(&l, &ctx).unwrap();
            assert_eq!(start.series_id, None);
            assert_eq!(start.series_mode, SeriesMode::Standalone);
            assert_eq!(start.series_round_no, 0);
            assert!(start.series_score.is_empty());
            assert!(!start.series_locked);
        }
    }

    #[test]
    fn start_rejects_wrong_phase_and_missing_context() {
        let l = base_lobby();
        let ctx = ctx_with(SeriesSnapshot::default(), Some(1), Some("m-1"));
        assert_eq!(build_start(&l, &ctx), Err(RoundFlowError::NotInMatch));
        assert_eq!(RoundFlowError::NotInMatch.code(), "not_in_match");

        let mut l = base_lobby();
        started(&mut l);
        let no_seed = ctx_with(SeriesSnapshot::default(), None, Some("m-1"));
        assert_eq!(
            build_start(&l, &no_seed),
            Err(RoundFlowError::MissingMatchContext)
        );
        let no_match = ctx_with(SeriesSnapshot::default(), Some(1), None);
        assert_eq!(
            build_start(&l, &no_match),
            Err(RoundFlowError::MissingMatchContext)
        );
        let empty_match = ctx_with(SeriesSnapshot::default(), Some(1), Some(""));
        assert_eq!(
            build_start(&l, &empty_match),
            Err(RoundFlowError::MissingMatchContext)
        );
        assert_eq!(
            RoundFlowError::MissingMatchContext.code(),
            "missing_match_context"
        );
        assert_eq!(
            <&'static str>::from(RoundFlowError::NotInLobby),
            "not_in_lobby"
        );
    }

    #[test]
    fn return_lobby_active_series_locks_seats_and_disables_switch() {
        let mut l = base_lobby();
        l.join_spectator("观众甲", Some("dev-s1".into()), 101)
            .unwrap();
        started(&mut l);
        // 未回大厅（仍 Playing）拒绝。
        assert_eq!(
            build_return_lobby(&l, "m-1", &active_series(SeriesMode::FixedRounds), None),
            Err(RoundFlowError::NotInLobby)
        );
        l.return_to_lobby();
        let mut s = active_series(SeriesMode::FixedRounds);
        s.series_round_no = 1;
        let ret = build_return_lobby(&l, "m-1", &s, None).unwrap();
        assert_eq!(ret.after_match_id, "m-1");
        assert_eq!(ret.room_phase, RoomPhase::Lobby);
        assert_eq!(ret.players.len(), 2);
        assert_eq!(ret.spectators.len(), 1);
        assert_eq!(ret.series_id.as_deref(), Some("s-1"));
        assert_eq!(ret.series_mode, SeriesMode::FixedRounds);
        assert_eq!(ret.series_round_no, 1);
        assert_eq!(ret.series_score, vec![1, 0]);
        assert!(!ret.series_complete);
        assert_eq!(ret.series_status, SeriesStatus::Active);
        assert!(ret.series_locked);
        assert_eq!(ret.series_winner, None);
        assert!(ret.withdrawn.is_empty());
        // 锁定期间观众不能转玩家，也不能开新系列赛；仍可开独立对局。
        assert!(!ret.allow_spectator_to_player);
        assert!(!ret.can_start_new_series);
        assert!(ret.can_start_standalone);
        // 回大厅后非房主玩家 ready 已重置。
        assert!(!ret.players.iter().find(|p| p.pid == 2).unwrap().ready);
    }

    #[test]
    fn return_lobby_after_series_end_allows_switch_and_new_series() {
        let mut l = base_lobby();
        l.join_spectator("观众甲", Some("dev-s1".into()), 101)
            .unwrap();
        started(&mut l);
        l.return_to_lobby();
        // 手动标一名玩家 withdrawn（保留席位、已退出）。
        for p in &mut l.players {
            if p.pid == 2 {
                p.seat = SeatStatus::Withdrawn;
            }
        }
        let mut s = active_series(SeriesMode::FirstToN);
        s.series_status = SeriesStatus::Completed;
        let ret = build_return_lobby(&l, "m-9", &s, Some(1)).unwrap();
        assert!(!ret.series_locked);
        assert!(ret.series_complete);
        assert_eq!(ret.series_status, SeriesStatus::Completed);
        assert_eq!(ret.series_winner, Some(1));
        assert_eq!(ret.withdrawn, vec![2]);
        // 房主占 1 席、max_players=4 → 有空位，解锁后允许观众转玩家。
        assert!(ret.allow_spectator_to_player);
        assert!(ret.can_start_new_series);
        assert!(ret.can_start_standalone);

        // 座位已满（4 人）→ allow_spectator_to_player=false。
        let mut l = Lobby::new(RoomConfig::default(), "ROOM01", "房主", None).unwrap();
        for i in 0..3 {
            let name = format!("玩家{}", i + 2);
            l.join_human(&name, Some(format!("dev-{}", i)), 100)
                .unwrap();
        }
        started(&mut l);
        l.return_to_lobby();
        let ret = build_return_lobby(&l, "m-10", &SeriesSnapshot::default(), None).unwrap();
        assert!(!ret.series_locked);
        assert!(!ret.allow_spectator_to_player);
        assert!(ret.can_start_new_series);
        // 非系列赛回大厅：系列赛字段为空。
        assert_eq!(ret.series_id, None);
        assert!(ret.series_score.is_empty());
        assert_eq!(ret.series_round_no, 0);
        assert!(ret.withdrawn.is_empty());
    }

    #[test]
    fn new_series_validates_mode_and_ranges_and_lobby_phase() {
        let mut l = base_lobby();
        started(&mut l);
        assert_eq!(
            build_new_series(&l, "s-2", SeriesMode::FixedRounds, None, Some(3)),
            Err(RoundFlowError::NotInLobby)
        );
        l.return_to_lobby();
        let ns = build_new_series(&l, "s-2", SeriesMode::FixedRounds, None, Some(3)).unwrap();
        assert_eq!(ns.series_id, "s-2");
        assert_eq!(ns.series_mode, SeriesMode::FixedRounds);
        assert_eq!(ns.series_target_n, None);
        assert_eq!(ns.series_rounds, Some(3));
        assert_eq!(ns.series_round_no, 0);
        assert!(ns.series_score.is_empty());
        assert_eq!(ns.series_status, SeriesStatus::Active);
        assert!(ns.series_locked);

        let ns = build_new_series(&l, "s-3", SeriesMode::FirstToN, Some(5), None).unwrap();
        assert_eq!(ns.series_target_n, Some(5));
        assert_eq!(ns.series_rounds, None);
        let ns = build_new_series(&l, "s-4", SeriesMode::FirstToN, None, None).unwrap();
        assert_eq!(ns.series_target_n, Some(crate::series::DEFAULT_FIRST_TO_N));

        assert_eq!(
            build_new_series(&l, "s-5", SeriesMode::Casual, None, None),
            Err(RoundFlowError::InvalidSeriesConfig)
        );
        assert_eq!(
            build_new_series(&l, "s-5", SeriesMode::Standalone, None, None),
            Err(RoundFlowError::InvalidSeriesConfig)
        );
        assert_eq!(
            build_new_series(&l, "s-5", SeriesMode::FirstToN, Some(8), None),
            Err(RoundFlowError::InvalidSeriesConfig)
        );
        assert_eq!(
            build_new_series(&l, "s-5", SeriesMode::FixedRounds, None, Some(1)),
            Err(RoundFlowError::InvalidSeriesConfig)
        );
        // 模式与不相关参数冲突。
        assert_eq!(
            build_new_series(&l, "s-5", SeriesMode::FirstToN, Some(3), Some(3)),
            Err(RoundFlowError::InvalidSeriesConfig)
        );
        assert_eq!(
            build_new_series(&l, "s-5", SeriesMode::FixedRounds, Some(3), Some(3)),
            Err(RoundFlowError::InvalidSeriesConfig)
        );
        assert_eq!(
            RoundFlowError::InvalidSeriesConfig.code(),
            "invalid_series_config"
        );
    }

    #[test]
    fn locked_helper_covers_status_and_mode() {
        let mut s = SeriesSnapshot {
            series_id: Some("s".into()),
            series_mode: SeriesMode::FirstToN,
            ..SeriesSnapshot::default()
        };
        assert!(is_series_locked(&s));
        s.series_status = SeriesStatus::Aborted;
        assert!(!is_series_locked(&s));
        s.series_status = SeriesStatus::Completed;
        assert!(!is_series_locked(&s));
        s.series_mode = SeriesMode::Casual;
        s.series_status = SeriesStatus::Active;
        assert!(!is_series_locked(&s));
        let mut no_id = SeriesSnapshot {
            series_mode: SeriesMode::FixedRounds,
            ..SeriesSnapshot::default()
        };
        assert!(!is_series_locked(&no_id));
        no_id.series_id = Some("s-9".into());
        assert!(is_series_locked(&no_id));
    }
}
