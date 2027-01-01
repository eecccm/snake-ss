//! snake-ss 核心规则库：纯确定性、零 IO、零平台 API、可编译到 WASM。
//!
//! 本 crate 只包含游戏规则、出生槽位、确定性随机、对局状态与录像校验；
//! 不发起网络请求、不读写文件、不依赖系统时间或外部随机数库。
//!
//! 规则口径对应《贪吃蛇双人联机项目方案》v6.4 §9 / §12 / §18。

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

pub mod game;
pub mod replay;
pub mod spawn;

pub use game::*;
pub use replay::*;
pub use spawn::*;

/// 棋盘坐标（原点左上角，x 向右、y 向下）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// 沿指定方向前进一步。
    pub const fn step(self, dir: Dir) -> Self {
        Self {
            x: self.x + dir.dx(),
            y: self.y + dir.dy(),
        }
    }

    /// 曼哈顿距离（用于 AI 启发式与测试）。
    pub fn manhattan(self, other: Self) -> i32 {
        (self.x - other.x).abs() + (self.y - other.y).abs()
    }
}

/// 蛇的移动方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dir {
    Up,
    Right,
    Down,
    Left,
}

impl Dir {
    pub const ALL: [Dir; 4] = [Dir::Up, Dir::Right, Dir::Down, Dir::Left];

    pub const fn dx(self) -> i32 {
        match self {
            Dir::Left => -1,
            Dir::Right => 1,
            Dir::Up | Dir::Down => 0,
        }
    }

    pub const fn dy(self) -> i32 {
        match self {
            Dir::Up => -1,
            Dir::Down => 1,
            Dir::Left | Dir::Right => 0,
        }
    }

    /// 是否为 180° 反向（方向锁禁止）。
    pub const fn is_opposite(self, other: Dir) -> bool {
        matches!(
            (self, other),
            (Dir::Up, Dir::Down)
                | (Dir::Down, Dir::Up)
                | (Dir::Left, Dir::Right)
                | (Dir::Right, Dir::Left)
        )
    }
}

/// AI 难度分层（每名 AI 独立选择；只影响决策策略，不影响规则）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiDifficulty {
    Easy,
    #[default]
    Normal,
    Hard,
}

impl AiDifficulty {
    pub const ALL: [AiDifficulty; 3] = [AiDifficulty::Easy, AiDifficulty::Normal, AiDifficulty::Hard];

    /// 界面显示名。
    pub const fn label(self) -> &'static str {
        match self {
            AiDifficulty::Easy => "简单",
            AiDifficulty::Normal => "普通",
            AiDifficulty::Hard => "困难",
        }
    }
}

/// 玩家控制类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerKind {
    Human,
    Ai,
}

/// 单名参赛者配置。pid 从 1 开始连续编号，下标即 pid-1。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerConfig {
    pub pid: u8,
    pub name: String,
    pub join_seq: u64,
    pub kind: PlayerKind,
    pub ai_difficulty: Option<AiDifficulty>,
}

/// 对局配置（离线练习复用房间默认口径，不含口令/网络项）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GameConfig {
    /// 棋盘宽，16~64，默认 32。
    pub width: u16,
    /// 棋盘高，12~48，默认 24。
    pub height: u16,
    /// 固定节拍毫秒，默认 100。
    pub tick_ms: u32,
    /// 普通食物目标数量（尸体食物不占名额），1~8，默认 3。
    pub food_count: u8,
    /// 对局上限分钟数（可配），默认 15。
    pub max_minutes: u32,
    /// 本局确定性随机种子（写入录像）。
    pub frame_seed: u64,
    /// 本局标识（参与出生槽位分配哈希）。
    pub match_id: String,
    /// 局号，从 1 开始（参与出生槽位分配哈希）。
    pub round_no: u32,
}

impl Default for GameConfig {
    fn default() -> Self {
        Self {
            width: 32,
            height: 24,
            tick_ms: 100,
            food_count: 3,
            max_minutes: 15,
            frame_seed: 1,
            match_id: "local-practice".to_owned(),
            round_no: 1,
        }
    }
}

/// 对局结果：唯一真值函数 `decide` 的返回值。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// 获胜者 pid（1 起始）。
    Win(u8),
    Draw,
    Aborted,
}

impl Outcome {
    pub fn winner(self) -> Option<u8> {
        match self {
            Outcome::Win(pid) => Some(pid),
            Outcome::Draw | Outcome::Aborted => None,
        }
    }
}

/// 单局结束原因（正常结束只使用 Normal / TimeUp / BoardFull）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    /// 存活蛇 ≤ 1（0 存活也复用 normal 并判平）。
    Normal,
    /// 到达 `max_minutes`。
    TimeUp,
    /// 普通食物不足且无可用非预留空位。
    BoardFull,
    /// 暂停/退出等非正常结束（离线练习退出不保存完整录像）。
    Aborted,
}

/// 严格按 §9.2 的统一胜负函数。
///
/// `players`: `(alive, score)`，下标即 pid-1；只传入仍在房且未判负的玩家（含已死亡玩家）。
pub fn decide(players: &[(bool, u32)]) -> Outcome {
    let alive: Vec<usize> = players
        .iter()
        .enumerate()
        .filter(|(_, (a, _))| *a)
        .map(|(i, _)| i)
        .collect();

    if alive.is_empty() {
        return Outcome::Draw;
    }

    if alive.len() == 1 {
        let p = alive[0];
        let dead: Vec<usize> = players
            .iter()
            .enumerate()
            .filter(|(i, (a, _))| !*a && *i != p)
            .map(|(i, _)| i)
            .collect();
        if dead.is_empty() {
            return Outcome::Win((p + 1) as u8);
        }
        let max_dead = dead.iter().map(|&i| players[i].1).max().unwrap_or(0);
        if players[p].1 > max_dead {
            return Outcome::Win((p + 1) as u8);
        }
        if players[p].1 == max_dead {
            return Outcome::Draw;
        }
        let winners: Vec<usize> = dead
            .iter()
            .copied()
            .filter(|&i| players[i].1 == max_dead)
            .collect();
        return if winners.len() == 1 {
            Outcome::Win((winners[0] + 1) as u8)
        } else {
            Outcome::Draw
        };
    }

    let top = players.iter().map(|(_, s)| *s).max().unwrap_or(0);
    let winners: Vec<usize> = players
        .iter()
        .enumerate()
        .filter(|(_, (_, s))| *s == top)
        .map(|(i, _)| i)
        .collect();
    if winners.len() == 1 {
        Outcome::Win((winners[0] + 1) as u8)
    } else {
        Outcome::Draw
    }
}
