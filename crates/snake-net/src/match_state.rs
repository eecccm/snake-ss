//! 对局每 tick 全量状态 `state`（H→广播）与方向意图 `input`（C→H）校验（纯离线）。
//!
//! 对应方案 §10.1 状态包示例与 §10.2 输入校验 1~3：
//! - `state`：由 `snake_core::Game` 的 `snapshot()` 与最近一帧 `applied_inputs` 组装，字段形状与
//!   方案示例一致：`frame, status("running"/"ended"), snakes[{pid, alive, head, body, dir, score}],
//!   foods[[x, y]], applied_inputs[{pid, dir}]`（坐标统一 `[x, y]` 数组，`head = body[0]`）；
//!   方案示例未列尸体食物与障碍，本实现以可选字段 `corpse_foods`/`obstacles` 无损扩展：
//!   为空时不序列化，故无尸体/无障碍时与示例逐字段一致；
//! - `input` 校验（`InputGate`）：观众发 `input` 直接断开；对局未进行（未开局/已结束）丢弃；
//!   不在本局名册的 pid 断开；当前局已死亡玩家返回 `player_dead`（不打断连接、不计断开次数）；
//!   `seq` 回退/重复（`seq <= last_seq`）丢弃并计数，累计 5 次断开；同一帧只取第一条输入
//!   （其余同帧输入丢弃）；与当前方向 180° 相反丢弃；其余接受并交给调用方 `Game::queue_input`；
//! - 单条消息超限（默认 4 KB）由传输层按 [`INPUT_MAX_MESSAGE_BYTES`] 断开，本模块提供
//!   [`input_within_size_limit`] 供分帧前判定。
//!
//! 边界：不发送/加密消息、不推进 tick、不做传输层分帧与断开动作（只返回处置结论），
//! 不处理 AI 输入与掉线投票 `decide`。

use crate::Role;
use crate::messages::{InputMessage, StateInput, StateMessage, StateSnake, StateStatus};
use snake_core::{Dir, FrameSnapshot, Game, Point};
use std::collections::BTreeMap;

/// 单条 `input` 消息允许的最大字节数（§10.2 第 3 条，超出断开）。
pub const INPUT_MAX_MESSAGE_BYTES: usize = 4096;
/// `seq` 回退/异常累计达到该次数即断开（§10.2 第 2 条）。
pub const INPUT_SEQ_VIOLATION_LIMIT: u8 = 5;

/// `input` 是否在单条消息大小上限内（传输层据此断开超限连接）。
pub const fn input_within_size_limit(bytes: usize) -> bool {
    bytes <= INPUT_MAX_MESSAGE_BYTES
}

fn xy(p: &Point) -> [i32; 2] {
    [p.x, p.y]
}

/// 由一帧快照与本帧实际生效的输入组装 `state` 广播消息。
pub fn state_from_snapshot(snap: &FrameSnapshot, applied: &[(u8, Dir)]) -> StateMessage {
    let snakes = snap
        .snakes
        .iter()
        .map(|s| {
            let body: Vec<[i32; 2]> = s.body.iter().map(xy).collect();
            // 死亡蛇身体转为待生效尸体仍保留原身体格；空身体（防御）头坐标回退 [0, 0]。
            let head = body.first().copied().unwrap_or([0, 0]);
            StateSnake {
                pid: s.pid,
                alive: s.alive,
                head,
                body,
                dir: s.dir,
                score: s.score,
            }
        })
        .collect();
    StateMessage {
        frame: snap.frame,
        status: if snap.ended {
            StateStatus::Ended
        } else {
            StateStatus::Running
        },
        snakes,
        foods: snap.ordinary_foods.iter().map(xy).collect(),
        corpse_foods: snap.corpse_foods.iter().map(xy).collect(),
        obstacles: snap.obstacles.iter().map(xy).collect(),
        applied_inputs: applied
            .iter()
            .map(|&(pid, dir)| StateInput { pid, dir })
            .collect(),
    }
}

