//! snake-ss AI 对手库：简单 / 普通 / 困难三档，逐 AI 独立难度，可复现、不作弊。
//!
//! 对应方案 §9.4.1（v5.8 Q8 A）：
//! - AI 只能读取 `snake_core::GameView` 的公开盘面（蛇、普通/尸体食物、障碍、
//!   下一 tick 生效的尸体障碍格）；不读取 `frame_seed`、未来食物生成、未公开输入。
//! - 随机全部来自“公开盘面 + frame + pid + 难度”的确定性哈希，因此固定局面 +
//!   固定难度可复现。
//! - 三档只影响决策策略，不影响移动速度、分数、出生槽位、尸体 50/50 或计时。
//!
//! 该 crate 不依赖任何 IO / 平台 / 网络 API，Web 本地试玩与正式版离线练习共用。

#![forbid(unsafe_code)]

use snake_core::{
    first64_sha256, AiDifficulty, Dir, GameView, Point, SnakeView, SplitMix64,
};
use std::collections::VecDeque;

/// AI 策略版本号（写入录像；版本变化不改写历史录像重算结果）。
pub const STRATEGY_VERSION: &str = "snake-ai/1";

/// 为单个 AI 选择本 tick 的方向；蛇已死亡/不存在时返回 `None`。
pub fn choose_direction(view: &GameView, pid: u8, difficulty: AiDifficulty) -> Option<Dir> {
    let snake = view.snake(pid)?;
    if !snake.alive || snake.body.is_empty() {
        return None;
    }
    let legal: Vec<Dir> = Dir::ALL
        .into_iter()
        .filter(|d| !d.is_opposite(snake.dir))
        .collect();
    if legal.is_empty() {
        return None;
    }
    let safe: Vec<Dir> = legal
        .iter()
        .copied()
        .filter(|d| is_immediate_safe(view, snake, *d))
        .collect();
    let mut rng = SplitMix64::new(ai_seed(view, pid, difficulty));

    match difficulty {
        AiDifficulty::Easy => choose_easy(&legal, &safe, &mut rng),
        AiDifficulty::Normal => choose_normal(view, snake, &legal, &safe, &mut rng),
        AiDifficulty::Hard => choose_hard(view, snake, &legal, &safe, &mut rng),
    }
}

/// 为多个 AI 同时决策（每个 AI 独立难度；只使用当前公开盘面，不读取其他 AI 本 tick 未公开输入）。
/// 返回顺序与输入顺序一致；已死亡 AI 不返回条目。
pub fn choose_all(view: &GameView, ais: &[(u8, AiDifficulty)]) -> Vec<(u8, Dir)> {
    ais.iter()
        .filter_map(|&(pid, diff)| choose_direction(view, pid, diff).map(|d| (pid, d)))
        .collect()
}

fn choose_easy(legal: &[Dir], safe: &[Dir], rng: &mut SplitMix64) -> Option<Dir> {
    if legal.is_empty() {
        return None;
    }
    // 较高失误率：45% 概率在全部合法方向中随机（可能直接撞墙/撞身）。
    let mistaking = rng.next_u64() % 100 < 45;
    if mistaking || safe.is_empty() {
        Some(pick(legal, rng))
    } else {
        Some(pick(safe, rng))
    }
}

fn choose_normal(
    view: &GameView,
    snake: &SnakeView,
    legal: &[Dir],
    safe: &[Dir],
    rng: &mut SplitMix64,
) -> Option<Dir> {
    if safe.is_empty() {
        return Some(pick(legal, rng));
    }
    let mut best_dist: Option<u32> = None;
    let mut candidates: Vec<Dir> = Vec::new();
    for &d in safe {
        let next = snake.body[0].step(d);
        let dist = distance_to_ordinary_food(view, snake, next);
        match (dist, best_dist) {
            (Some(dd), None) => {
                best_dist = Some(dd);
                candidates.clear();
                candidates.push(d);
            }
            (Some(dd), Some(bd)) if dd < bd => {
                best_dist = Some(dd);
                candidates.clear();
                candidates.push(d);
            }
            (Some(dd), Some(bd)) if dd == bd => candidates.push(d),
            _ => {}
        }
    }
    if candidates.is_empty() {
        // 食物不可达：安全随机走位。
        Some(pick(safe, rng))
    } else {
        Some(pick(&candidates, rng))
    }
}

