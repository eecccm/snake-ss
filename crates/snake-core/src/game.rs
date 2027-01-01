//! 单局游戏状态机与规则结算。
//!
//! tick 时序严格按方案 §9.1（v5.7 固定顺序）：
//! ① 应用待生效尸体 → ② 处理新障碍格上的存活蛇头死亡 → ③ 补足普通食物并判 board_full
//! → ④ 读取方向锁输入并同时结算移动/吃食物/碰撞 → ⑤ 结算结束条件。
//!
//! 本文件不含任何 IO、系统时间、线程或随机数库依赖。

use crate::spawn::{assign_spawns, first64_sha256, SplitMix64, SpawnAssignment};
use crate::{
    decide, AiDifficulty, Dir, EndReason, GameConfig, Outcome, PlayerConfig, PlayerKind, Point,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// 正常碰撞死亡原因（serde 名称与方案 `cause` 字段一致）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeathCause {
    Wall,
    #[serde(rename = "self")]
    SelfCollision,
    Body,
    HeadOn,
    Obstacle,
    CorpseObstacle,
}

/// 尸体 50/50 结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorpseKind {
    Food,
    Obstacle,
}

/// 食物类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FoodKind {
    Ordinary,
    Corpse,
}

/// 蛇的静态与动态状态。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snake {
    pub pid: u8,
    pub name: String,
    pub kind: PlayerKind,
    pub ai_difficulty: Option<AiDifficulty>,
    pub join_seq: u64,
    /// 出生槽位 0..N-1。
    pub slot: u8,
    /// 是否存活（false 后不会复活）。
    pub alive: bool,
    /// 蛇身，头在前、尾在后。
    pub body: Vec<Point>,
    pub dir: Dir,
    pub score: u32,
    /// 死亡原因；存活时为 None。
    pub cause_of_death: Option<DeathCause>,
}

/// 待生效尸体：`effective_frame = died_frame + 1`，生效前其身体格为预留格。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCorpse {
    pub pid: u8,
    pub died_frame: u64,
    pub effective_frame: u64,
    pub kind: CorpseKind,
    pub cells: Vec<Point>,
}

/// 录像/回放事件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameEvent {
    pub frame: u64,
    pub kind: EventKind,
}

/// 事件类型（`type` 字段标识，便于 JSON 录像回放）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    Input { pid: u8, dir: Dir },
    Ate { pid: u8, pos: Point, food: FoodKind, score: u32 },
    SnakeDied { pid: u8, cause: DeathCause, cells: Vec<Point> },
    CorpseRolled { pid: u8, result: CorpseKind },
    CorpseCells { pid: u8, kind: CorpseKind, cells: Vec<Point>, effective_frame: u64, reserved: bool },
    CorpseApplied { pid: u8, kind: CorpseKind, cells: Vec<Point> },
    FoodRefill { spawned: Vec<Point>, ordinary_count: usize },
    GameEnded { reason: EndReason, outcome: Outcome },
}

/// 某帧实际生效的输入（pid 升序、每 pid 至多一条；重放时按帧喂回）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameInputs {
    pub frame: u64,
    pub inputs: Vec<(u8, Dir)>,
}

/// 单步结算报告。
#[derive(Clone, Debug)]
pub struct StepReport {
    pub frame: u64,
    pub applied_inputs: Vec<(u8, Dir)>,
    pub ended: bool,
    pub reason: Option<EndReason>,
    pub outcome: Option<Outcome>,
}

/// 序列化快照（录像/哈希/测试用）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnakeSnapshot {
    pub pid: u8,
    pub alive: bool,
    pub body: Vec<Point>,
    pub dir: Dir,
    pub score: u32,
    pub cause: Option<DeathCause>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameSnapshot {
    pub frame: u64,
    pub snakes: Vec<SnakeSnapshot>,
    pub ordinary_foods: Vec<Point>,
    pub corpse_foods: Vec<Point>,
    pub obstacles: Vec<Point>,
    pub pending_corpses: Vec<PendingCorpse>,
    pub ended: bool,
    pub end_reason: Option<EndReason>,
    pub outcome: Option<Outcome>,
}