/// 直接从 `snake_core::Game` 组装当前帧 `state`（取 `frame == game.frame` 的最近一条输入记录）。
pub fn state_for_game(game: &Game) -> StateMessage {
    let snap = game.snapshot();
    let applied: &[(u8, Dir)] = game
        .applied_inputs
        .iter()
        .rev()
        .find(|fi| fi.frame == snap.frame)
        .map(|fi| fi.inputs.as_slice())
        .unwrap_or(&[]);
    state_from_snapshot(&snap, applied)
}

/// 丢弃本条输入的原因（不断开连接）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputDropReason {
    /// 对局未进行（等待大厅或已结束），本条忽略。
    NotRunning,
    /// 同一帧已接受过该玩家第一条输入，其余丢弃（§10.2 第 2 条）。
    SameFrameDuplicate,
    /// `seq` 回退/重复（未达断开阈值）。
    SeqRegression,
    /// 与当前方向 180° 相反。
    OppositeDirection,
}

impl InputDropReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            InputDropReason::NotRunning => "not_running",
            InputDropReason::SameFrameDuplicate => "same_frame_duplicate",
            InputDropReason::SeqRegression => "seq_regression",
            InputDropReason::OppositeDirection => "opposite_direction",
        }
    }
}

/// 需要断开该连接的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputDisconnectReason {
    /// 观众发送 `input`（观众无此消息，直接断开）。
    SpectatorInput,
    /// `pid` 不在本局名册。
    UnknownPlayer,
    /// `seq` 回退/异常累计满 [`INPUT_SEQ_VIOLATION_LIMIT`] 次。
    SeqViolationLimit,
}

impl InputDisconnectReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            InputDisconnectReason::SpectatorInput => "spectator_input",
            InputDisconnectReason::UnknownPlayer => "unknown_player",
            InputDisconnectReason::SeqViolationLimit => "seq_violation_limit",
        }
    }
}

/// `input` 处置结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputOutcome {
    /// 接受：调用方应 `Game::queue_input(pid, dir)`（或写入本帧输入集）。
    Accepted { pid: u8, dir: Dir },
    /// 已死亡玩家：拒绝并返回 `error code="player_dead"`，不打断连接、不计断开次数。
    PlayerDead { pid: u8 },
    /// 丢弃本条但保持连接。
    Dropped(InputDropReason),
    /// 断开该连接。
    Disconnect(InputDisconnectReason),
}