fn choose_hard(
    view: &GameView,
    snake: &SnakeView,
    legal: &[Dir],
    safe: &[Dir],
    rng: &mut SplitMix64,
) -> Option<Dir> {
    if safe.is_empty() {
        return Some(pick(legal, rng));
    }
    let total_free = view.width as usize * view.height as usize;
    let mut best: Option<(f64, Dir)> = None;
    for &d in safe {
        let next = snake.body[0].step(d);
        let eat_ordinary = view.ordinary_foods.contains(&next);
        let own_after = own_body_after(snake, d, eat_ordinary);

        // 自身可达空间（包含对自身新身体的避让）。
        let mut blocked = base_blocked(view);
        for &c in &own_after[1..] {
            mark_blocked(view, &mut blocked, c);
        }
        let others: Vec<(&SnakeView, Vec<Point>)> = view
            .snakes
            .iter()
            .filter(|s| s.pid != snake.pid && s.alive && !s.body.is_empty())
            .filter_map(|s| predicted_body_after_straight(view, s).map(|b| (s, b)))
            .collect();
        for (_, body) in &others {
            for &c in body {
                mark_blocked(view, &mut blocked, c);
            }
        }
        let space = flood_count(view, next, &blocked);
        let dist = distance_to_ordinary_food_blocked(view, next, &blocked);

        // 对手可达空间：把“我方新身体”也视为障碍，促使 AI 占据关键通道、压缩对手空间。
        let mut opp_blocked = base_blocked(view);
        for &c in &own_after {
            mark_blocked(view, &mut opp_blocked, c);
        }
        let mut opp_space_sum = 0usize;
        for (other, body) in &others {
            let mut b2 = opp_blocked.clone();
            for &c in body {
                mark_blocked(view, &mut b2, c);
            }
            // 同批其他对手（除自己外）的身体也阻挡该对手。
            for (o2, body2) in &others {
                if o2.pid != other.pid {
                    for &c in body2 {
                        mark_blocked(view, &mut b2, c);
                    }
                }
            }
            let other_next = other.body[0].step(other.dir);
            opp_space_sum += flood_count(view, other_next, &b2);
        }

        // 蛇头距离险格：靠近对手蛇头/其下一步位置要扣分。
        let mut danger = 0.0;
        for other in &view.snakes {
            if other.pid == snake.pid || !other.alive || other.body.is_empty() {
                continue;
            }
            let other_next = other.body[0].step(other.dir);
            let d1 = next.manhattan(other_next);
            if d1 <= 2 {
                danger += ((3 - d1) as f64) * 7.0;
            }
            let d2 = next.manhattan(other.body[0]);
            if d2 <= 1 {
                danger += 4.0;
            }
        }

        let mut score = 0.0;
        score += space as f64 * 1.4;
        score += match dist {
            Some(dd) => 60.0 - (dd as f64) * 2.0,
            None => {
                if view.ordinary_foods.is_empty() {
                    0.0
                } else {
                    -6.0
                }
            }
        };
        if eat_ordinary {
            score += 24.0;
        }
        // 封堵对手：对手可达面积越小越好（总空位 - 对手空间之和）。
        score += ((total_free.saturating_sub(opp_space_sum)) as f64) * 0.18;
        score -= danger;
        // 避免钻入死胡同：可达空位不足以容纳自身 + 2 时重罚。
        if space < own_after.len() + 2 {
            score -= 120.0;
        }
        // 微小确定性扰动仅用于同分打散，不改变安全排序。
        score += (rng.next_u64() % 1000) as f64 * 0.001;

        match best {
            Some((bs, _)) if bs >= score => {}
            _ => best = Some((score, d)),
        }
    }
    best.map(|(_, d)| d)
}

