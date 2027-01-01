//! 离线练习录像文件（轻量 P1 schema）与完整性重算校验。
//!
//! 录像完整保存：配置、玩家与逐 AI 难度、出生槽位分配、每帧实际生效输入、结果与
//! 逐帧快照链哈希 `frames_sha256`。回放/校验只需 `snake-core` 重算，无任何 IO。

use crate::game::Game;
use crate::{Dir, EndReason, GameConfig, Outcome, PlayerConfig, SpawnAssignment};
use serde::{Deserialize, Serialize};

pub const REPLAY_SCHEMA: &str = "snake-ss-p1/replay-1";
pub const REPLAY_MODE_OFFLINE: &str = "offline_practice";

/// 单局录像结果摘要。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayResult {
    pub outcome: Outcome,
    pub reason: EndReason,
    /// 按 pid 升序的 `(pid, score)`。
    pub scores: Vec<(u8, u32)>,
    /// 按 pid 升序的 `(pid, alive)`。
    pub alive: Vec<(u8, bool)>,
    pub total_frames: u64,
    pub elapsed_ms: u64,
    pub frames_sha256: String,
}

/// 离线练习录像文件。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReplayFile {
    pub schema: String,
    pub app_version: String,
    pub mode: String,
    pub created_at: String,
    pub config: GameConfig,
    pub players: Vec<PlayerConfig>,
    pub spawn_assignments: Vec<SpawnAssignment>,
    /// 每个结算 tick 一条（frame = 1..=total_frames），含未变向的空输入帧。
    pub inputs: Vec<crate::FrameInputs>,
    pub result: ReplayResult,
    pub ai_strategy_version: String,
}

impl Game {
    /// 将已正常结束的对局导出为录像文件（中止对局不导出）。
    pub fn to_replay(
        &self,
        created_at: impl Into<String>,
        app_version: impl Into<String>,
        ai_strategy_version: impl Into<String>,
    ) -> Result<ReplayFile, String> {
        if !self.ended {
            return Err("对局尚未结束，不能生成录像".to_owned());
        }
        if self.end_reason == Some(EndReason::Aborted) {
            return Err("中止对局不生成完整录像".to_owned());
        }
        let outcome = self.outcome.ok_or_else(|| "对局缺少结果".to_owned())?;
        let reason = self.end_reason.ok_or_else(|| "对局缺少结束原因".to_owned())?;
        if self.applied_inputs.len() as u64 != self.frame {
            return Err("输入帧记录数量与总帧数不一致".to_owned());
        }
        Ok(ReplayFile {
            schema: REPLAY_SCHEMA.to_owned(),
            app_version: app_version.into(),
            mode: REPLAY_MODE_OFFLINE.to_owned(),
            created_at: created_at.into(),
            config: self.config.clone(),
            players: self.players.clone(),
            spawn_assignments: self.spawn_assignments.clone(),
            inputs: self.applied_inputs.clone(),
            result: ReplayResult {
                outcome,
                reason,
                scores: self.snakes.iter().map(|s| (s.pid, s.score)).collect(),
                alive: self.snakes.iter().map(|s| (s.pid, s.alive)).collect(),
                total_frames: self.frame,
                elapsed_ms: self.elapsed_ms(),
                frames_sha256: self.frames_sha256(),
            },
            ai_strategy_version: ai_strategy_version.into(),
        })
    }
}

impl ReplayFile {
    /// 重建到指定帧（用于回放拖动进度条/回退）。
    /// `max_frame = None` 表示重放到录像记录的总帧数。
    pub fn rebuild_until(&self, max_frame: Option<u64>) -> Result<Game, String> {
        if self.schema != REPLAY_SCHEMA {
            return Err(format!("不支持的录像 schema：{}", self.schema));
        }
        if self.mode != REPLAY_MODE_OFFLINE {
            return Err(format!("P1 仅支持 offline_practice 回放，当前为 {}", self.mode));
        }
        let total = self.result.total_frames;
        if self.inputs.len() as u64 != total {
            return Err(format!(
                "输入帧数量 {} 与 total_frames {} 不一致",
                self.inputs.len(),
                total
            ));
        }
        let limit = max_frame.unwrap_or(total).min(total);
        let mut game = Game::new(self.config.clone(), self.players.clone())?;
        if game.spawn_assignments != self.spawn_assignments {
            return Err("录像 spawn_assignments 与按规则复算结果不一致".to_owned());
        }
        for f in 1..=limit {
            let fi = &self.inputs[(f - 1) as usize];
            if fi.frame != f {
                return Err(format!("输入帧号不连续：期望 {f}，实际 {}", fi.frame));
            }
            feed_recorded_inputs(&mut game, &fi.inputs);
            let report = game.step();
            if report.frame != f {
                return Err(format!("重算帧号异常：期望 {f}，实际 {}", report.frame));
            }
            if report.applied_inputs != fi.inputs {
                return Err(format!(
                    "第 {f} 帧输入与录像不一致：录像 {:?}，重算 {:?}",
                    fi.inputs, report.applied_inputs
                ));
            }
            if report.ended && f < limit {
                return Err(format!("对局在第 {f} 帧已结束，但录像仍有后续帧"));
            }
        }
        Ok(game)
    }

    /// 完整校验：重算全部帧并逐项比对结果、分数、存活状态与逐帧哈希。
    /// 成功时返回重算后的最终 `Game`（可直接读取快照）。
    pub fn verify(&self) -> Result<Game, String> {
        let game = self.rebuild_until(None)?;
        if !game.ended {
            return Err("重算结束但录像对局未结束".to_owned());
        }
        if game.frame != self.result.total_frames {
            return Err(format!(
                "总帧数不一致：录像 {}，重算 {}",
                self.result.total_frames, game.frame
            ));
        }
        if game.end_reason != Some(self.result.reason) {
            return Err(format!(
                "结束原因不一致：录像 {:?}，重算 {:?}",
                self.result.reason, game.end_reason
            ));
        }
        if game.outcome != Some(self.result.outcome) {
            return Err(format!(
                "胜负结果不一致：录像 {:?}，重算 {:?}",
                self.result.outcome, game.outcome
            ));
        }
        let scores: Vec<(u8, u32)> = game.snakes.iter().map(|s| (s.pid, s.score)).collect();
        if scores != self.result.scores {
            return Err(format!("分数不一致：录像 {:?}，重算 {:?}", self.result.scores, scores));
        }
        let alive: Vec<(u8, bool)> = game.snakes.iter().map(|s| (s.pid, s.alive)).collect();
        if alive != self.result.alive {
            return Err(format!("存活状态不一致：录像 {:?}，重算 {:?}", self.result.alive, alive));
        }
        let digest = game.frames_sha256();
        if digest != self.result.frames_sha256 {
            return Err(format!(
                "逐帧哈希不一致：录像 {}，重算 {}",
                self.result.frames_sha256, digest
            ));
        }
        Ok(game)
    }
}

/// 把录像中某帧实际生效的输入队列喂回 `Game`（重放/回退共用）。
pub fn feed_recorded_inputs(game: &mut Game, inputs: &[(u8, Dir)]) {
    for &(pid, dir) in inputs {
        game.queue_input(pid, dir);
    }
}
