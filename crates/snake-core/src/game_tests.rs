//! snake-core 规则单元测试（对应方案 §9 / §18 P1 验收项）。
//! 作为 `game` 的子模块，可直接构造边界盘面验证 tick 时序。

use super::*;
use crate::{spawn_slots, AiDifficulty, GameConfig, PlayerConfig, PlayerKind};

fn test_config() -> GameConfig {
    GameConfig {
        width: 20,
        height: 14,
        tick_ms: 100,
        food_count: 3,
        max_minutes: 15,
        frame_seed: 0xC0FF_EE01,
        match_id: "unit-test".to_owned(),
        round_no: 1,
    }
}

fn players(n: usize) -> Vec<PlayerConfig> {
    (1..=n as u8)
        .map(|pid| PlayerConfig {
            pid,
            name: if pid == 1 { "玩家".to_owned() } else { format!("AI{pid}") },
            join_seq: pid as u64,
            kind: if pid == 1 { PlayerKind::Human } else { PlayerKind::Ai },
            ai_difficulty: if pid == 1 { None } else { Some(AiDifficulty::Normal) },
        })
        .collect()
}

fn blank_game(n: usize) -> Game {
    let cfg = test_config();
    let mut g = Game::new(cfg, players(n)).unwrap();
    g.frame = 0;
    g.ended = false;
    g.end_reason = None;
    g.outcome = None;
    g.snakes.iter_mut().for_each(|s| {
        s.alive = false;
        s.body.clear();
        s.score = 0;
        s.cause_of_death = None;
    });
    g.ordinary_foods.clear();
    g.corpse_foods.clear();
    g.obstacles.clear();
    g.pending_corpses.clear();
    g.events.clear();
    g.applied_inputs.clear();
    g.pending_inputs.clear();
    g
}

fn place_snake(g: &mut Game, pid: u8, cells: &[(i32, i32)], dir: Dir, score: u32) {
    let s = &mut g.snakes[(pid - 1) as usize];
    s.alive = true;
    s.body = cells.iter().map(|&(x, y)| Point::new(x, y)).collect();
    s.dir = dir;
    s.score = score;
    s.cause_of_death = None;
}

fn park_foods(g: &mut Game, cells: &[(i32, i32)]) {
    g.ordinary_foods = cells.iter().map(|&(x, y)| Point::new(x, y)).collect();
    g.ordinary_foods.sort();
}

fn park_default(g: &mut Game) {
    park_foods(g, &[(17, 1), (18, 1), (19, 1)]);
}

fn far_snake(g: &mut Game, pid: u8, head: (i32, i32), dir: Dir) {
    // 构造一条远离主测试区的存活蛇（头 + 两节身体）。
    let (x, y) = head;
    let bx = x - dir.dx();
    let by = y - dir.dy();
    let tx = x - 2 * dir.dx();
    let ty = y - 2 * dir.dy();
    place_snake(g, pid, &[(x, y), (bx, by), (tx, ty)], dir, 0);
}

#[test]
fn decide_matches_every_rule_branch() {
    assert_eq!(decide(&[]), Outcome::Draw);
    assert_eq!(decide(&[(false, 0)]), Outcome::Draw);
    // 只有一名在房存活者且没有任何已死亡玩家：0 分也胜。
    assert_eq!(decide(&[(true, 0)]), Outcome::Win(1));
    // 存活者分数 == 死亡最高分 → 平局。
    assert_eq!(decide(&[(false, 5), (true, 5)]), Outcome::Draw);
    // 存活者严格高于死亡最高分 → 存活者胜。
    assert_eq!(decide(&[(false, 5), (true, 6)]), Outcome::Win(2));
    // 存活者低于死亡最高分 → 死亡最高分者胜。
    assert_eq!(decide(&[(false, 6), (true, 2)]), Outcome::Win(1));
    // 死亡最高分并列 → 平局。
    assert_eq!(decide(&[(false, 5), (false, 5), (true, 1)]), Outcome::Draw);
    // 多人存活到 time_up / board_full：所有玩家（含已死亡）一起比最高分。
    assert_eq!(decide(&[(true, 3), (true, 5), (false, 6)]), Outcome::Win(3));
    assert_eq!(decide(&[(true, 3), (true, 3)]), Outcome::Draw);
    assert_eq!(decide(&[(true, 3), (false, 3), (true, 1)]), Outcome::Draw);
    assert_eq!(decide(&[(true, 7), (false, 7), (true, 1)]), Outcome::Draw);
}