/// 是否在下一 tick 立即安全（不撞墙/障碍/将生效障碍/自身/其他蛇预测蛇身/对手下一步蛇头同格）。
pub fn is_immediate_safe(view: &GameView, snake: &SnakeView, dir: Dir) -> bool {
    if snake.body.is_empty() || dir.is_opposite(snake.dir) {
        return false;
    }
    let head = snake.body[0];
    let next = head.step(dir);
    if !in_bounds(view, next)
        || view.obstacles.contains(&next)
        || view.dying_obstacles.contains(&next)
    {
        return false;
    }
    let eat = view.ordinary_foods.contains(&next);
    let own_after = own_body_after(snake, dir, eat);
    if own_after[1..].contains(&next) {
        return false;
    }

    for other in &view.snakes {
        if other.pid == snake.pid || !other.alive || other.body.is_empty() {
            continue;
        }
        let other_next = other.body[0].step(other.dir);
        // 同 tick 两蛇头进入同一格：双方同时死亡。
        if other_next == next {
            return false;
        }
        // 其他蛇若下一步不会立即死亡，则其 tick 结束后的身体（含可进入的尾格判定）会阻挡我们。
        if let Some(body) = predicted_body_after_straight(view, other) {
            if body.iter().any(|p| *p == next) {
                return false;
            }
        }
    }
    true
}

/// 蛇沿 `dir` 移动后、未考虑死亡时的预计新蛇身（头在前）。
fn own_body_after(snake: &SnakeView, dir: Dir, eat_ordinary: bool) -> Vec<Point> {
    let next = snake.body[0].step(dir);
    let mut body = Vec::with_capacity(snake.body.len() + 1);
    body.push(next);
    if eat_ordinary {
        body.extend_from_slice(&snake.body);
    } else {
        let keep = snake.body.len().saturating_sub(1);
        body.extend_from_slice(&snake.body[..keep]);
    }
    body
}

/// 预测另一条蛇“保持当前方向直行”后的 tick 结束身体；若它下一步已注定撞墙/障碍/自身则返回 None。
/// 该预测只使用公开盘面，不代表能预知对方本 tick 的真实输入。
fn predicted_body_after_straight(view: &GameView, other: &SnakeView) -> Option<Vec<Point>> {
    if !other.alive || other.body.is_empty() {
        return None;
    }
    let next = other.body[0].step(other.dir);
    if !in_bounds(view, next)
        || view.obstacles.contains(&next)
        || view.dying_obstacles.contains(&next)
    {
        return None;
    }
    let eat = view.ordinary_foods.contains(&next);
    let body = own_body_after(other, other.dir, eat);
    if body[1..].contains(&next) {
        return None;
    }
    Some(body)
}

fn base_blocked(view: &GameView) -> Vec<bool> {
    let mut b = vec![false; view.width as usize * view.height as usize];
    for p in &view.obstacles {
        mark_blocked(view, &mut b, *p);
    }
    for p in &view.dying_obstacles {
        mark_blocked(view, &mut b, *p);
    }
    b
}

fn in_bounds(view: &GameView, p: Point) -> bool {
    p.x >= 0 && p.y >= 0 && p.x < view.width && p.y < view.height
}

fn cell_index(view: &GameView, p: Point) -> Option<usize> {
    if in_bounds(view, p) {
        Some(p.y as usize * view.width as usize + p.x as usize)
    } else {
        None
    }
}

fn mark_blocked(view: &GameView, blocked: &mut [bool], p: Point) {
    if let Some(i) = cell_index(view, p) {
        blocked[i] = true;
    }
}