/// AI 可读取的公开盘面视图（不含 frame_seed、未来随机流或未公开输入）。
#[derive(Clone, Debug)]
pub struct GameView {
    pub width: i32,
    pub height: i32,
    pub frame: u64,
    pub food_count: usize,
    pub snakes: Vec<SnakeView>,
    pub ordinary_foods: Vec<Point>,
    pub corpse_foods: Vec<Point>,
    pub obstacles: Vec<Point>,
    /// 下一 tick 开始时生效的尸体障碍格（公开尸体公布信息）。
    pub dying_obstacles: Vec<Point>,
}

#[derive(Clone, Debug)]
pub struct SnakeView {
    pub pid: u8,
    pub alive: bool,
    pub body: Vec<Point>,
    pub dir: Dir,
    pub score: u32,
}

impl GameView {
    pub fn snake(&self, pid: u8) -> Option<&SnakeView> {
        self.snakes.iter().find(|s| s.pid == pid)
    }
}

/// 对局状态机。
pub struct Game {
    pub config: GameConfig,
    pub players: Vec<PlayerConfig>,
    pub spawn_assignments: Vec<SpawnAssignment>,
    /// 已结算的 tick 数（初始为 0）。
    pub frame: u64,
    pub snakes: Vec<Snake>,
    /// 普通食物（有序，已去重）。
    pub ordinary_foods: Vec<Point>,
    /// 尸体食物（有序，已去重；不占 food_count 名额）。
    pub corpse_foods: Vec<Point>,
    /// 固定障碍（有序，已去重）。
    pub obstacles: Vec<Point>,
    pub pending_corpses: Vec<PendingCorpse>,
    pub events: Vec<GameEvent>,
    /// 每 tick 实际生效的输入（顺序与 frame 1..=frame 对应）。
    pub applied_inputs: Vec<FrameInputs>,
    pending_inputs: Vec<(u8, Dir)>,
    pub ended: bool,
    pub end_reason: Option<EndReason>,
    pub outcome: Option<Outcome>,
    pub max_ticks: u64,
    hasher: Sha256,
}

impl Game {
    /// 按配置与玩家列表创建对局。
    ///
    /// 规则：2~8 名玩家，pid 必须为连续的 1..=N，至少 1 名真人；
    /// AI 必须提供难度，真人不得带 AI 难度。
    pub fn new(config: GameConfig, mut players: Vec<PlayerConfig>) -> Result<Self, String> {
        validate_config(&config)?;
        let n = players.len();
        if !(2..=8).contains(&n) {
            return Err(format!("玩家人数必须为 2~8，当前为 {n}"));
        }
        players.sort_by_key(|p| p.pid);
        for (i, p) in players.iter().enumerate() {
            if p.pid != (i + 1) as u8 {
                return Err("玩家 pid 必须从 1 开始连续编号".to_owned());
            }
            if p.name.trim().is_empty() {
                return Err("玩家名称不能为空".to_owned());
            }
            match p.kind {
                PlayerKind::Human => {
                    if p.ai_difficulty.is_some() {
                        return Err(format!("真人玩家 {} 不应设置 AI 难度", p.pid));
                    }
                }
                PlayerKind::Ai => {
                    if p.ai_difficulty.is_none() {
                        return Err(format!("AI 玩家 {} 必须选择难度", p.pid));
                    }
                }
            }
        }
        let human_count = players.iter().filter(|p| p.kind == PlayerKind::Human).count();
        if human_count == 0 {
            return Err("对局至少需要 1 名真人玩家".to_owned());
        }

        let spawn_assignments = assign_spawns(&config, &players);
        let mut snakes = Vec::with_capacity(n);
        for p in &players {
            let a = spawn_assignments
                .iter()
                .find(|a| a.pid == p.pid)
                .ok_or_else(|| format!("玩家 {} 缺少出生槽位分配", p.pid))?;
            let body: Vec<Point> = a.body.iter().map(|c| Point::new(c[0], c[1])).collect();
            if body.len() != 3 {
                return Err("初始蛇长度必须为 3".to_owned());
            }
            snakes.push(Snake {
                pid: p.pid,
                name: p.name.clone(),
                kind: p.kind,
                ai_difficulty: p.ai_difficulty,
                join_seq: p.join_seq,
                slot: a.slot,
                alive: true,
                body,
                dir: a.dir,
                score: 0,
                cause_of_death: None,
            });
        }

        let max_ticks = ((config.max_minutes as u64) * 60_000 / (config.tick_ms.max(1) as u64)).max(1);
        let mut game = Self {
            config,
            players,
            spawn_assignments,
            frame: 0,
            snakes,
            ordinary_foods: Vec::new(),
            corpse_foods: Vec::new(),
            obstacles: Vec::new(),
            pending_corpses: Vec::new(),
            events: Vec::new(),
            applied_inputs: Vec::new(),
            pending_inputs: Vec::new(),
            ended: false,
            end_reason: None,
            outcome: None,
            max_ticks,
            hasher: Sha256::new(),
        };
        if !game.spawn_initial_foods() {
            return Err("棋盘空间不足，无法放置初始普通食物".to_owned());
        }
        let snap = game.snapshot();
        hash_snapshot(&mut game.hasher, &snap);
        Ok(game)
    }