#[test]
fn spawn_slots_default_32x24_match_golden_table() {
    use Dir::{Down, Up};
    let cases: Vec<(usize, Vec<(i32, i32, Dir)>)> = vec![
        (2, vec![(10, 2, Down), (21, 21, Up)]),
        (3, vec![(15, 2, Down), (10, 21, Up), (20, 21, Up)]),
        (
            4,
            vec![(6, 2, Down), (12, 2, Down), (25, 21, Up), (19, 21, Up)],
        ),
        (
            5,
            vec![
                (15, 2, Down),
                (12, 21, Up),
                (18, 21, Up),
                (6, 21, Up),
                (24, 21, Up),
            ],
        ),
        (
            6,
            vec![
                (4, 2, Down),
                (9, 2, Down),
                (13, 2, Down),
                (27, 21, Up),
                (22, 21, Up),
                (18, 21, Up),
            ],
        ),
        (
            7,
            vec![
                (15, 2, Down),
                (13, 21, Up),
                (17, 21, Up),
                (9, 21, Up),
                (21, 21, Up),
                (4, 21, Up),
                (26, 21, Up),
            ],
        ),
        (
            8,
            vec![
                (3, 2, Down),
                (7, 2, Down),
                (10, 2, Down),
                (14, 2, Down),
                (28, 21, Up),
                (24, 21, Up),
                (21, 21, Up),
                (17, 21, Up),
            ],
        ),
    ];
    for (n, expected) in cases {
        let slots = spawn_slots(32, 24, n);
        assert_eq!(slots.len(), n, "N={n}");
        for (i, (x, y, dir)) in expected.iter().enumerate() {
            assert_eq!(slots[i].slot, i);
            assert_eq!((slots[i].head[0], slots[i].head[1], slots[i].dir), (*x, *y, *dir), "N={n} slot={i}");
            // 身体沿反方向延伸 2 格。
            let dy = match dir {
                Down => -1,
                Up => 1,
                _ => 0,
            };
            assert_eq!(slots[i].body[0], [*x, *y]);
            assert_eq!(slots[i].body[1], [*x, y + dy]);
            assert_eq!(slots[i].body[2], [*x, y + 2 * dy]);
        }
        // 所有槽位互不重叠。
        let mut cells = BTreeSet::new();
        for s in &slots {
            for c in s.body {
                assert!(cells.insert(c), "N={n} 槽位重叠于 {c:?}");
            }
        }
    }
}

#[test]
fn spawn_assignment_is_permutation_and_reproducible() {
    let cfg = test_config();
    let mut ps = players(4);
    // 故意打乱 join_seq 顺序，验证基础顺序按 (join_seq, pid) 排序。
    ps[0].join_seq = 9;
    ps[1].join_seq = 2;
    ps[2].join_seq = 7;
    ps[3].join_seq = 1;

    let a = assign_spawns(&cfg, &ps);
    let b = assign_spawns(&cfg, &ps);
    assert_eq!(a, b);
    let mut slots: Vec<u8> = a.iter().map(|x| x.slot).collect();
    slots.sort();
    assert_eq!(slots, vec![0, 1, 2, 3]);
    // 每个分配都与固定槽位集合一致。
    let fixed = spawn_slots(cfg.width, cfg.height, 4);
    for x in &a {
        let s = &fixed[x.slot as usize];
        assert_eq!(x.head, s.head);
        assert_eq!(x.dir, s.dir);
        assert_eq!(x.body, s.body.to_vec());
    }
    // 换种子后映射不应永远相同。
    let mut differed = false;
    for seed in 1..=16u64 {
        let mut c2 = cfg.clone();
        c2.frame_seed = seed;
        if assign_spawns(&c2, &ps) != a {
            differed = true;
            break;
        }
    }
    assert!(differed, "不同帧种子应改变槽位映射");
}