/// 从 `start` 出发在非阻挡格中可达的格子数（包含起点）。
fn flood_count(view: &GameView, start: Point, blocked: &[bool]) -> usize {
    let Some(si) = cell_index(view, start) else {
        return 0;
    };
    if blocked[si] {
        return 0;
    }
    let w = view.width as usize;
    let h = view.height as usize;
    let mut seen = vec![false; w * h];
    let mut q = VecDeque::new();
    seen[si] = true;
    q.push_back(start);
    let mut count = 0usize;
    while let Some(p) = q.pop_front() {
        count += 1;
        for d in Dir::ALL {
            let n = p.step(d);
            let Some(ni) = cell_index(view, n) else {
                continue;
            };
            if !seen[ni] && !blocked[ni] {
                seen[ni] = true;
                q.push_back(n);
            }
        }
    }
    count
}

/// 普通难度：BFS 最短距离到最近普通食物。
/// 阻挡：固定障碍、下一 tick 尸体障碍格、其他蛇预测蛇身（已移开的尾格不算阻挡）；不包含自身蛇身。
fn distance_to_ordinary_food(view: &GameView, snake: &SnakeView, start: Point) -> Option<u32> {
    let mut blocked = base_blocked(view);
    for other in &view.snakes {
        if other.pid == snake.pid || !other.alive || other.body.is_empty() {
            continue;
        }
        if let Some(body) = predicted_body_after_straight(view, other) {
            for c in body {
                mark_blocked(view, &mut blocked, c);
            }
        }
    }
    distance_to_ordinary_food_blocked(view, start, &blocked)
}

/// 在给定阻挡格上，多源 BFS 求 `start` 到最近普通食物的步数（食物本身视为可通行目标）。
fn distance_to_ordinary_food_blocked(
    view: &GameView,
    start: Point,
    blocked: &[bool],
) -> Option<u32> {
    let si = cell_index(view, start)?;
    if view.ordinary_foods.is_empty() {
        return None;
    }
    let w = view.width as usize;
    let h = view.height as usize;
    let mut dist: Vec<Option<u32>> = vec![None; w * h];
    let mut q = VecDeque::new();
    for &f in &view.ordinary_foods {
        if let Some(fi) = cell_index(view, f) {
            if dist[fi].is_none() {
                dist[fi] = Some(0);
                q.push_back(f);
            }
        }
    }
    if dist[si].is_some() {
        return dist[si];
    }
    while let Some(p) = q.pop_front() {
        let d = dist[cell_index(view, p)?].unwrap_or(0);
        for dir in Dir::ALL {
            let n = p.step(dir);
            let Some(ni) = cell_index(view, n) else {
                continue;
            };
            if dist[ni].is_some() {
                continue;
            }
            // 阻挡格不能穿过；但食物源格即使被（其他蛇）身体占用也仍作为距离目标。
            if blocked[ni] {
                continue;
            }
            dist[ni] = Some(d + 1);
            if ni == si {
                return dist[ni];
            }
            q.push_back(n);
        }
    }
    dist[si]
}

fn pick(dirs: &[Dir], rng: &mut SplitMix64) -> Dir {
    // `Dir::ALL` 固定顺序保证空切片不会走到这里（合法方向至少 3 个）。
    let idx = (rng.next_u64() % dirs.len() as u64) as usize;
    dirs[idx]
}