    /// 初始普通食物使用 frame=0 的确定性域生成，不计入 tick 事件。
    fn spawn_initial_foods(&mut self) -> bool {
        let mut blocked: BTreeSet<Point> = BTreeSet::new();
        for s in &self.snakes {
            if s.alive {
                blocked.extend(s.body.iter().copied());
            }
        }
        let mut candidates = self.free_cells(&blocked);
        let mut rng = SplitMix64::new(food_rng_seed(self.config.frame_seed, 0));
        let target = self.config.food_count as usize;
        while self.ordinary_foods.len() < target && !candidates.is_empty() {
            let idx = (rng.next_u64() % candidates.len() as u64) as usize;
            let p = candidates.swap_remove(idx);
            insert_sorted(&mut self.ordinary_foods, p);
        }
        self.ordinary_foods.len() >= target
    }

    fn free_cells(&self, blocked: &BTreeSet<Point>) -> Vec<Point> {
        let mut out = Vec::new();
        for y in 0..self.config.height as i32 {
            for x in 0..self.config.width as i32 {
                let p = Point::new(x, y);
                if !blocked.contains(&p) {
                    out.push(p);
                }
            }
        }
        out
    }

    pub fn width(&self) -> i32 {
        self.config.width as i32
    }

    pub fn height(&self) -> i32 {
        self.config.height as i32
    }

    pub fn total_frames(&self) -> u64 {
        self.frame
    }

    /// 当前 64 位十六进制 SHA-256（覆盖 frame 0 与每个已结算 tick 的完整快照）。
    pub fn frames_sha256(&self) -> String {
        hex(&self.hasher.clone().finalize())
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.frame.saturating_mul(self.config.tick_ms as u64)
    }

    /// 当前帧快照。
    pub fn snapshot(&self) -> FrameSnapshot {
        FrameSnapshot {
            frame: self.frame,
            snakes: self
                .snakes
                .iter()
                .map(|s| SnakeSnapshot {
                    pid: s.pid,
                    alive: s.alive,
                    body: s.body.clone(),
                    dir: s.dir,
                    score: s.score,
                    cause: s.cause_of_death,
                })
                .collect(),
            ordinary_foods: self.ordinary_foods.clone(),
            corpse_foods: self.corpse_foods.clone(),
            obstacles: self.obstacles.clone(),
            pending_corpses: self.pending_corpses.clone(),
            ended: self.ended,
            end_reason: self.end_reason,
            outcome: self.outcome,
        }
    }

    /// 公开盘面视图（AI / 界面只从这里读取，不暴露种子与隐藏输入）。
    pub fn public_view(&self) -> GameView {
        let mut dying_obstacles = Vec::new();
        for p in &self.pending_corpses {
            if p.kind == CorpseKind::Obstacle {
                dying_obstacles.extend(p.cells.iter().copied());
            }
        }
        sort_dedup(&mut dying_obstacles);
        GameView {
            width: self.width(),
            height: self.height(),
            frame: self.frame,
            food_count: self.config.food_count as usize,
            snakes: self
                .snakes
                .iter()
                .map(|s| SnakeView {
                    pid: s.pid,
                    alive: s.alive,
                    body: s.body.clone(),
                    dir: s.dir,
                    score: s.score,
                })
                .collect(),
            ordinary_foods: self.ordinary_foods.clone(),
            corpse_foods: self.corpse_foods.clone(),
            obstacles: self.obstacles.clone(),
            dying_obstacles,
        }
    }