#[test]
fn initial_state_invariants_and_determinism() {
    let cfg = test_config();
    let g1 = Game::new(cfg.clone(), players(3)).unwrap();
    let g2 = Game::new(cfg, players(3)).unwrap();
    assert_eq!(g1.frame, 0);
    assert_eq!(g1.ordinary_foods.len(), 3);
    assert_eq!(g1.frames_sha256().len(), 64);
    assert_eq!(g1.frames_sha256(), g2.frames_sha256());
    let mut occupied = BTreeSet::new();
    for s in &g1.snakes {
        assert_eq!(s.body.len(), 3);
        assert_eq!(s.score, 0);
        assert!(s.alive);
        for c in &s.body {
            assert!(occupied.insert(*c), "蛇身重叠 {c:?}");
        }
    }
    for f in &g1.ordinary_foods {
        assert!(occupied.insert(*f), "食物与蛇身/其他食物重叠 {f:?}");
    }
}

#[test]
fn direction_lock_takes_first_legal_and_forbids_reverse() {
    let mut g = blank_game(2);
    place_snake(&mut g, 1, &[(5, 5), (4, 5), (3, 5)], Dir::Right, 0);
    far_snake(&mut g, 2, (1, 10), Dir::Down);
    park_default(&mut g);

    assert!(g.queue_input(1, Dir::Left)); // 反向，非法
    assert!(g.queue_input(1, Dir::Down)); // 第一条合法
    assert!(g.queue_input(1, Dir::Up)); // 后续合法但不应生效
    let report = g.step();
    assert_eq!(report.applied_inputs, vec![(1, Dir::Down)]);
    assert_eq!(g.snakes[0].dir, Dir::Down);
    assert_eq!(g.snakes[0].body[0], Point::new(5, 6));
    assert_eq!(g.applied_inputs[0].inputs, vec![(1, Dir::Down)]);
}

#[test]
fn vacated_tail_cell_can_be_entered() {
    let mut g = blank_game(3);
    place_snake(&mut g, 1, &[(5, 5), (4, 5), (3, 5)], Dir::Right, 0);
    // 下一 tick 3,5 是蛇1移开的尾格；蛇2从上方进入。
    place_snake(&mut g, 2, &[(3, 4), (3, 3), (3, 2)], Dir::Down, 0);
    far_snake(&mut g, 3, (15, 10), Dir::Left);
    park_default(&mut g);

    g.step();
    assert!(g.snakes[0].alive);
    assert!(g.snakes[1].alive, "实际移开的尾格不算撞身");
    assert_eq!(g.snakes[0].body, vec![Point::new(6, 5), Point::new(5, 5), Point::new(4, 5)]);
    assert_eq!(g.snakes[1].body[0], Point::new(3, 5));
    assert!(g.snakes[2].alive);
}

#[test]
fn growing_tail_stays_and_blocks_entrant() {
    let mut g = blank_game(3);
    place_snake(&mut g, 1, &[(5, 5), (4, 5), (3, 5)], Dir::Right, 0);
    place_snake(&mut g, 2, &[(3, 4), (3, 3), (3, 2)], Dir::Down, 0);
    far_snake(&mut g, 3, (15, 10), Dir::Left);
    // 蛇1吃到普通食物 → 增长、旧尾格 3,5 仍被占据。
    park_foods(&mut g, &[(6, 5), (18, 1), (19, 1)]);

    g.step();
    assert!(g.snakes[0].alive);
    assert_eq!(g.snakes[0].score, 1);
    assert_eq!(g.snakes[0].body.len(), 4);
    assert!(!g.snakes[1].alive);
    assert_eq!(g.snakes[1].cause_of_death, Some(DeathCause::Body));
    assert!(g.snakes[2].alive);
}

#[test]
fn same_tick_same_head_cell_all_die_and_draw_normal() {
    let mut g = blank_game(2);
    place_snake(&mut g, 1, &[(4, 5), (3, 5), (2, 5)], Dir::Right, 0);
    place_snake(&mut g, 2, &[(6, 5), (7, 5), (8, 5)], Dir::Left, 0);
    park_default(&mut g);

    let r = g.step();
    assert!(r.ended);
    assert_eq!(r.reason, Some(EndReason::Normal));
    assert_eq!(r.outcome, Some(Outcome::Draw));
    assert!(!g.snakes[0].alive);
    assert!(!g.snakes[1].alive);
    assert_eq!(g.snakes[0].cause_of_death, Some(DeathCause::HeadOn));
    assert_eq!(g.snakes[1].cause_of_death, Some(DeathCause::HeadOn));
    assert_eq!(g.pending_corpses.len(), 2);
    assert!(g.pending_corpses.iter().all(|p| p.effective_frame == 2));
}