/// AI 随机种子：只由公开盘面、frame、pid、难度派生，不接触 frame_seed 或未来随机流。
fn ai_seed(view: &GameView, pid: u8, difficulty: AiDifficulty) -> u64 {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"snake-ai-v1");
    bytes.extend_from_slice(&view.frame.to_le_bytes());
    bytes.push(pid);
    bytes.push(match difficulty {
        AiDifficulty::Easy => 1,
        AiDifficulty::Normal => 2,
        AiDifficulty::Hard => 3,
    });
    bytes.extend_from_slice(&view.width.to_le_bytes());
    bytes.extend_from_slice(&view.height.to_le_bytes());
    for s in &view.snakes {
        bytes.push(s.pid);
        bytes.push(u8::from(s.alive));
        bytes.push(match s.dir {
            Dir::Up => 1,
            Dir::Right => 2,
            Dir::Down => 3,
            Dir::Left => 4,
        });
        bytes.extend_from_slice(&s.score.to_le_bytes());
        bytes.extend_from_slice(&(s.body.len() as u16).to_le_bytes());
        for p in &s.body {
            bytes.extend_from_slice(&p.x.to_le_bytes());
            bytes.extend_from_slice(&p.y.to_le_bytes());
        }
    }
    for (tag, pts) in [
        (1u8, &view.ordinary_foods),
        (2u8, &view.corpse_foods),
        (3u8, &view.obstacles),
        (4u8, &view.dying_obstacles),
    ] {
        bytes.push(tag);
        bytes.extend_from_slice(&(pts.len() as u16).to_le_bytes());
        for p in pts {
            bytes.extend_from_slice(&p.x.to_le_bytes());
            bytes.extend_from_slice(&p.y.to_le_bytes());
        }
    }
    first64_sha256(&[&bytes])
}

#[cfg(test)]
mod tests {
    use super::*;
    use snake_core::SnakeView;

    fn snake(pid: u8, body: &[(i32, i32)], dir: Dir) -> SnakeView {
        SnakeView {
            pid,
            alive: true,
            body: body.iter().map(|&(x, y)| Point::new(x, y)).collect(),
            dir,
            score: 0,
        }
    }

    fn view(snakes: Vec<SnakeView>) -> GameView {
        GameView {
            width: 20,
            height: 14,
            frame: 7,
            food_count: 3,
            snakes,
            ordinary_foods: vec![Point::new(17, 1), Point::new(18, 1), Point::new(19, 1)],
            corpse_foods: vec![],
            obstacles: vec![],
            dying_obstacles: vec![],
        }
    }

    #[test]
    fn normal_and_hard_avoid_wall_and_immediate_death() {
        // 蛇头 (1,5) 朝左：Left 会撞墙，Up/Down 安全。
        let v = view(vec![
            snake(1, &[(1, 5), (2, 5), (3, 5)], Dir::Left),
            snake(2, &[(15, 10), (16, 10), (17, 10)], Dir::Left),
        ]);
        for diff in [AiDifficulty::Normal, AiDifficulty::Hard] {
            for _ in 0..20 {
                let d = choose_direction(&v, 1, diff).unwrap();
                assert_ne!(d, Dir::Left, "{diff:?} 不应选择立即撞墙");
                assert!(matches!(d, Dir::Up | Dir::Down));
            }
        }
    }

    #[test]
    fn avoids_dying_obstacles() {
        // 蛇1向右，前方 (6,5) 是下一 tick 将生效的尸体障碍。
        let mut v = view(vec![
            snake(1, &[(5, 5), (4, 5), (3, 5)], Dir::Right),
            snake(2, &[(15, 10), (16, 10), (17, 10)], Dir::Left),
        ]);
        v.dying_obstacles = vec![Point::new(6, 5)];
        v.ordinary_foods = vec![Point::new(6, 5), Point::new(18, 1), Point::new(19, 1)];
        for diff in [AiDifficulty::Normal, AiDifficulty::Hard] {
            let d = choose_direction(&v, 1, diff).unwrap();
            assert_ne!(d, Dir::Right, "{diff:?} 不应驶入将生效的尸体障碍");
        }
    }

