//! 连续多局与系列赛计分/结算（纯离线账本，时间与房间 IO 由调用方处理）。
//!
//! 对应方案 R32 / R38 / R41 / R48 / R65 / R78 / R86 / R118 / R122 / R131–R133 / R145 / R146、
//! §6.1、§8.3、§12.2：
//! - `casual` 休闲连打与 `standalone` 独立对局不累计系列赛积分/胜场，不产生 `series_summary`；
//! - `first_to_n`（N=1~7，默认 3）：每局胜者胜场 +1，平局不加胜场；有冠军资格（未退出）者先到 N 胜
//!   即冠军；提前正常终止时按当前胜场最高且有资格者结算（同分无冠军）；
//! - `fixed_rounds`（M=2~9，默认 3）：胜者 +3 分；平局时仅当时存活玩家各 +1，若全场无存活玩家则
//!   所有在房且未判负玩家（含已死亡真人与 AI，不含 `withdrawn`/已移除）各 +1；负/判负 0 分；
//!   打满 M 局或提前正常终止时按总分最高且有资格者结算，同分无冠军；
//! - 系列赛结束仍未回归的主动退出者保留积分但标 `withdrawn`，不具冠军资格；结束前回归恢复资格；
//! - 仅剩 1 名有冠军资格玩家：真人在线由调用方弹 30 秒选择（`last_choice_prompt` +
//!   `apply_last_choice`：`finish_now` / `continue`），选继续后仍保持 active、下次可再次询问；
//!   唯一有资格者为 AI 时无需弹窗直接成为冠军；
//! - 正常终止（达标/打满/唯一有资格者立即结束/房主掉线）与主动中止（房主结束/解散）区分
//!   `series_status=normal|aborted`，`series_status=aborted` 无冠军且不计冠军资格；
//!   房主掉线且 0 局按 0 局正常结束（全部并列无冠军，`zero_rounds_all_tied`）。
//!
//! 边界：只维护账本与可序列化摘要，不处理房间席位锁定、开局门禁、录像库落盘/清理配额、
//! 保存端字段（`host_local`/`online_peer`/`host_backfill`）与网络发送，均由调用方按本账本结果处理。

use crate::messages::{SeriesMode, SeriesStatus};
use serde::{Deserialize, Serialize};

pub const DEFAULT_FIRST_TO_N: u8 = 3;
pub const FIRST_TO_N_MIN: u8 = 1;
pub const FIRST_TO_N_MAX: u8 = 7;
pub const DEFAULT_FIXED_ROUNDS: u8 = 3;
pub const FIXED_ROUNDS_MIN: u8 = 2;
pub const FIXED_ROUNDS_MAX: u8 = 9;

const WIN_POINTS: u32 = 3;
const DRAW_POINTS: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesConfig {
    pub mode: SeriesMode,
    pub target_n: u8,
    pub rounds: u8,
}

impl SeriesConfig {
    /// 按模式生成默认配置（`first_to_n` N=3、`fixed_rounds` M=3，`casual`/`standalone` 忽略目标）。
    pub fn for_mode(mode: SeriesMode) -> Self {
        Self {
            mode,
            target_n: DEFAULT_FIRST_TO_N,
            rounds: DEFAULT_FIXED_ROUNDS,
        }
    }

    pub fn validate(&self) -> Result<(), SeriesError> {
        match self.mode {
            SeriesMode::FirstToN => {
                if !(FIRST_TO_N_MIN..=FIRST_TO_N_MAX).contains(&self.target_n) {
                    return Err(SeriesError::InvalidTargetN(self.target_n));
                }
            }
            SeriesMode::FixedRounds => {
                if !(FIXED_ROUNDS_MIN..=FIXED_ROUNDS_MAX).contains(&self.rounds) {
                    return Err(SeriesError::InvalidRounds(self.rounds));
                }
            }
            SeriesMode::Casual | SeriesMode::Standalone => {}
        }
        Ok(())
    }