    /// 提交一条原始方向输入；tick 结算时按 pid 升序、同 pid 取“第一条合法（非 180° 反向）”。
    /// 已结束、pid 非法或蛇已死亡时返回 false（仅表示未入队，不改变规则状态）。
    pub fn queue_input(&mut self, pid: u8, dir: Dir) -> bool {
        if self.ended {
            return false;
        }
        let Some(idx) = pid.checked_sub(1).map(|v| v as usize) else {
            return false;
        };
        let Some(s) = self.snakes.get(idx) else {
            return false;
        };
        if !s.alive {
            return false;
        }
        self.pending_inputs.push((pid, dir));
        true
    }

    /// 推进一个 tick。
    pub fn step(&mut self) -> StepReport {
        if self.ended {
            return StepReport {
                frame: self.frame,
                applied_inputs: Vec::new(),
                ended: true,
                reason: self.end_reason,
                outcome: self.outcome,
            };
        }

        let f = self.frame + 1;
        self.frame = f;

        // ① 应用上一 tick 待生效尸体结果。
        self.apply_pending_corpses(f);

        // ② 新障碍格上的存活蛇头死亡（正常碰撞死亡，生成下一 tick 生效的尸体项）。
        self.kill_snakes_on_corpse_obstacles(f);

        // ③ 补足普通食物并判 board_full。
        if !self.refill_ordinary_foods(f) {
            self.applied_inputs.push(FrameInputs { frame: f, inputs: Vec::new() });
            self.pending_inputs.clear();
            self.end_game(EndReason::BoardFull);
            self.finish_frame_hash();
            return self.report(Vec::new());
        }

        // ④ 读取方向锁输入并同时结算移动、吃食物、碰撞。
        let applied = self.resolve_inputs(f);
        self.move_and_resolve(f);

        // ⑤ 结束条件：存活 ≤1 优先于 time_up。
        let alive_count = self.snakes.iter().filter(|s| s.alive).count();
        let reason = if alive_count <= 1 {
            Some(EndReason::Normal)
        } else if f >= self.max_ticks {
            Some(EndReason::TimeUp)
        } else {
            None
        };
        if let Some(r) = reason {
            self.end_game(r);
        }

        self.applied_inputs.push(FrameInputs { frame: f, inputs: applied.clone() });
        self.finish_frame_hash();
        self.report(applied)
    }

    fn report(&self, applied: Vec<(u8, Dir)>) -> StepReport {
        StepReport {
            frame: self.frame,
            applied_inputs: applied,
            ended: self.ended,
            reason: self.end_reason,
            outcome: self.outcome,
        }
    }

    fn finish_frame_hash(&mut self) {
        let snap = self.snapshot();
        hash_snapshot(&mut self.hasher, &snap);
    }

    fn end_game(&mut self, reason: EndReason) {
        if self.ended {
            return;
        }
        self.ended = true;
        self.end_reason = Some(reason);
        let outcome = if reason == EndReason::Aborted {
            Outcome::Aborted
        } else {
            let players: Vec<(bool, u32)> = self.snakes.iter().map(|s| (s.alive, s.score)).collect();
            decide(&players)
        };
        self.outcome = Some(outcome);
        self.events.push(GameEvent {
            frame: self.frame,
            kind: EventKind::GameEnded { reason, outcome },
        });
    }

    /// 主动中止（离线练习退出时使用；不产生尸体、不保存完整对局）。
    pub fn abort(&mut self) {
        if !self.ended {
            self.end_game(EndReason::Aborted);
            self.finish_frame_hash();
        }
    }