    #[test]
    fn normal_prefers_shorter_path_to_ordinary_food() {
        // 蛇1在 (5,5) 向右，食物在 (8,5) 正前方；向上/向下会绕远；其他食物很远。
        let mut v = view(vec![
            snake(1, &[(5, 5), (4, 5), (3, 5)], Dir::Right),
            snake(2, &[(15, 10), (16, 10), (17, 10)], Dir::Left),
        ]);
        v.ordinary_foods = vec![Point::new(8, 5), Point::new(18, 1), Point::new(19, 1)];
        // 三种随机扰动下仍应选 Right（BFS 距离 3 vs 明显更远）。
        for frame in 0..8 {
            v.frame = frame;
            let d = choose_direction(&v, 1, AiDifficulty::Normal).unwrap();
            assert_eq!(d, Dir::Right, "普通 AI 应选择到最近普通食物的最短方向");
        }
    }

    #[test]
    fn avoids_self_collision_and_other_body() {
        // 蛇1向下是自身身体，向右安全；不能选择 Down。
        let v = view(vec![
            snake(1, &[(5, 5), (4, 5), (4, 6), (5, 6), (6, 6)], Dir::Right),
            snake(2, &[(15, 10), (16, 10), (17, 10)], Dir::Left),
        ]);
        for diff in [AiDifficulty::Normal, AiDifficulty::Hard] {
            let d = choose_direction(&v, 1, diff).unwrap();
            assert_ne!(d, Dir::Down, "{diff:?} 不应撞自身");
        }

        // 蛇1向右会撞到蛇2的身体。
        let v = view(vec![
            snake(1, &[(5, 5), (4, 5), (3, 5)], Dir::Right),
            snake(2, &[(6, 5), (6, 6), (6, 7)], Dir::Up),
            snake(3, &[(15, 10), (16, 10), (17, 10)], Dir::Left),
        ]);
        for diff in [AiDifficulty::Normal, AiDifficulty::Hard] {
            let d = choose_direction(&v, 1, diff).unwrap();
            assert_ne!(d, Dir::Right, "{diff:?} 不应直撞其他蛇身体");
        }
    }

    #[test]
    fn deterministic_and_per_ai_independent() {
        let v = view(vec![
            snake(1, &[(5, 5), (4, 5), (3, 5)], Dir::Right),
            snake(2, &[(15, 10), (16, 10), (17, 10)], Dir::Left),
            snake(3, &[(15, 3), (16, 3), (17, 3)], Dir::Left),
            snake(4, &[(3, 10), (2, 10), (1, 10)], Dir::Right),
        ]);
        for diff in AiDifficulty::ALL {
            let a = choose_direction(&v, 1, diff);
            let b = choose_direction(&v, 1, diff);
            assert_eq!(a, b, "同局面、同难度必须可复现");
        }
        let ais = [
            (2, AiDifficulty::Easy),
            (3, AiDifficulty::Normal),
            (4, AiDifficulty::Hard),
        ];
        let all = choose_all(&v, &ais);
        assert_eq!(all.len(), 3);
        for (pid, diff) in ais {
            assert_eq!(
                all.iter().find(|(p, _)| *p == pid).map(|(_, d)| *d),
                choose_direction(&v, pid, diff),
                "逐 AI 决策应互不干扰"
            );
        }
        // 死亡的 AI 不应返回输入。
        let mut v2 = v.clone();
        v2.snakes[1].alive = false;
        assert_eq!(choose_direction(&v2, 2, AiDifficulty::Hard), None);
    }

    #[test]
    fn easy_is_reproducible_and_only_returns_legal_directions() {
        let mut v = view(vec![
            snake(1, &[(5, 5), (4, 5), (3, 5)], Dir::Right),
            snake(2, &[(15, 10), (16, 10), (17, 10)], Dir::Left),
        ]);
        for frame in 0..100 {
            v.frame = frame;
            let d1 = choose_direction(&v, 1, AiDifficulty::Easy).unwrap();
            let d2 = choose_direction(&v, 1, AiDifficulty::Easy).unwrap();
            assert_eq!(d1, d2);
            assert!(!d1.is_opposite(Dir::Right), "任何难度都不得 180° 反向");
        }
    }
}