#[test]
fn wall_death_releases_body_immediately_for_other_snake() {
    let mut g = blank_game(2);
    place_snake(&mut g, 1, &[(0, 5), (1, 5), (2, 5)], Dir::Left, 0);
    place_snake(&mut g, 2, &[(1, 4), (1, 3), (1, 2)], Dir::Down, 0);
    park_default(&mut g);

    g.step();
    assert!(!g.snakes[0].alive);
    assert_eq!(g.snakes[0].cause_of_death, Some(DeathCause::Wall));
    assert!(g.snakes[1].alive, "已死亡蛇立即释放身体，不阻挡其他蛇");
    assert_eq!(g.snakes[1].body[0], Point::new(1, 5));
    // 唯一存活者 0 分 == 已死亡者最高分 0 → 平局。
    assert_eq!(g.end_reason, Some(EndReason::Normal));
    assert_eq!(g.outcome, Some(Outcome::Draw));
    // 死亡身体取原占据格（3 节）。
    assert_eq!(g.pending_corpses[0].cells.len(), 3);
}

#[test]
fn self_and_body_collisions_detected() {
    // 撞自身（进入非尾节的旧身体格）。
    let mut g = blank_game(2);
    place_snake(&mut g, 1, &[(5, 5), (5, 6), (6, 6), (6, 5), (7, 5)], Dir::Right, 0);
    far_snake(&mut g, 2, (15, 10), Dir::Left);
    park_default(&mut g);
    g.step();
    assert_eq!(g.snakes[0].cause_of_death, Some(DeathCause::SelfCollision));

    // 撞他人身体（被撞者照常移动且不受影响）。
    let mut g = blank_game(3);
    place_snake(&mut g, 1, &[(5, 5), (4, 5), (3, 5)], Dir::Right, 0);
    // 蛇2向上移动后，新身体仍占 (6,5)（颈/身），蛇1撞上即死。
    place_snake(&mut g, 2, &[(6, 5), (6, 6), (6, 7)], Dir::Up, 0);
    far_snake(&mut g, 3, (15, 10), Dir::Left);
    park_default(&mut g);
    g.step();
    assert!(!g.snakes[0].alive);
    assert_eq!(g.snakes[0].cause_of_death, Some(DeathCause::Body));
    assert!(g.snakes[1].alive);
    assert!(g.snakes[2].alive);
}

#[test]
fn corpse_roll_is_deterministic_and_effective_next_tick() {
    let mut g = blank_game(3);
    place_snake(&mut g, 1, &[(0, 5), (1, 5), (2, 5)], Dir::Left, 0);
    far_snake(&mut g, 2, (8, 5), Dir::Right);
    far_snake(&mut g, 3, (15, 10), Dir::Left);
    park_default(&mut g);
    let seed = g.config.frame_seed;

    g.step(); // frame 1：蛇1撞墙死亡，尸体尚未生效
    assert!(!g.snakes[0].alive);
    assert!(!g.ended);
    assert_eq!(g.pending_corpses.len(), 1);
    let pending = g.pending_corpses[0].clone();
    assert_eq!(pending.died_frame, 1);
    assert_eq!(pending.effective_frame, 2);
    assert_eq!(pending.kind, roll_corpse(seed, 1, 1));
    // 本 tick 尸体结果尚未进入盘面。
    assert!(g.obstacles.is_empty());
    assert!(g.corpse_foods.is_empty());

    g.step(); // frame 2：先应用尸体
    assert!(g.pending_corpses.is_empty());
    match pending.kind {
        CorpseKind::Obstacle => {
            for c in &pending.cells {
                assert!(g.obstacles.contains(c));
            }
            assert!(g.corpse_foods.is_empty());
        }
        CorpseKind::Food => {
            for c in &pending.cells {
                assert!(g.corpse_foods.contains(c));
            }
            assert!(g.obstacles.is_empty());
        }
    }
    assert!(g.obstacles.is_empty() || pending.kind == CorpseKind::Obstacle);
    assert!(g
        .events
        .iter()
        .any(|e| matches!(e.kind, EventKind::CorpseApplied { pid: 1, .. }) && e.frame == 2));
}