    /// ① 应用所有 `effective_frame <= f` 的待生效尸体。
    /// 同批中障碍优先；已有固定障碍永不被覆盖；尸体食物落在障碍格无效；全部食物只留一份。
    fn apply_pending_corpses(&mut self, f: u64) {
        let mut due = Vec::new();
        let mut remain = Vec::new();
        for p in self.pending_corpses.drain(..) {
            if p.effective_frame <= f {
                due.push(p);
            } else {
                remain.push(p);
            }
        }
        self.pending_corpses = remain;
        if due.is_empty() {
            return;
        }
        due.sort_by_key(|p| p.pid);

        let mut new_obstacles: BTreeSet<Point> = BTreeSet::new();
        for p in &due {
            if p.kind == CorpseKind::Obstacle {
                new_obstacles.extend(p.cells.iter().copied());
            }
        }
        for c in &new_obstacles {
            insert_sorted(&mut self.obstacles, *c);
        }

        // 全部食物只留一份；已有固定障碍与同批障碍格上的食物无效。
        let mut food_added: Vec<Point> = Vec::new();
        for p in &due {
            if p.kind == CorpseKind::Food {
                for &c in &p.cells {
                    if !self.obstacles.contains(&c)
                        && !self.corpse_foods.contains(&c)
                        && !food_added.contains(&c)
                    {
                        food_added.push(c);
                    }
                }
            }
        }
        sort_dedup(&mut food_added);
        for c in &food_added {
            insert_sorted(&mut self.corpse_foods, *c);
        }

        for p in &due {
            let applied: Vec<Point> = p
                .cells
                .iter()
                .copied()
                .filter(|c| match p.kind {
                    CorpseKind::Obstacle => self.obstacles.contains(c),
                    CorpseKind::Food => {
                        !self.obstacles.contains(c) && self.corpse_foods.contains(c)
                    }
                })
                .collect();
            if !applied.is_empty() {
                self.events.push(GameEvent {
                    frame: f,
                    kind: EventKind::CorpseApplied { pid: p.pid, kind: p.kind, cells: applied },
                });
            }
        }
    }

    /// ② 检查所有存活蛇头：位于固定障碍格（含刚生效尸体障碍）者立即死亡。
    fn kill_snakes_on_corpse_obstacles(&mut self, f: u64) {
        let victims: Vec<(usize, Vec<Point>)> = self
            .snakes
            .iter()
            .enumerate()
            .filter(|(_, s)| s.alive && self.obstacles.contains(&s.body[0]))
            .map(|(i, s)| (i, dedup_points(&s.body)))
            .collect();
        for (idx, cells) in victims {
            self.kill_snake(idx, DeathCause::CorpseObstacle, cells, f);
        }
    }

    /// ③ 只统计普通食物数量；不足时在非蛇身、非食物、非障碍、非预留格中按确定性种子补足。
    /// 返回 false 表示应立刻以 `board_full` 结束；本 tick 存在预留格时不判满盘。
    fn refill_ordinary_foods(&mut self, f: u64) -> bool {
        let target = self.config.food_count as usize;
        let mut reserved: BTreeSet<Point> = BTreeSet::new();
        for p in &self.pending_corpses {
            // 尚未生效的尸体项（effective_frame > 当前 frame）的身体格均为预留格。
            if p.effective_frame > f {
                reserved.extend(p.cells.iter().copied());
            }
        }

        let mut blocked: BTreeSet<Point> = reserved.clone();
        blocked.extend(self.obstacles.iter().copied());
        blocked.extend(self.ordinary_foods.iter().copied());
        blocked.extend(self.corpse_foods.iter().copied());
        for s in &self.snakes {
            if s.alive {
                blocked.extend(s.body.iter().copied());
            }
        }

        let mut candidates = self.free_cells(&blocked);
        let mut rng = SplitMix64::new(food_rng_seed(self.config.frame_seed, f));
        let mut spawned = Vec::new();
        while self.ordinary_foods.len() < target && !candidates.is_empty() {
            let idx = (rng.next_u64() % candidates.len() as u64) as usize;
            let p = candidates.swap_remove(idx);
            insert_sorted(&mut self.ordinary_foods, p);
            spawned.push(p);
        }
        sort_dedup(&mut spawned);
        if !spawned.is_empty() {
            self.events.push(GameEvent {
                frame: f,
                kind: EventKind::FoodRefill {
                    spawned,
                    ordinary_count: self.ordinary_foods.len(),
                },
            });
        }

        if self.ordinary_foods.len() < target && candidates.is_empty() {
            // 补足后仍不足且无可用非预留空位：本 tick 有预留格则继续，否则 board_full。
            return !reserved.is_empty();
        }
        true
    }

