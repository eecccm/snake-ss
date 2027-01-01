//! 确定性随机数、固定镜像对称出生槽位与 `join_seq + pid + 种子` 槽位分配。
//!
//! 对应方案 §9.4.2 / §9.4.3（v5.8 Q9、v5.9 Q7）。

use crate::{GameConfig, PlayerConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// SplitMix64：确定性、无状态依赖的 64 位 PRNG（仅 `next_u64()` 取低 64 位）。
#[derive(Clone, Debug)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// 取 SHA-256 摘要的前 64 位（按小端解释）。
pub fn first64_sha256(parts: &[&[u8]]) -> u64 {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    let digest = h.finalize();
    let mut b = [0u8; 8];
    b.copy_from_slice(&digest[..8]);
    u64::from_le_bytes(b)
}

/// 一个固定对称出生槽位。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnSlot {
    /// 槽位编号 0..N-1。
    pub slot: usize,
    /// 蛇头坐标。
    pub head: [i32; 2],
    /// 初始朝向。
    pub dir: crate::Dir,
    /// 蛇身三格（头、颈、尾，沿反方向延伸 2 格）。
    pub body: [[i32; 2]; 3],
}

/// 某名玩家/AI 本局分配到的出生信息（写入 start 与录像 meta，可复算）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnAssignment {
    pub pid: u8,
    pub slot: u8,
    pub head: [i32; 2],
    pub dir: crate::Dir,
    pub body: Vec<[i32; 2]>,
}

/// 按 §9.4.2 生成固定镜像对称槽位集合（不依赖随机种子，整数运算）。
///
/// 约束：2 ≤ n ≤ 8；棋盘宽 16~64、高 12~48。
pub fn spawn_slots(width: u16, height: u16, n: usize) -> Vec<SpawnSlot> {
    debug_assert!((2..=8).contains(&n));
    let w = width as i32;
    let h = height as i32;
    let mut slots = Vec::with_capacity(n);

    let push = |slots: &mut Vec<SpawnSlot>, x: i32, head_y: i32, dir: crate::Dir| {
        let dy = match dir {
            crate::Dir::Down => -1,
            crate::Dir::Up => 1,
            _ => 0,
        };
        let hx = x;
        let hy = head_y;
        let slot = slots.len();
        slots.push(SpawnSlot {
            slot,
            head: [hx, hy],
            dir,
            body: [[hx, hy], [hx, hy + dy], [hx, hy + 2 * dy]],
        });
    };

    if n % 2 == 0 {
        // 偶数 N：180° 中心对称。前 m 个在顶边，后 m 个在底边。
        let m = n / 2;
        for k in 0..m {
            let x = (((k + 1) * w as usize) / (n + 1)) as i32;
            push(&mut slots, x, 2, crate::Dir::Down);
        }
        for k in 0..m {
            let x_top = (((k + 1) * w as usize) / (n + 1)) as i32;
            let x = w - 1 - x_top;
            push(&mut slots, x, h - 3, crate::Dir::Up);
        }
    } else {
        // 奇数 N：竖直中轴镜像。slot 0 为顶中，其余按“左、右”成对排列。
        let c = (w - 1) / 2;
        push(&mut slots, c, 2, crate::Dir::Down);
        let pairs = (n - 1) / 2;
        for k in 0..pairs {
            let d = (((c + 1) as usize * (2 * k + 1)) / n).max(1) as i32;
            push(&mut slots, c - d, h - 3, crate::Dir::Up);
            push(&mut slots, c + d, h - 3, crate::Dir::Up);
        }
    }
    slots
}

/// 按 §9.4.3 公式计算本局 `spawn_seed`：
/// `first64(SHA-256("snake-spawn-v1" || LE64(frame_seed) || match_id || LE32(round_no) || LE16(W) || LE16(H) || LE8(N)))`
pub fn spawn_seed(config: &GameConfig, player_count: usize) -> u64 {
    let seed_le = config.frame_seed.to_le_bytes();
    let round_le = config.round_no.to_le_bytes();
    let w_le = config.width.to_le_bytes();
    let h_le = config.height.to_le_bytes();
    let n_le = [player_count as u8];
    first64_sha256(&[
        b"snake-spawn-v1",
        &seed_le,
        config.match_id.as_bytes(),
        &round_le,
        &w_le,
        &h_le,
        &n_le,
    ])
}

/// 为全体玩家分配出生槽位：基础顺序 `(join_seq 升序, pid 升序)`，
/// 用 `spawn_seed` 驱动 SplitMix64 做 Fisher–Yates，`base[i]` 获得槽位 `i`。
///
/// 返回值按 pid 升序排列，便于查找与写入 `spawn_assignments[]`。
pub fn assign_spawns(config: &GameConfig, players: &[PlayerConfig]) -> Vec<SpawnAssignment> {
    let n = players.len();
    let slots = spawn_slots(config.width, config.height, n);
    let mut base: Vec<&PlayerConfig> = players.iter().collect();
    base.sort_by_key(|p| (p.join_seq, p.pid));

    let mut rng = SplitMix64::new(spawn_seed(config, n));
    for i in (1..n).rev() {
        let j = (rng.next_u64() % (i as u64 + 1)) as usize;
        base.swap(i, j);
    }

    // 洗牌后 base[i] 获得 slot i。
    let mut out = Vec::with_capacity(n);
    for (slot, p) in base.into_iter().enumerate() {
        let s = &slots[slot];
        out.push(SpawnAssignment {
            pid: p.pid,
            slot: slot as u8,
            head: s.head,
            dir: s.dir,
            body: s.body.to_vec(),
        });
    }
    out.sort_by_key(|a| a.pid);
    out
}