#[test]
fn corpse_obstacle_kills_snake_head_at_next_tick_start() {
    let mut g = blank_game(3);
    place_snake(&mut g, 1, &[(2, 2), (1, 2), (0, 2)], Dir::Right, 0);
    place_snake(&mut g, 2, &[(5, 5), (5, 6), (5, 7)], Dir::Right, 0);
    far_snake(&mut g, 3, (15, 10), Dir::Left);
    park_default(&mut g);
    // 手工放置一条本 tick（frame=1）生效的尸体障碍，正好落在蛇2蛇头 (5,5)。
    g.pending_corpses.push(PendingCorpse {
        pid: 3,
        died_frame: 0,
        effective_frame: 1,
        kind: CorpseKind::Obstacle,
        cells: vec![Point::new(5, 5)],
    });

    let r = g.step();
    assert!(!g.snakes[1].alive);
    assert_eq!(g.snakes[1].cause_of_death, Some(DeathCause::CorpseObstacle));
    assert!(g.snakes[0].alive && g.snakes[2].alive);
    assert!(!r.ended, "仍有两条存活蛇");
    let new_pending = g
        .pending_corpses
        .iter()
        .find(|p| p.pid == 2)
        .expect("被尸体障碍击杀的蛇应生成下一 tick 生效的尸体项");
    assert_eq!(new_pending.effective_frame, 2);
    assert_eq!(new_pending.cells.len(), 3);
    assert!(g
        .events
        .iter()
        .any(|e| matches!(e.kind, EventKind::SnakeDied { pid: 2, cause: DeathCause::CorpseObstacle, .. })));
}

#[test]
fn corpse_food_on_head_is_not_auto_eaten() {
    let mut g = blank_game(3);
    place_snake(&mut g, 1, &[(5, 5), (4, 5), (3, 5)], Dir::Right, 0);
    far_snake(&mut g, 2, (8, 9), Dir::Right);
    far_snake(&mut g, 3, (15, 10), Dir::Left);
    park_default(&mut g);
    g.pending_corpses.push(PendingCorpse {
        pid: 3,
        died_frame: 0,
        effective_frame: 1,
        kind: CorpseKind::Food,
        cells: vec![Point::new(5, 5)],
    });

    g.step();
    assert!(g.snakes[0].alive);
    assert_eq!(g.snakes[0].body[0], Point::new(6, 5));
    assert_eq!(g.snakes[0].score, 0, "食物落在存活蛇头格不自动吃");
    assert!(g.corpse_foods.contains(&Point::new(5, 5)));
    assert_eq!(g.snakes[0].body.len(), 3);
}

#[test]
fn corpse_food_scores_one_without_growth() {
    let mut g = blank_game(3);
    place_snake(&mut g, 1, &[(5, 5), (4, 5), (3, 5)], Dir::Right, 0);
    far_snake(&mut g, 2, (8, 9), Dir::Right);
    far_snake(&mut g, 3, (15, 10), Dir::Left);
    park_default(&mut g);
    g.corpse_foods.push(Point::new(6, 5));

    g.step();
    assert!(g.snakes[0].alive);
    assert_eq!(g.snakes[0].score, 1);
    assert_eq!(g.snakes[0].body.len(), 3, "尸体食物只加分不增长");
    assert_eq!(g.snakes[0].body[0], Point::new(6, 5));
    assert!(g.corpse_foods.is_empty());
    assert_eq!(g.ordinary_foods.len(), 3, "尸体食物不占普通食物名额");
    assert!(g.events.iter().any(|e| matches!(
        e.kind,
        EventKind::Ate { pid: 1, food: FoodKind::Corpse, score: 1, .. }
    )));
}