    /// ④a 方向锁：同一 tick 按 pid 升序应用；同 pid 多条输入取第一条合法（非 180° 反向）。
    fn resolve_inputs(&mut self, f: u64) -> Vec<(u8, Dir)> {
        let raw = std::mem::take(&mut self.pending_inputs);
        let mut applied = Vec::new();
        for idx in 0..self.snakes.len() {
            let pid = self.snakes[idx].pid;
            if !self.snakes[idx].alive {
                continue;
            }
            let current_dir = self.snakes[idx].dir;
            let first_legal = raw
                .iter()
                .find(|(p, d)| *p == pid && !d.is_opposite(current_dir))
                .map(|(_, d)| *d);
            if let Some(d) = first_legal {
                self.snakes[idx].dir = d;
                applied.push((pid, d));
                self.events
                    .push(GameEvent { frame: f, kind: EventKind::Input { pid, dir: d } });
            }
        }
        applied
    }

    /// ④b 同时结算移动、吃食物、碰撞。
    fn move_and_resolve(&mut self, f: u64) {
        struct Plan {
            next: Point,
            body: Vec<Point>,
            eat_ordinary: bool,
            eat_corpse: bool,
        }
        let n = self.snakes.len();
        let old_bodies: Vec<Vec<Point>> = self.snakes.iter().map(|s| s.body.clone()).collect();
        let mut plans: Vec<Option<Plan>> = Vec::with_capacity(n);

        for s in &self.snakes {
            if !s.alive {
                plans.push(None);
                continue;
            }
            let next = s.body[0].step(s.dir);
            let eat_ordinary = self.ordinary_foods.binary_search(&next).is_ok();
            let eat_corpse = self.corpse_foods.binary_search(&next).is_ok();
            let mut body = Vec::with_capacity(s.body.len() + 1);
            body.push(next);
            if eat_ordinary {
                // 普通食物：长度 +1（旧尾保留）。
                body.extend_from_slice(&s.body);
            } else {
                // 未进食或仅吃尸体食物：长度不变（旧尾移开，允许其他蛇进入）。
                let keep = s.body.len().saturating_sub(1);
                body.extend_from_slice(&s.body[..keep]);
            }
            plans.push(Some(Plan { next, body, eat_ordinary, eat_corpse }));
        }

        let mut causes: Vec<Option<DeathCause>> = vec![None; n];
        let mut head_entries: BTreeMap<Point, Vec<usize>> = BTreeMap::new();

        // 初始死亡：撞墙 / 撞固定障碍 / 同 tick 多蛇头同格（含迎面互换的蛇头同格）。
        for i in 0..n {
            let Some(plan) = &plans[i] else { continue };
            let head = plan.next;
            if head.x < 0 || head.y < 0 || head.x >= self.width() || head.y >= self.height() {
                causes[i] = Some(DeathCause::Wall);
            } else if self.obstacles.contains(&head) {
                causes[i] = Some(DeathCause::Obstacle);
            } else {
                head_entries.entry(head).or_default().push(i);
            }
        }
        for indices in head_entries.values() {
            if indices.len() >= 2 {
                for &i in indices {
                    if causes[i].is_none() {
                        causes[i] = Some(DeathCause::HeadOn);
                    }
                }
            }
        }

        // 撞自身：新蛇身（除蛇头）包含新蛇头格。
        for i in 0..n {
            if causes[i].is_some() {
                continue;
            }
            if let Some(plan) = &plans[i] {
                if plan.body[1..].contains(&plan.next) {
                    causes[i] = Some(DeathCause::SelfCollision);
                }
            }
        }

        // 撞他人身体：先移除本阶段已确定死亡的蛇；每轮同时判定并移除，重复至不再新增。
        // 已死亡蛇立即释放身体，不再阻挡其他蛇。
        loop {
            let alive_indices: Vec<usize> = (0..n)
                .filter(|&i| plans[i].is_some() && causes[i].is_none())
                .collect();
            let mut occupied: BTreeMap<Point, Vec<usize>> = BTreeMap::new();
            for &i in &alive_indices {
                if let Some(plan) = &plans[i] {
                    for &c in &plan.body {
                        occupied.entry(c).or_default().push(i);
                    }
                }
            }
            let mut newly = Vec::new();
            for &i in &alive_indices {
                if let Some(plan) = &plans[i] {
                    if let Some(owners) = occupied.get(&plan.next) {
                        if owners.iter().any(|&o| o != i) {
                            newly.push(i);
                        }
                    }
                }
            }
            if newly.is_empty() {
                break;
            }
            for i in newly {
                causes[i] = Some(DeathCause::Body);
            }
        }

        // 存活者：更新蛇身并结算吃食物（只有存活者才能吃到）。
        for i in 0..n {
            if causes[i].is_some() {
                continue;
            }
            let Some(plan) = &plans[i] else { continue };
            let pid = self.snakes[i].pid;
            self.snakes[i].body = plan.body.clone();
            let pos = plan.next;
            if plan.eat_ordinary {
                if let Ok(idx) = self.ordinary_foods.binary_search(&pos) {
                    self.ordinary_foods.remove(idx);
                    self.snakes[i].score += 1;
                    let score = self.snakes[i].score;
                    self.events.push(GameEvent {
                        frame: f,
                        kind: EventKind::Ate { pid, pos, food: FoodKind::Ordinary, score },
                    });
                }
            } else if plan.eat_corpse {
                if let Ok(idx) = self.corpse_foods.binary_search(&pos) {
                    self.corpse_foods.remove(idx);
                    self.snakes[i].score += 1;
                    let score = self.snakes[i].score;
                    self.events.push(GameEvent {
                        frame: f,
                        kind: EventKind::Ate { pid, pos, food: FoodKind::Corpse, score },
                    });
                }
            }
        }

        // 死亡者：正常碰撞死亡，整条一次 50/50；尸体从下一 tick 生效，身体格本 tick 记为预留格。
        // 死亡身体格取死亡前（本 tick 移动前）的原占据格，确保蛇身长度 == 分数 + 3。
        for i in 0..n {
            let Some(cause) = causes[i] else { continue };
            let cells = dedup_points(&old_bodies[i]);
            self.kill_snake(i, cause, cells, f);
        }
    }