    pub fn is_competitive(&self) -> bool {
        matches!(self.mode, SeriesMode::FirstToN | SeriesMode::FixedRounds)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeriesTerminationReason {
    SeriesCompleted,
    FinishNow,
    HostDisconnectForfeit,
    HostLobbyTimeout,
    HostDisbanded,
    HostEnded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeriesNoChampionReason {
    SeriesAborted,
    ZeroRoundsAllTied,
    NoQualifiedPlayers,
    Tied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LastChoice {
    FinishNow,
    Continue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeriesError {
    InvalidTargetN(u8),
    InvalidRounds(u8),
    UnknownPlayer(u8),
    AlreadyFinished,
    NoLastChoicePrompt(u8),
}

/// 一局输入：`winner=None` 为平局；平局时若 `alive` 非空只给存活者 +1，否则给 `active` 各 +1。
/// `active` 应为“在房且未判负”的玩家（含已死亡真人与 AI；已退出/移除者不应传入）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundInput {
    pub match_id: String,
    pub winner: Option<u8>,
    pub alive: Vec<u8>,
    pub active: Vec<u8>,
    pub forfeited_by: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundAward {
    pub pid: u8,
    /// 本局获得的系列赛分增量（胜者 +3、固定 M 局平局 +1；`first_to_n` 即胜场 +1 时也为 1）。
    pub points: u32,
    /// 本局获得的胜场增量（仅 `first_to_n` 胜者为 1；其他情况 0）。
    pub win: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesRoundRecord {
    pub round_no: u32,
    pub match_id: String,
    /// `"winner"` 或 `"draw"`。
    pub outcome: String,
    pub winner: Option<u8>,
    pub awards: Vec<RoundAward>,
    pub forfeited_by: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesPlayer {
    pub pid: u8,
    pub is_ai: bool,
    /// 主动退出/被移除且截至当前未回归；保留积分但无冠军资格。
    pub withdrawn: bool,
    pub wins: u32,
    pub points: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesStanding {
    pub pid: u8,
    pub is_ai: bool,
    pub withdrawn: bool,
    pub qualified: bool,
    pub wins: u32,
    pub points: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesSummary {
    pub series_id: String,
    pub series_mode: SeriesMode,
    pub rounds_played: u32,
    pub rounds: Vec<SeriesRoundRecord>,
    pub standings: Vec<SeriesStanding>,
    pub series_status: SeriesStatus,
    pub series_complete: bool,
    pub series_winner: Option<u8>,
    pub termination_reason: Option<SeriesTerminationReason>,
    pub no_champion_reason: Option<SeriesNoChampionReason>,
}

#[derive(Debug, Clone)]
pub struct SeriesLedger {
    series_id: String,
    config: SeriesConfig,
    players: Vec<SeriesPlayer>,
    rounds: Vec<SeriesRoundRecord>,
    status: SeriesStatus,
    series_complete: bool,
    series_winner: Option<u8>,
    termination_reason: Option<SeriesTerminationReason>,
    no_champion_reason: Option<SeriesNoChampionReason>,
}

impl SeriesLedger {
    pub fn new(series_id: impl Into<String>, config: SeriesConfig) -> Result<Self, SeriesError> {
        config.validate()?;
        Ok(Self {
            series_id: series_id.into(),
            config,
            players: Vec::new(),
            rounds: Vec::new(),
            status: SeriesStatus::Active,
            series_complete: false,
            series_winner: None,
            termination_reason: None,
            no_champion_reason: None,
        })
    }

    pub fn series_id(&self) -> &str {
        &self.series_id
    }

    pub fn config(&self) -> SeriesConfig {
        self.config
    }

    pub fn status(&self) -> SeriesStatus {
        self.status
    }

    pub fn is_complete(&self) -> bool {
        self.series_complete
    }

    pub fn series_winner(&self) -> Option<u8> {
        self.series_winner
    }

    pub fn termination_reason(&self) -> Option<SeriesTerminationReason> {
        self.termination_reason
    }

    pub fn no_champion_reason(&self) -> Option<SeriesNoChampionReason> {
        self.no_champion_reason
    }

    pub fn rounds_played(&self) -> u32 {
        self.rounds.len() as u32
    }

    pub fn players(&self) -> &[SeriesPlayer] {
        &self.players
    }

    pub fn rounds(&self) -> &[SeriesRoundRecord] {
        &self.rounds
    }

    /// 注册参赛玩家（真人与 AI 同权）。同一 pid 重复注册忽略并返回 `false`。
    pub fn add_player(&mut self, pid: u8, is_ai: bool) -> bool {
        if self.players.iter().any(|p| p.pid == pid) {
            return false;
        }
        self.players.push(SeriesPlayer {
            pid,
            is_ai,
            withdrawn: false,
            wins: 0,
            points: 0,
        });
        self.players.sort_by_key(|p| p.pid);
        true
    }

    /// 标记玩家“已退出/被移除”（`true`）或回归恢复资格（`false`）。
    /// 保留已有积分；仅剩 1 名有资格者为 AI 时按规则直接成为冠军。
    pub fn set_withdrawn(&mut self, pid: u8, withdrawn: bool) -> Result<(), SeriesError> {
        let player = self
            .players
            .iter_mut()
            .find(|p| p.pid == pid)
            .ok_or(SeriesError::UnknownPlayer(pid))?;
        player.withdrawn = withdrawn;
        self.settle_solo_ai();
        Ok(())
    }

    /// 当前具冠军资格的玩家 pid（未 `withdrawn`），按 pid 升序。
    pub fn qualified_pids(&self) -> Vec<u8> {
        let mut pids: Vec<u8> = self
            .players
            .iter()
            .filter(|p| !p.withdrawn)
            .map(|p| p.pid)
            .collect();
        pids.sort_unstable();
        pids
    }

    /// 是否应向唯一有资格真人弹出 `series_last_choice`（active 且有≥1 局，唯一有资格者非 AI）。
    /// 唯一有资格者为 AI 时账本已自动结束，不会返回 `Some`。
    pub fn last_choice_prompt(&self) -> Option<u8> {
        if self.status != SeriesStatus::Active || !self.config.is_competitive() {
            return None;
        }
        if self.rounds.is_empty() {
            return None;
        }
        let qualified: Vec<&SeriesPlayer> = self.players.iter().filter(|p| !p.withdrawn).collect();
        if qualified.len() != 1 || qualified[0].is_ai {
            return None;
        }
        Some(qualified[0].pid)
    }

    /// 处理唯一有资格真人的 `series_last_choice`：立即结束夺冠或继续按原条件进行。
    pub fn apply_last_choice(&mut self, pid: u8, choice: LastChoice) -> Result<(), SeriesError> {
        if self.last_choice_prompt() != Some(pid) {
            return Err(SeriesError::NoLastChoicePrompt(pid));
        }
        match choice {
            LastChoice::FinishNow => {
                self.status = SeriesStatus::Completed;
                self.series_complete = true;
                self.series_winner = Some(pid);
                self.termination_reason = Some(SeriesTerminationReason::FinishNow);
                self.no_champion_reason = None;
                Ok(())
            }
            LastChoice::Continue => Ok(()),
        }
    }

    /// 记录一局结算。`first_to_n` 达 N 胜或 `fixed_rounds` 打满 M 局时自动完成系列赛。
    pub fn record_round(&mut self, input: RoundInput) -> Result<SeriesRoundRecord, SeriesError> {
        if self.status != SeriesStatus::Active || self.series_complete {
            return Err(SeriesError::AlreadyFinished);
        }
        if let Some(pid) = input.winner
            && !self.players.iter().any(|p| p.pid == pid)
        {
            return Err(SeriesError::UnknownPlayer(pid));
        }
        for pid in input
            .alive
            .iter()
            .chain(input.active.iter())
            .chain(input.forfeited_by.iter())
        {
            if !self.players.iter().any(|p| p.pid == *pid) {
                return Err(SeriesError::UnknownPlayer(*pid));
            }
        }

        let round_no = self.rounds.len() as u32 + 1;
        let mut awards: Vec<RoundAward> = Vec::new();
        let add_award = |pid: u8, points: u32, win: u32, awards: &mut Vec<RoundAward>| {
            if let Some(existing) = awards.iter_mut().find(|a| a.pid == pid) {
                existing.points += points;
                existing.win += win;
            } else {
                awards.push(RoundAward { pid, points, win });
            }
        };

        if self.config.is_competitive() {
            match &self.config.mode {
                SeriesMode::FirstToN => {
                    if let Some(pid) = input.winner {
                        add_award(pid, 1, 1, &mut awards);
                    }
                }
                SeriesMode::FixedRounds => {
                    if let Some(pid) = input.winner {
                        add_award(pid, WIN_POINTS, 0, &mut awards);
                    } else {
                        let alive: Vec<u8> = self.eligible_subset(&input.alive);
                        if !alive.is_empty() {
                            for pid in alive {
                                add_award(pid, DRAW_POINTS, 0, &mut awards);
                            }
                        } else {
                            for pid in self.eligible_subset(&input.active) {
                                add_award(pid, DRAW_POINTS, 0, &mut awards);
                            }
                        }
                    }
                }
                SeriesMode::Casual | SeriesMode::Standalone => unreachable!(),
            }
        }
        awards.sort_by_key(|a| a.pid);

        for award in &awards {
            if let Some(player) = self.players.iter_mut().find(|p| p.pid == award.pid) {
                player.points += award.points;
                player.wins += award.win;
            }
        }

        let record = SeriesRoundRecord {
            round_no,
            match_id: input.match_id,
            outcome: if input.winner.is_some() {
                "winner".into()
            } else {
                "draw".into()
            },
            winner: input.winner,
            awards,
            forfeited_by: input.forfeited_by,
        };
        self.rounds.push(record.clone());

        // 达标判定：仅具备冠军资格的玩家达到 N 胜才立即结束。
        if self.config.mode == SeriesMode::FirstToN
            && let Some(pid) = input.winner
            && let Some(w) = self.players.iter().find(|p| p.pid == pid)
            && !w.withdrawn
            && w.wins >= u32::from(self.config.target_n)
        {
            self.status = SeriesStatus::Completed;
            self.series_complete = true;
            self.series_winner = Some(pid);
            self.termination_reason = Some(SeriesTerminationReason::SeriesCompleted);
            self.no_champion_reason = None;
        } else if self.config.mode == SeriesMode::FixedRounds
            && self.rounds.len() >= usize::from(self.config.rounds)
        {
            self.resolve_normal(SeriesTerminationReason::SeriesCompleted);
        } else {
            self.settle_solo_ai();
        }
        Ok(record)
    }

    /// 房主掉线超时导致的正常终止：按已打局数正常结算并评冠军；0 局则全部并列无冠军。
    /// 也可用于其他正常终止（如 `HostDisconnectForfeit` / `HostLobbyTimeout`）。
    pub fn finish_normal(&mut self, reason: SeriesTerminationReason) -> SeriesSummary {
        if self.status != SeriesStatus::Active {
            return self.summary();
        }
        if self.rounds.is_empty() {
            self.status = SeriesStatus::Completed;
            self.series_complete = true;
            self.series_winner = None;
            self.termination_reason = Some(reason);
            self.no_champion_reason = Some(SeriesNoChampionReason::ZeroRoundsAllTied);
        } else {
            self.resolve_normal(reason);
        }
        self.summary()
    }

    /// 房主主动“结束房间”/“退出并解散房间”导致的中止：无冠军、不具冠军资格；已完成各局保留。
    pub fn abort(&mut self, reason: SeriesTerminationReason) -> SeriesSummary {
        if self.status == SeriesStatus::Active {
            self.status = SeriesStatus::Aborted;
            self.series_complete = false;
            self.series_winner = None;
            self.termination_reason = Some(reason);
            self.no_champion_reason = Some(SeriesNoChampionReason::SeriesAborted);
        }
        self.summary()
    }

    /// 是否应生成 `series_summary`：仅 `first_to_n` / `fixed_rounds` 且已结束（normal 或 aborted）。
    pub fn should_write_summary(&self) -> bool {
        self.config.is_competitive() && self.status != SeriesStatus::Active
    }

    pub fn summary(&self) -> SeriesSummary {
        SeriesSummary {
            series_id: self.series_id.clone(),
            series_mode: self.config.mode,
            rounds_played: self.rounds.len() as u32,
            rounds: self.rounds.clone(),
            standings: self
                .players
                .iter()
                .map(|p| SeriesStanding {
                    pid: p.pid,
                    is_ai: p.is_ai,
                    withdrawn: p.withdrawn,
                    qualified: !p.withdrawn,
                    wins: p.wins,
                    points: p.points,
                })
                .collect(),
            series_status: self.status,
            series_complete: self.series_complete,
            series_winner: self.series_winner,
            termination_reason: self.termination_reason,
            no_champion_reason: self.no_champion_reason,
        }
    }

    fn eligible_subset(&self, pids: &[u8]) -> Vec<u8> {
        let mut out: Vec<u8> = pids
            .iter()
            .copied()
            .filter(|pid| self.players.iter().any(|p| p.pid == *pid && !p.withdrawn))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// 仅剩 1 名有冠军资格的 AI 时直接成为冠军（无需 30 秒选择弹窗）。
    fn settle_solo_ai(&mut self) {
        if self.status != SeriesStatus::Active
            || !self.config.is_competitive()
            || self.rounds.is_empty()
        {
            return;
        }
        let qualified: Vec<&SeriesPlayer> = self.players.iter().filter(|p| !p.withdrawn).collect();
        if qualified.len() == 1 && qualified[0].is_ai {
            let pid = qualified[0].pid;
            self.status = SeriesStatus::Completed;
            self.series_complete = true;
            self.series_winner = Some(pid);
            self.termination_reason = Some(SeriesTerminationReason::FinishNow);
            self.no_champion_reason = None;
        }
    }

    fn resolve_normal(&mut self, reason: SeriesTerminationReason) {
        let qualified: Vec<&SeriesPlayer> = self.players.iter().filter(|p| !p.withdrawn).collect();
        self.status = SeriesStatus::Completed;
        self.series_complete = true;
        self.termination_reason = Some(reason);
        self.no_champion_reason = None;
        self.series_winner = None;

        if qualified.is_empty() {
            self.no_champion_reason = Some(SeriesNoChampionReason::NoQualifiedPlayers);
            return;
        }
        if qualified.len() == 1 {
            self.series_winner = Some(qualified[0].pid);
            return;
        }
        let best = if self.config.mode == SeriesMode::FirstToN {
            qualified.iter().map(|p| p.wins).max().unwrap_or(0)
        } else {
            qualified.iter().map(|p| p.points).max().unwrap_or(0)
        };
        let leaders: Vec<u8> = qualified
            .iter()
            .filter(|p| {
                if self.config.mode == SeriesMode::FirstToN {
                    p.wins == best
                } else {
                    p.points == best
                }
            })
            .map(|p| p.pid)
            .collect();
        if leaders.len() == 1 {
            self.series_winner = Some(leaders[0]);
        } else {
            self.no_champion_reason = Some(SeriesNoChampionReason::Tied);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(mode: SeriesMode, target_n: u8, rounds: u8) -> SeriesLedger {
        let mut cfg = SeriesConfig::for_mode(mode);
        cfg.target_n = target_n;
        cfg.rounds = rounds;
        SeriesLedger::new("series-1", cfg).unwrap()
    }

    fn round(match_id: &str, winner: Option<u8>, alive: &[u8], active: &[u8]) -> RoundInput {
        RoundInput {
            match_id: match_id.into(),
            winner,
            alive: alive.to_vec(),
            active: active.to_vec(),
            forfeited_by: Vec::new(),
        }
    }

    fn ledger_3(mode: SeriesMode) -> SeriesLedger {
        let mut l = ledger(mode, 3, 3);
        l.add_player(1, false);
        l.add_player(2, false);
        l.add_player(3, true);
        l
    }

    #[test]
    fn config_ranges_and_casual_standalone_have_no_accumulation_or_summary() {
        assert_eq!(SeriesConfig::for_mode(SeriesMode::FirstToN).target_n, 3);
        assert_eq!(SeriesConfig::for_mode(SeriesMode::FixedRounds).rounds, 3);
        assert_eq!(
            SeriesLedger::new(
                "s1",
                SeriesConfig {
                    mode: SeriesMode::FirstToN,
                    target_n: 0,
                    rounds: 3
                }
            )
            .unwrap_err(),
            SeriesError::InvalidTargetN(0)
        );
        assert_eq!(
            SeriesLedger::new(
                "s1",
                SeriesConfig {
                    mode: SeriesMode::FirstToN,
                    target_n: 8,
                    rounds: 3
                }
            )
            .unwrap_err(),
            SeriesError::InvalidTargetN(8)
        );
        assert_eq!(
            SeriesLedger::new(
                "s1",
                SeriesConfig {
                    mode: SeriesMode::FixedRounds,
                    target_n: 3,
                    rounds: 1
                }
            )
            .unwrap_err(),
            SeriesError::InvalidRounds(1)
        );
        assert_eq!(
            SeriesLedger::new(
                "s1",
                SeriesConfig {
                    mode: SeriesMode::FixedRounds,
                    target_n: 3,
                    rounds: 10
                }
            )
            .unwrap_err(),
            SeriesError::InvalidRounds(10)
        );

        for mode in [SeriesMode::Casual, SeriesMode::Standalone] {
            let mut l = ledger_3(mode);
            for i in 0..4 {
                let r = l
                    .record_round(round(&format!("m{i}"), Some(1), &[1], &[1, 2, 3]))
                    .unwrap();
                assert_eq!(r.awards.len(), 0);
            }
            assert_eq!(l.status(), SeriesStatus::Active);
            assert!(!l.should_write_summary());
            let s = l.abort(SeriesTerminationReason::HostEnded);
            assert_eq!(s.rounds_played, 4);
            assert!(s.standings.iter().all(|p| p.wins == 0 && p.points == 0));
            assert!(!l.should_write_summary());
        }
    }

    #[test]
    fn first_to_n_wins_draw_no_win_and_eligible_reaches_target() {
        let mut l = ledger_3(SeriesMode::FirstToN);
        l.record_round(round("m1", Some(1), &[1], &[1, 2, 3]))
            .unwrap();
        // 平局不计胜场。
        l.record_round(round("m2", None, &[1, 2], &[1, 2, 3]))
            .unwrap();
        assert_eq!(l.status(), SeriesStatus::Active);
        let p1 = l.players().iter().find(|p| p.pid == 1).unwrap();
        assert_eq!((p1.wins, p1.points), (1, 1));

        l.record_round(round("m3", Some(1), &[1], &[1, 2, 3]))
            .unwrap();
        assert_eq!(l.status(), SeriesStatus::Active);
        l.record_round(round("m4", Some(1), &[1], &[1, 2, 3]))
            .unwrap();
        assert_eq!(l.status(), SeriesStatus::Completed);
        assert!(l.is_complete());
        assert_eq!(l.series_winner(), Some(1));
        assert_eq!(
            l.termination_reason(),
            Some(SeriesTerminationReason::SeriesCompleted)
        );
        assert!(l.should_write_summary());
        let s = l.summary();
        assert_eq!(s.series_mode, SeriesMode::FirstToN);
        assert_eq!(s.rounds_played, 4);
        assert_eq!(s.rounds[1].outcome, "draw");
        assert_eq!(s.series_status, SeriesStatus::Completed);
        assert_eq!(s.series_winner, Some(1));
        // 已结束后不再接受新局。
        assert_eq!(
            l.record_round(round("m5", Some(1), &[1], &[1, 2]))
                .unwrap_err(),
            SeriesError::AlreadyFinished
        );
    }

    #[test]
    fn first_to_n_early_normal_settlement_tie_and_withdrawn_excluded() {
        let mut l = ledger_3(SeriesMode::FirstToN);
        l.record_round(round("m1", Some(1), &[1], &[1, 2, 3]))
            .unwrap(); // p1:1
        l.record_round(round("m2", Some(2), &[2], &[1, 2, 3]))
            .unwrap(); // p2:1
        l.record_round(round("m3", Some(3), &[3], &[1, 2, 3]))
            .unwrap(); // AI p3:1
        // 三人同胜场，房主掉线正常结算 → 平局无冠军。
        let s = l.finish_normal(SeriesTerminationReason::HostLobbyTimeout);
        assert!(s.series_complete);
        assert_eq!(s.series_status, SeriesStatus::Completed);
        assert_eq!(s.series_winner, None);
        assert_eq!(s.no_champion_reason, Some(SeriesNoChampionReason::Tied));
        assert_eq!(
            s.termination_reason,
            Some(SeriesTerminationReason::HostLobbyTimeout)
        );

        // p1/p2 已退出（积分保留但无资格）→ 仅剩 AI p3，正常结算由 AI 夺冠。
        // 新开一局验证：结算前退出也在夺冠时被排除。
        let mut l2 = ledger_3(SeriesMode::FirstToN);
        l2.record_round(round("m1", Some(1), &[1], &[1, 2, 3]))
            .unwrap();
        l2.record_round(round("m2", Some(1), &[1], &[1, 2, 3]))
            .unwrap();
        l2.set_withdrawn(1, true).unwrap();
        l2.set_withdrawn(2, true).unwrap();
        let s2 = l2.finish_normal(SeriesTerminationReason::HostDisconnectForfeit);
        assert_eq!(s2.series_winner, Some(3));
        let p1 = s2.standings.iter().find(|p| p.pid == 1).unwrap();
        assert_eq!(p1.wins, 2);
        assert!(p1.withdrawn && !p1.qualified);

        // 无任何有资格者 → no_qualified_players。
        let mut l3 = ledger_3(SeriesMode::FirstToN);
        l3.record_round(round("m1", Some(1), &[1], &[1, 2, 3]))
            .unwrap();
        // 先退出 AI，再让两名真人依次退出（最后一人仍是真人时不会自动结束）。
        l3.set_withdrawn(3, true).unwrap();
        l3.set_withdrawn(1, true).unwrap();
        assert_eq!(l3.status(), SeriesStatus::Active);
        l3.set_withdrawn(2, true).unwrap();
        let s3 = l3.finish_normal(SeriesTerminationReason::HostDisconnectForfeit);
        assert_eq!(s3.series_winner, None);
        assert_eq!(
            s3.no_champion_reason,
            Some(SeriesNoChampionReason::NoQualifiedPlayers)
        );
    }

    #[test]
    fn fixed_rounds_points_draw_alive_and_all_dead_active_rules() {
        let mut l = ledger_3(SeriesMode::FixedRounds);
        // 胜者 +3。
        l.record_round(round("m1", Some(1), &[1], &[1, 2, 3]))
            .unwrap();
        // 平局且有存活者：仅存活者 +1（pid=2 存活；pid=1 已死亡不加）。
        l.record_round(round("m2", None, &[2], &[1, 2, 3])).unwrap();
        // 平局且全场无存活：所有在房未判负玩家（含已死亡 p1、AI p3）各 +1。
        l.record_round(round("m3", None, &[], &[1, 2, 3])).unwrap();

        let p = |pid: u8| l.players().iter().find(|p| p.pid == pid).unwrap().points;
        assert_eq!(p(1), 3 + 1);
        assert_eq!(p(2), 1 + 1);
        assert_eq!(p(3), 1);
        // 打满 M=3 局 → 自动完成，p1 唯一最高。
        assert_eq!(l.status(), SeriesStatus::Completed);
        assert_eq!(l.series_winner(), Some(1));
        assert_eq!(
            l.termination_reason(),
            Some(SeriesTerminationReason::SeriesCompleted)
        );

        // 已退出/移除者（含 AI）即使被误传入 active 也不加分。
        let mut l2 = ledger_3(SeriesMode::FixedRounds);
        l2.set_withdrawn(3, true).unwrap();
        l2.record_round(RoundInput {
            match_id: "m1".into(),
            winner: None,
            alive: vec![],
            active: vec![1, 2, 3],
            forfeited_by: vec![],
        })
        .unwrap();
        let p3 = l2.players().iter().find(|p| p.pid == 3).unwrap();
        assert_eq!(p3.points, 0);
        let p1 = l2.players().iter().find(|p| p.pid == 1).unwrap();
        assert_eq!(p1.points, 1);
    }

    #[test]
    fn fixed_rounds_tie_no_champion_zero_rounds_and_abort() {
        // 打满后同分 → 无冠军（tied）。
        let mut l = ledger(SeriesMode::FixedRounds, 3, 2);
        l.add_player(1, false);
        l.add_player(2, true);
        l.record_round(round("m1", Some(1), &[1], &[1, 2])).unwrap();
        l.record_round(round("m2", Some(2), &[2], &[1, 2])).unwrap();
        assert_eq!(l.status(), SeriesStatus::Completed);
        assert_eq!(l.series_winner(), None);
        assert_eq!(l.no_champion_reason(), Some(SeriesNoChampionReason::Tied));

        // 0 局房主等待大厅超时正常终止 → 全部并列无冠军。
        let mut l0 = ledger_3(SeriesMode::FixedRounds);
        let s0 = l0.finish_normal(SeriesTerminationReason::HostLobbyTimeout);
        assert!(s0.series_complete);
        assert_eq!(s0.series_status, SeriesStatus::Completed);
        assert_eq!(s0.rounds_played, 0);
        assert_eq!(s0.series_winner, None);
        assert_eq!(
            s0.no_champion_reason,
            Some(SeriesNoChampionReason::ZeroRoundsAllTied)
        );
        assert_eq!(
            s0.termination_reason,
            Some(SeriesTerminationReason::HostLobbyTimeout)
        );
        assert!(l0.should_write_summary());

        // 主动结束/解散（0 局或已打≥1局）→ aborted、无冠军，仍应写摘要。
        let mut la = ledger_3(SeriesMode::FirstToN);
        let sa = la.abort(SeriesTerminationReason::HostEnded);
        assert_eq!(sa.series_status, SeriesStatus::Aborted);
        assert!(!sa.series_complete);
        assert_eq!(sa.series_winner, None);
        assert_eq!(
            sa.no_champion_reason,
            Some(SeriesNoChampionReason::SeriesAborted)
        );
        assert_eq!(
            sa.termination_reason,
            Some(SeriesTerminationReason::HostEnded)
        );
        assert!(la.should_write_summary());

        let mut lb = ledger_3(SeriesMode::FixedRounds);
        lb.record_round(round("m1", Some(1), &[1], &[1, 2, 3]))
            .unwrap();
        let sb = lb.abort(SeriesTerminationReason::HostDisbanded);
        assert_eq!(sb.rounds_played, 1);
        assert_eq!(sb.series_status, SeriesStatus::Aborted);
        assert_eq!(sb.standings.iter().find(|p| p.pid == 1).unwrap().points, 3);
    }

    #[test]
    fn last_choice_prompt_finish_now_continue_and_return_restores_qualification() {
        let mut l = ledger_3(SeriesMode::FirstToN);
        l.record_round(round("m1", Some(1), &[1], &[1, 2, 3]))
            .unwrap();
        assert_eq!(l.last_choice_prompt(), None); // 仍有 3 名有资格者

        l.set_withdrawn(2, true).unwrap();
        l.set_withdrawn(3, true).unwrap(); // AI 已移除/退出
        assert_eq!(l.last_choice_prompt(), Some(1));
        // 非唯一有资格者不能选择。
        assert_eq!(
            l.apply_last_choice(2, LastChoice::FinishNow).unwrap_err(),
            SeriesError::NoLastChoicePrompt(2)
        );
        // 选继续：保持 active、不锁定结束；再次调用仍会提示。
        l.apply_last_choice(1, LastChoice::Continue).unwrap();
        assert_eq!(l.status(), SeriesStatus::Active);
        assert_eq!(l.last_choice_prompt(), Some(1));

        // 退出者回归恢复资格 → 不再弹窗。
        l.set_withdrawn(2, false).unwrap();
        assert_eq!(l.last_choice_prompt(), None);
        l.set_withdrawn(2, true).unwrap();
        assert_eq!(l.last_choice_prompt(), Some(1));

        // 立即结束并成为冠军。
        l.apply_last_choice(1, LastChoice::FinishNow).unwrap();
        assert_eq!(l.status(), SeriesStatus::Completed);
        assert!(l.is_complete());
        assert_eq!(l.series_winner(), Some(1));
        assert_eq!(
            l.termination_reason(),
            Some(SeriesTerminationReason::FinishNow)
        );
        assert_eq!(l.last_choice_prompt(), None);
    }

    #[test]
    fn solo_ai_becomes_champion_without_prompt() {
        for mode in [SeriesMode::FirstToN, SeriesMode::FixedRounds] {
            let mut l = ledger_3(mode);
            l.record_round(round("m1", Some(1), &[1], &[1, 2, 3]))
                .unwrap();
            l.set_withdrawn(1, true).unwrap();
            l.set_withdrawn(2, true).unwrap();
            // 仅剩 AI p3：无需真人选择，直接冠军且不返回弹窗。
            assert_eq!(l.status(), SeriesStatus::Completed);
            assert_eq!(l.series_winner(), Some(3));
            assert_eq!(
                l.termination_reason(),
                Some(SeriesTerminationReason::FinishNow)
            );
            assert_eq!(l.last_choice_prompt(), None);
            assert!(l.should_write_summary());
        }
    }

    #[test]
    fn summary_is_serializable_and_unknown_players_are_rejected() {
        let mut l = ledger_3(SeriesMode::FixedRounds);
        l.record_round(round("m1", Some(2), &[2], &[1, 2, 3]))
            .unwrap();
        let s = l.finish_normal(SeriesTerminationReason::HostDisconnectForfeit);
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["series_mode"], "fixed_rounds");
        assert_eq!(v["series_status"], "completed");
        assert_eq!(v["series_winner"], 2);
        assert_eq!(v["termination_reason"], "host_disconnect_forfeit");
        assert_eq!(v["rounds"][0]["outcome"], "winner");
        assert_eq!(v["rounds"][0]["match_id"], "m1");
        assert_eq!(v["rounds"][0]["awards"][0]["pid"], 2);
        assert_eq!(v["rounds"][0]["awards"][0]["points"], 3);
        assert_eq!(v["rounds_played"], 1);
        assert!(v.get("no_champion_reason").is_none() || v["no_champion_reason"].is_null());
        let back: SeriesSummary = serde_json::from_value(v).unwrap();
        assert_eq!(back, s);

        let mut bad = ledger_3(SeriesMode::FirstToN);
        assert_eq!(
            bad.record_round(round("m1", Some(9), &[9], &[1]))
                .unwrap_err(),
            SeriesError::UnknownPlayer(9)
        );
        assert_eq!(
            bad.set_withdrawn(9, true).unwrap_err(),
            SeriesError::UnknownPlayer(9)
        );
    }
}