#[test]
fn ordinary_food_grows_and_refills_at_next_tick_start_only() {
    let mut g = blank_game(3);
    place_snake(&mut g, 1, &[(5, 5), (4, 5), (3, 5)], Dir::Right, 0);
    far_snake(&mut g, 2, (8, 9), Dir::Right);
    far_snake(&mut g, 3, (15, 10), Dir::Left);
    park_foods(&mut g, &[(6, 5), (18, 1), (19, 1)]);

    g.step(); // frame 1：吃食物，长度 +1，分数 +1，但不立刻补食物
    assert_eq!(g.snakes[0].score, 1);
    assert_eq!(g.snakes[0].body.len(), 4);
    assert_eq!(g.ordinary_foods.len(), 2, "吃食物后的同一 tick 不补足");
    assert!(!g
        .events
        .iter()
        .any(|e| e.frame == 1 && matches!(e.kind, EventKind::FoodRefill { .. })));

    g.step(); // frame 2：开始时补足
    assert_eq!(g.ordinary_foods.len(), 3);
    assert!(g
        .events
        .iter()
        .any(|e| e.frame == 2 && matches!(e.kind, EventKind::FoodRefill { .. })));
    assert_eq!(g.snakes[0].body.len(), 4);
}

#[test]
fn corpse_overlap_obstacle_priority_and_food_dedup() {
    let mut g = blank_game(2);
    g.obstacles.push(Point::new(7, 7)); // 已有固定障碍永久保留
    g.pending_corpses = vec![
        PendingCorpse {
            pid: 1,
            died_frame: 0,
            effective_frame: 1,
            kind: CorpseKind::Food,
            cells: vec![Point::new(8, 8), Point::new(9, 8), Point::new(7, 7)],
        },
        PendingCorpse {
            pid: 2,
            died_frame: 0,
            effective_frame: 1,
            kind: CorpseKind::Obstacle,
            cells: vec![Point::new(9, 8), Point::new(10, 8)],
        },
        PendingCorpse {
            pid: 1,
            died_frame: 0,
            effective_frame: 1,
            kind: CorpseKind::Food,
            cells: vec![Point::new(8, 8), Point::new(11, 8)],
        },
    ];
    g.apply_pending_corpses(1);
    assert!(g.obstacles.contains(&Point::new(9, 8)));
    assert!(g.obstacles.contains(&Point::new(10, 8)));
    assert!(g.obstacles.contains(&Point::new(7, 7)));
    assert!(g.corpse_foods.contains(&Point::new(8, 8)));
    assert!(g.corpse_foods.contains(&Point::new(11, 8)));
    assert!(!g.corpse_foods.contains(&Point::new(9, 8)), "障碍优先于食物");
    assert!(!g.corpse_foods.contains(&Point::new(7, 7)), "已有固定障碍格上尸体食物无效");
    assert_eq!(
        g.corpse_foods.iter().filter(|p| **p == Point::new(8, 8)).count(),
        1,
        "重叠食物只留一份"
    );
}

#[test]
fn reserved_cells_are_not_filled_and_suppress_board_full_for_one_tick() {
    let cfg = GameConfig {
        width: 16,
        height: 12,
        tick_ms: 100,
        food_count: 1,
        max_minutes: 15,
        frame_seed: 42,
        match_id: "board-full-test".to_owned(),
        round_no: 1,
    };
    let mut g = Game::new(cfg, players(2)).unwrap();
    g.frame = 0;
    g.ended = false;
    g.end_reason = None;
    g.outcome = None;
    g.events.clear();
    g.applied_inputs.clear();
    g.pending_corpses.clear();
    g.corpse_foods.clear();
    g.ordinary_foods.clear();
    g.obstacles.clear();
    g.snakes.iter_mut().for_each(|s| {
        s.alive = false;
        s.body.clear();
        s.score = 0;
        s.cause_of_death = None;
    });
    place_snake(&mut g, 1, &[(0, 0), (1, 0), (2, 0)], Dir::Right, 0);
    place_snake(&mut g, 2, &[(15, 11), (14, 11), (13, 11)], Dir::Left, 0);

    // 除蛇身与预留格 (10,10) 外全部是障碍。
    let reserved_cell = Point::new(10, 10);
    for y in 0..12 {
        for x in 0..16 {
            let p = Point::new(x, y);
            let snake_cell = [Point::new(0, 0), Point::new(1, 0), Point::new(2, 0),
                Point::new(15, 11), Point::new(14, 11), Point::new(13, 11)]
                .contains(&p);
            if !snake_cell && p != reserved_cell {
                g.obstacles.push(p);
            }
        }
    }
    g.obstacles.sort();
    g.pending_corpses.push(PendingCorpse {
        pid: 2,
        died_frame: 1,
        effective_frame: 2,
        kind: CorpseKind::Food,
        cells: vec![reserved_cell],
    });

    // tick 1 开始：预留格不生成普通食物，也不据此判 board_full。
    assert!(g.refill_ordinary_foods(1), "存在预留格时本 tick 不判满盘");
    assert!(g.ordinary_foods.is_empty(), "预留格不得生成普通食物");

    // 假设尸体没有生效/移除预留后，下一 tick 唯一可用格 (10,10) 补足一个普通食物；
    // 仍不足 food_count=1？补足后已满 1，应返回 true。
    g.pending_corpses.clear();
    assert!(g.refill_ordinary_foods(2));
    assert_eq!(g.ordinary_foods, vec![reserved_cell]);

    // 再清空普通食物并封死唯一空位：无预留格 → board_full。
    g.ordinary_foods.clear();
    g.obstacles.push(reserved_cell);
    g.obstacles.sort();
    assert!(!g.refill_ordinary_foods(3), "无空位且无预留格应判 board_full");
}