    /// 将一条存活蛇按正常碰撞死亡处理：标记死亡、生成待生效尸体、写入事件。
    fn kill_snake(&mut self, idx: usize, cause: DeathCause, cells: Vec<Point>, f: u64) {
        if !self.snakes[idx].alive {
            return;
        }
        let pid = self.snakes[idx].pid;
        self.snakes[idx].alive = false;
        self.snakes[idx].cause_of_death = Some(cause);
        self.snakes[idx].body = cells.clone();

        let kind = roll_corpse(self.config.frame_seed, f, pid);
        let effective_frame = f + 1;
        self.pending_corpses.push(PendingCorpse {
            pid,
            died_frame: f,
            effective_frame,
            kind,
            cells: cells.clone(),
        });

        self.events.push(GameEvent {
            frame: f,
            kind: EventKind::SnakeDied { pid, cause, cells: cells.clone() },
        });
        self.events.push(GameEvent {
            frame: f,
            kind: EventKind::CorpseRolled { pid, result: kind },
        });
        self.events.push(GameEvent {
            frame: f,
            kind: EventKind::CorpseCells {
                pid,
                kind,
                cells,
                effective_frame,
                reserved: true,
            },
        });
    }
}

/// 校验对局配置（返回用户可读中文错误）。
pub fn validate_config(c: &GameConfig) -> Result<(), String> {
    if !(16..=64).contains(&c.width) {
        return Err(format!("棋盘宽度需在 16~64 之间，当前为 {}", c.width));
    }
    if !(12..=48).contains(&c.height) {
        return Err(format!("棋盘高度需在 12~48 之间，当前为 {}", c.height));
    }
    if !(20..=2000).contains(&c.tick_ms) {
        return Err(format!("tick 节拍需在 20~2000 ms 之间，当前为 {}", c.tick_ms));
    }
    if !(1..=8).contains(&c.food_count) {
        return Err(format!("普通食物数量需在 1~8 之间，当前为 {}", c.food_count));
    }
    if !(1..=120).contains(&c.max_minutes) {
        return Err(format!("对局上限需在 1~120 分钟之间，当前为 {}", c.max_minutes));
    }
    if c.match_id.trim().is_empty() {
        return Err("match_id 不能为空".to_owned());
    }
    Ok(())
}