impl InputOutcome {
    /// 需要回给客户端的错误码（仅 `player_dead`；其余处置不含错误码）。
    pub const fn error_code(self) -> Option<&'static str> {
        match self {
            InputOutcome::PlayerDead { .. } => Some("player_dead"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct SeatState {
    alive: bool,
    dir: Dir,
    last_seq: Option<u64>,
    violations: u8,
    accepted_frame: Option<u64>,
}

/// 对局输入校验门（按 pid 记录 `seq`、违规计数、存活与当前方向）。
#[derive(Debug, Clone, Default)]
pub struct InputGate {
    running: bool,
    frame: u64,
    seats: BTreeMap<u8, SeatState>,
}

impl InputGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// 新一局开始：清空上一局 `seq`/违规计数并登记本局参赛者初始方向（名册外 pid 会被断开）。
    pub fn begin_match(&mut self, players: &[(u8, Dir)]) {
        self.seats.clear();
        for &(pid, dir) in players {
            self.seats.insert(
                pid,
                SeatState {
                    alive: true,
                    dir,
                    last_seq: None,
                    violations: 0,
                    accepted_frame: None,
                },
            );
        }
        self.running = true;
        self.frame = 0;
    }

    /// 本局结束（之后到达的 `input` 一律按 `not_running` 丢弃）。
    pub fn end_match(&mut self) {
        self.running = false;
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn frame(&self) -> u64 {
        self.frame
    }

    /// 某名玩家累计的 `seq` 回退/异常次数。
    pub fn violations(&self, pid: u8) -> u8 {
        self.seats.get(&pid).map_or(0, |s| s.violations)
    }

    /// 每 tick 用服务端快照刷新存活与当前方向；帧号前进时解除上一帧的“同帧已接受”标记。
    pub fn sync_snapshot(&mut self, snap: &FrameSnapshot) {
        let advanced = snap.frame != self.frame;
        self.frame = snap.frame;
        self.running = !snap.ended;
        for s in &snap.snakes {
            let seat = self.seats.entry(s.pid).or_insert(SeatState {
                alive: s.alive,
                dir: s.dir,
                last_seq: None,
                violations: 0,
                accepted_frame: None,
            });
            seat.alive = s.alive;
            seat.dir = s.dir;
            if advanced {
                seat.accepted_frame = None;
            }
        }
    }

    /// 校验一条 `input` 消息并给出处置结论（不修改 `running` 之外的连接状态）。
    pub fn on_input(&mut self, role: Role, msg: &InputMessage) -> InputOutcome {
        if role == Role::Spectator {
            return InputOutcome::Disconnect(InputDisconnectReason::SpectatorInput);
        }
        if !self.running {
            return InputOutcome::Dropped(InputDropReason::NotRunning);
        }
        let frame = self.frame;
        let Some(seat) = self.seats.get_mut(&msg.pid) else {
            return InputOutcome::Disconnect(InputDisconnectReason::UnknownPlayer);
        };
        // 已死亡玩家：拒绝并返回 player_dead，不改变 seq/违规计数。
        if !seat.alive {
            return InputOutcome::PlayerDead { pid: msg.pid };
        }
        if let Some(last) = seat.last_seq
            && msg.seq <= last
        {
            seat.violations = seat.violations.saturating_add(1);
            if seat.violations >= INPUT_SEQ_VIOLATION_LIMIT {
                return InputOutcome::Disconnect(InputDisconnectReason::SeqViolationLimit);
            }
            return InputOutcome::Dropped(InputDropReason::SeqRegression);
        }
        if seat.accepted_frame == Some(frame) {
            return InputOutcome::Dropped(InputDropReason::SameFrameDuplicate);
        }
        if msg.dir.is_opposite(seat.dir) {
            return InputOutcome::Dropped(InputDropReason::OppositeDirection);
        }
        seat.last_seq = Some(msg.seq);
        seat.accepted_frame = Some(frame);
        InputOutcome::Accepted {
            pid: msg.pid,
            dir: msg.dir,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::ProtocolMessage;
    use snake_core::{GameConfig, PlayerConfig, PlayerKind, SnakeSnapshot};

    fn game_three() -> Game {
        let config = GameConfig {
            frame_seed: 42,
            match_id: "m-1".into(),
            round_no: 1,
            ..GameConfig::default()
        };
        let players = vec![
            PlayerConfig {
                pid: 1,
                name: "房主".into(),
                join_seq: 1,
                kind: PlayerKind::Human,
                ai_difficulty: None,
            },
            PlayerConfig {
                pid: 2,
                name: "玩家二".into(),
                join_seq: 2,
                kind: PlayerKind::Human,
                ai_difficulty: None,
            },
            PlayerConfig {
                pid: 3,
                name: "AI-normal-1".into(),
                join_seq: 3,
                kind: PlayerKind::Ai,
                ai_difficulty: Some(snake_core::AiDifficulty::Normal),
            },
        ];
        Game::new(config, players).unwrap()
    }

    fn snap(frame: u64, ended: bool, snakes: &[(u8, bool, Dir)]) -> FrameSnapshot {
        FrameSnapshot {
            frame,
            snakes: snakes
                .iter()
                .map(|&(pid, alive, dir)| SnakeSnapshot {
                    pid,
                    alive,
                    body: vec![Point::new(i32::from(pid), 0)],
                    dir,
                    score: 0,
                    cause: None,
                })
                .collect(),
            ordinary_foods: Vec::new(),
            corpse_foods: Vec::new(),
            obstacles: Vec::new(),
            pending_corpses: Vec::new(),
            ended,
            end_reason: None,
            outcome: None,
        }
    }

    fn input(pid: u8, seq: u64, dir: Dir) -> InputMessage {
        InputMessage { pid, seq, dir }
    }

    #[test]
    fn state_for_game_matches_documented_wire_shape() {
        let mut game = game_three();
        game.step();
        let state = state_for_game(&game);
        assert_eq!(state.frame, 1);
        assert_eq!(state.status, StateStatus::Running);
        assert_eq!(state.snakes.len(), 3);
        let first = &state.snakes[0];
        assert_eq!(first.pid, 1);
        assert!(first.alive);
        assert_eq!(first.head, first.body[0]);
        assert!(first.body.len() >= 2);
        // 默认 food_count = 3：普通食物 3 个，无尸体/障碍。
        assert_eq!(state.foods.len(), 3);
        assert!(state.corpse_foods.is_empty());
        assert!(state.obstacles.is_empty());
        // 首帧无输入时 applied_inputs 为空。
        assert!(state.applied_inputs.is_empty());

        let v = serde_json::to_value(ProtocolMessage::State(state.clone())).unwrap();
        assert_eq!(v["type"], "state");
        assert_eq!(v["frame"], 1);
        assert_eq!(v["status"], "running");
        assert_eq!(v["snakes"].as_array().unwrap().len(), 3);
        assert_eq!(v["snakes"][0]["head"].as_array().unwrap().len(), 2);
        assert_eq!(v["snakes"][0]["body"][0], v["snakes"][0]["head"]);
        assert_eq!(
            v["snakes"][0]["dir"],
            serde_json::to_value(first.dir).unwrap()
        );
        assert_eq!(v["foods"][0].as_array().unwrap().len(), 2);
        assert!(v.get("corpse_foods").is_none());
        assert!(v.get("obstacles").is_none());
        assert_eq!(
            serde_json::from_value::<ProtocolMessage>(v).unwrap(),
            ProtocolMessage::State(state)
        );
    }

    #[test]
    fn state_from_snapshot_reports_ended_status_extensions_and_applied_inputs() {
        let snapshot = FrameSnapshot {
            frame: 9,
            snakes: vec![
                SnakeSnapshot {
                    pid: 1,
                    alive: false,
                    body: vec![],
                    dir: Dir::Down,
                    score: 6,
                    cause: None,
                },
                SnakeSnapshot {
                    pid: 2,
                    alive: true,
                    body: vec![Point::new(3, 4), Point::new(4, 4)],
                    dir: Dir::Right,
                    score: 1,
                    cause: None,
                },
            ],
            ordinary_foods: vec![Point::new(5, 3)],
            corpse_foods: vec![Point::new(7, 8)],
            obstacles: vec![Point::new(1, 1), Point::new(2, 2)],
            pending_corpses: vec![],
            ended: true,
            end_reason: None,
            outcome: None,
        };
        let state = state_from_snapshot(&snapshot, &[(2, Dir::Left)]);
        assert_eq!(state.status, StateStatus::Ended);
        assert_eq!(state.frame, 9);
        // 空身体（防御路径）头坐标回退 [0, 0]。
        assert_eq!(state.snakes[0].head, [0, 0]);
        assert!(state.snakes[0].body.is_empty());
        assert_eq!(state.snakes[1].head, [3, 4]);
        assert_eq!(state.snakes[1].body, vec![[3, 4], [4, 4]]);
        assert_eq!(state.foods, vec![[5, 3]]);
        assert_eq!(state.corpse_foods, vec![[7, 8]]);
        assert_eq!(state.obstacles, vec![[1, 1], [2, 2]]);
        assert_eq!(
            state.applied_inputs,
            vec![StateInput {
                pid: 2,
                dir: Dir::Left
            }]
        );

        let v = serde_json::to_value(ProtocolMessage::State(state.clone())).unwrap();
        assert_eq!(v["status"], "ended");
        assert_eq!(v["corpse_foods"], serde_json::json!([[7, 8]]));
        assert_eq!(v["obstacles"], serde_json::json!([[1, 1], [2, 2]]));
        assert_eq!(
            v["applied_inputs"],
            serde_json::json!([{"pid": 2, "dir": "left"}])
        );
        assert_eq!(
            serde_json::from_value::<ProtocolMessage>(v).unwrap(),
            ProtocolMessage::State(state)
        );
    }

    #[test]
    fn input_first_per_frame_then_snapshot_dir_governs_opposite() {
        let mut gate = InputGate::new();
        gate.begin_match(&[(1, Dir::Right), (2, Dir::Left)]);
        assert!(gate.is_running());
        assert_eq!(gate.frame(), 0);

        assert_eq!(
            gate.on_input(Role::Player, &input(1, 1, Dir::Up)),
            InputOutcome::Accepted {
                pid: 1,
                dir: Dir::Up
            }
        );
        // 同一帧第二条（seq 更大、方向也合法）只取第一条。
        assert_eq!(
            gate.on_input(Role::Player, &input(1, 2, Dir::Down)),
            InputOutcome::Dropped(InputDropReason::SameFrameDuplicate)
        );
        // 同帧重复不计违规。
        assert_eq!(gate.violations(1), 0);

        // 下一帧：服务端快照把 pid1 方向定为 up。
        gate.sync_snapshot(&snap(1, false, &[(1, true, Dir::Up), (2, true, Dir::Left)]));
        assert_eq!(gate.frame(), 1);
        assert_eq!(
            gate.on_input(Role::Player, &input(1, 3, Dir::Right)),
            InputOutcome::Accepted {
                pid: 1,
                dir: Dir::Right
            }
        );
        // 与当前快照方向（left）相反 → 丢弃（不消耗同帧名额）。
        assert_eq!(
            gate.on_input(Role::Player, &input(2, 1, Dir::Right)),
            InputOutcome::Dropped(InputDropReason::OppositeDirection)
        );
        assert_eq!(gate.violations(2), 0);
        assert_eq!(
            gate.on_input(Role::Player, &input(2, 2, Dir::Up)),
            InputOutcome::Accepted {
                pid: 2,
                dir: Dir::Up
            }
        );
        assert_eq!(
            gate.on_input(Role::Player, &input(2, 3, Dir::Down)),
            InputOutcome::Dropped(InputDropReason::SameFrameDuplicate)
        );
    }

    #[test]
    fn input_seq_regression_counts_and_disconnects_at_five() {
        let mut gate = InputGate::new();
        gate.begin_match(&[(1, Dir::Right)]);
        assert_eq!(
            gate.on_input(Role::Player, &input(1, 10, Dir::Up)),
            InputOutcome::Accepted {
                pid: 1,
                dir: Dir::Up
            }
        );
        // 重复已接受的 seq（同一帧）也按回退计数，而不是同帧重复。
        assert_eq!(
            gate.on_input(Role::Player, &input(1, 10, Dir::Up)),
            InputOutcome::Dropped(InputDropReason::SeqRegression)
        );
        assert_eq!(gate.violations(1), 1);
        gate.sync_snapshot(&snap(1, false, &[(1, true, Dir::Up)]));
        // 未达 5 次：继续丢弃并累加。
        for expect in 2..=4u8 {
            assert_eq!(
                gate.on_input(Role::Player, &input(1, 9, Dir::Left)),
                InputOutcome::Dropped(InputDropReason::SeqRegression)
            );
            assert_eq!(gate.violations(1), expect);
        }
        // 第 5 次：断开。
        assert_eq!(
            gate.on_input(Role::Player, &input(1, 8, Dir::Left)),
            InputOutcome::Disconnect(InputDisconnectReason::SeqViolationLimit)
        );
        assert_eq!(gate.violations(1), 5);
        assert_eq!(
            InputDisconnectReason::SeqViolationLimit.as_str(),
            "seq_violation_limit"
        );
        assert!(input_within_size_limit(4096));
        assert!(!input_within_size_limit(4097));
    }

    #[test]
    fn input_dead_player_returns_player_dead_without_disconnect_count() {
        let mut gate = InputGate::new();
        gate.begin_match(&[(1, Dir::Right), (2, Dir::Left)]);
        gate.sync_snapshot(&snap(
            1,
            false,
            &[(1, true, Dir::Right), (2, false, Dir::Left)],
        ));

        for _ in 0..6 {
            let out = gate.on_input(Role::Player, &input(2, 1, Dir::Up));
            assert_eq!(out, InputOutcome::PlayerDead { pid: 2 });
            assert_eq!(out.error_code(), Some("player_dead"));
        }
        // 死亡玩家发输入既不累计违规也不断开（不打断连接），存活玩家不受影响。
        assert_eq!(gate.violations(2), 0);
        assert_eq!(
            gate.on_input(Role::Player, &input(1, 1, Dir::Down)),
            InputOutcome::Accepted {
                pid: 1,
                dir: Dir::Down
            }
        );
        assert_eq!(
            InputDropReason::OppositeDirection.as_str(),
            "opposite_direction"
        );
    }

    #[test]
    fn input_rejects_spectator_unknown_not_running_and_begin_match_resets_state() {
        let mut gate = InputGate::new();
        // 未开局：忽略。
        assert_eq!(
            gate.on_input(Role::Player, &input(1, 1, Dir::Up)),
            InputOutcome::Dropped(InputDropReason::NotRunning)
        );
        gate.begin_match(&[(1, Dir::Right)]);
        // 观众发 input：直接断开。
        assert_eq!(
            gate.on_input(Role::Spectator, &input(1, 1, Dir::Up)),
            InputOutcome::Disconnect(InputDisconnectReason::SpectatorInput)
        );
        // 名册外 pid：断开。
        assert_eq!(
            gate.on_input(Role::Player, &input(9, 1, Dir::Up)),
            InputOutcome::Disconnect(InputDisconnectReason::UnknownPlayer)
        );
        assert_eq!(
            InputDisconnectReason::SpectatorInput.as_str(),
            "spectator_input"
        );
        assert_eq!(
            InputDisconnectReason::UnknownPlayer.as_str(),
            "unknown_player"
        );

        assert_eq!(
            gate.on_input(Role::Player, &input(1, 5, Dir::Up)),
            InputOutcome::Accepted {
                pid: 1,
                dir: Dir::Up
            }
        );
        for _ in 0..3 {
            assert_eq!(
                gate.on_input(Role::Player, &input(1, 5, Dir::Up)),
                InputOutcome::Dropped(InputDropReason::SeqRegression)
            );
        }
        assert_eq!(gate.violations(1), 3);

        // 新一局重置 seq/违规计数/帧号。
        gate.begin_match(&[(1, Dir::Right)]);
        assert_eq!(gate.violations(1), 0);
        assert_eq!(gate.frame(), 0);
        assert_eq!(
            gate.on_input(Role::Player, &input(1, 1, Dir::Up)),
            InputOutcome::Accepted {
                pid: 1,
                dir: Dir::Up
            }
        );

        // 快照 ended → 本局结束，之后输入丢弃。
        gate.sync_snapshot(&snap(2, true, &[(1, true, Dir::Up)]));
        assert!(!gate.is_running());
        assert_eq!(
            gate.on_input(Role::Player, &input(1, 2, Dir::Left)),
            InputOutcome::Dropped(InputDropReason::NotRunning)
        );
        // end_match 幂等。
        gate.end_match();
        assert!(!gate.is_running());
        assert_eq!(InputDropReason::NotRunning.as_str(), "not_running");
        assert_eq!(
            InputDropReason::SameFrameDuplicate.as_str(),
            "same_frame_duplicate"
        );
        assert_eq!(InputDropReason::SeqRegression.as_str(), "seq_regression");
    }
}