#[test]
fn time_up_compares_all_players_scores() {
    let mut g = blank_game(2);
    place_snake(&mut g, 1, &[(5, 5), (4, 5), (3, 5)], Dir::Right, 2);
    far_snake(&mut g, 2, (15, 10), Dir::Left);
    g.snakes[1].score = 1;
    park_default(&mut g);
    g.max_ticks = 10;
    g.frame = 9;

    let r = g.step();
    assert!(r.ended);
    assert_eq!(r.reason, Some(EndReason::TimeUp));
    assert_eq!(r.outcome, Some(Outcome::Win(1)));
    assert_eq!(g.frame, 10);
}

#[test]
fn deterministic_inputs_and_replay_roundtrip() {
    // 用真实初始盘面 + 手工输入，跑到结束（无人操作很快就会撞墙）。
    let cfg = test_config();
    let run = || {
        let mut g = Game::new(cfg.clone(), players(3)).unwrap();
        let mut turn = 0u32;
        while !g.ended && g.frame < 500 {
            if g.frame % 3 == 0 {
                // 给蛇1一些简单转向输入，非法输入会被方向锁忽略。
                let d = match (turn / 3) % 4 {
                    0 => Dir::Down,
                    1 => Dir::Left,
                    2 => Dir::Up,
                    _ => Dir::Right,
                };
                g.queue_input(1, d);
                turn += 1;
            }
            g.step();
        }
        g
    };
    let g1 = run();
    let g2 = run();
    assert!(g1.ended, "500 帧内应正常结束");
    assert_eq!(g1.frames_sha256(), g2.frames_sha256());
    assert_eq!(g1.frame, g2.frame);
    assert_eq!(g1.applied_inputs, g2.applied_inputs);

    let replay = g1.to_replay("2026-12-31T12:00:00+08:00", "0.1.0-p1", "snake-ai/1").unwrap();
    assert_eq!(replay.result.frames_sha256, g1.frames_sha256());
    assert_eq!(replay.result.total_frames, g1.frame);
    let verified = replay.verify().expect("原录像应通过完整性校验");
    assert_eq!(verified.frames_sha256(), g1.frames_sha256());

    // 重建到中途再继续，应与完整回放状态一致。
    let mid = replay.rebuild_until(Some(g1.frame / 2)).unwrap();
    assert_eq!(mid.frame, g1.frame / 2);

    // 篡改一帧输入 → 校验必须失败。
    let mut bad = replay.clone();
    let idx = bad
        .inputs
        .iter()
        .position(|fi| !fi.inputs.is_empty())
        .expect("应至少有一帧人工输入");
    let (pid, old_dir) = bad.inputs[idx].inputs[0];
    bad.inputs[idx].inputs[0] = (pid, if old_dir == Dir::Up { Dir::Down } else { Dir::Up });
    assert!(bad.verify().is_err(), "篡改输入应被校验检出");

    // 篡改结果哈希 → 校验必须失败。
    let mut bad2 = replay.clone();
    bad2.result.frames_sha256 = "0".repeat(64);
    assert!(bad2.verify().is_err(), "篡改逐帧哈希应被校验检出");
}