/// 尸体整条一次 50/50：`frame_seed + frame + pid` 经域分离哈希得到确定性结果。
pub fn roll_corpse(frame_seed: u64, frame: u64, pid: u8) -> CorpseKind {
    let seed = first64_sha256(&[
        b"snake-corpse-v1",
        &frame_seed.to_le_bytes(),
        &frame.to_le_bytes(),
        &[pid],
    ]);
    if seed & 1 == 0 {
        CorpseKind::Food
    } else {
        CorpseKind::Obstacle
    }
}

/// 普通食物补足随机流种子：域分离 `snake-food-v1`，只依赖 frame_seed 与帧号。
pub fn food_rng_seed(frame_seed: u64, frame: u64) -> u64 {
    first64_sha256(&[
        b"snake-food-v1",
        &frame_seed.to_le_bytes(),
        &frame.to_le_bytes(),
    ])
}

fn insert_sorted(v: &mut Vec<Point>, p: Point) {
    match v.binary_search(&p) {
        Ok(_) => {}
        Err(i) => v.insert(i, p),
    }
}

fn sort_dedup(v: &mut Vec<Point>) {
    v.sort();
    v.dedup();
}

fn dedup_points(cells: &[Point]) -> Vec<Point> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for &c in cells {
        if seen.insert(c) {
            out.push(c);
        }
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    const TABLE: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(TABLE[(b >> 4) as usize] as char);
        s.push(TABLE[(b & 0x0f) as usize] as char);
    }
    s
}

fn hash_snapshot(h: &mut Sha256, s: &FrameSnapshot) {
    h.update(b"snake-snapshot-v1");
    h.update(s.frame.to_le_bytes());
    h.update((s.snakes.len() as u32).to_le_bytes());
    for sn in &s.snakes {
        h.update([sn.pid]);
        h.update([u8::from(sn.alive)]);
        h.update((sn.body.len() as u32).to_le_bytes());
        for p in &sn.body {
            h.update(p.x.to_le_bytes());
            h.update(p.y.to_le_bytes());
        }
        h.update([dir_code(sn.dir)]);
        h.update(sn.score.to_le_bytes());
        h.update([sn.cause.map(cause_code).unwrap_or(0)]);
    }
    for (tag, pts) in [
        (1u8, &s.ordinary_foods),
        (2u8, &s.corpse_foods),
        (3u8, &s.obstacles),
    ] {
        h.update([tag]);
        h.update((pts.len() as u32).to_le_bytes());
        for p in pts {
            h.update(p.x.to_le_bytes());
            h.update(p.y.to_le_bytes());
        }
    }
    h.update([4u8]);
    h.update((s.pending_corpses.len() as u32).to_le_bytes());
    for p in &s.pending_corpses {
        h.update([p.pid]);
        h.update(p.died_frame.to_le_bytes());
        h.update(p.effective_frame.to_le_bytes());
        h.update([match p.kind {
            CorpseKind::Food => 1,
            CorpseKind::Obstacle => 2,
        }]);
        h.update((p.cells.len() as u32).to_le_bytes());
        for c in &p.cells {
            h.update(c.x.to_le_bytes());
            h.update(c.y.to_le_bytes());
        }
    }
    h.update([u8::from(s.ended)]);
    h.update([s
        .end_reason
        .map(reason_code)
        .unwrap_or(0)]);
    match s.outcome {
        None => h.update([0u8, 0u8]),
        Some(Outcome::Win(pid)) => h.update([1u8, pid]),
        Some(Outcome::Draw) => h.update([2u8, 0u8]),
        Some(Outcome::Aborted) => h.update([3u8, 0u8]),
    }
}

fn dir_code(d: Dir) -> u8 {
    match d {
        Dir::Up => 1,
        Dir::Right => 2,
        Dir::Down => 3,
        Dir::Left => 4,
    }
}

fn cause_code(c: DeathCause) -> u8 {
    match c {
        DeathCause::Wall => 1,
        DeathCause::SelfCollision => 2,
        DeathCause::Body => 3,
        DeathCause::HeadOn => 4,
        DeathCause::Obstacle => 5,
        DeathCause::CorpseObstacle => 6,
    }
}

fn reason_code(r: EndReason) -> u8 {
    match r {
        EndReason::Normal => 1,
        EndReason::TimeUp => 2,
        EndReason::BoardFull => 3,
        EndReason::Aborted => 4,
    }
}

#[cfg(test)]
#[path = "game_tests.rs"]
mod tests;
