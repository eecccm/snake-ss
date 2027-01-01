//! snake-ss 桌面 GUI 主应用：首页 / 联机大厅占位 / 离线练习设置 / 对局 / 结算 /
//! 录像库 / 回放 / 设置。全程本地运行，不发起任何网络请求。

use crate::game_ui::{death_cause_label, draw_board};
use crate::storage::{
    delete_replay, load_replays, load_settings, replays_dir, save_replay, save_settings,
    utc_now_rfc3339, validate_nickname, ControlMode, ReplayEntry, Settings, ThemeKind, APP_VERSION,
};
use crate::theme::{apply_egui_style, palette_for, resolve_theme, snake_color, Palette};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, RichText, ScrollArea, Stroke,
    Ui, Vec2,
};
use snake_core::{
    feed_recorded_inputs, AiDifficulty, Dir, EndReason, Game, GameConfig, Outcome, PlayerConfig,
    PlayerKind, ReplayFile,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Lobby,
    PracticeSetup,
    Game,
    Result,
    ReplayLibrary,
    Replay,
    Settings,
}

impl Page {
    fn uses_bottom_nav(self) -> bool {
        matches!(
            self,
            Page::Home | Page::Lobby | Page::ReplayLibrary | Page::Settings
        )
    }
}

#[derive(Clone)]
enum ConfirmAction {
    AbortGame,
    RestartGame,
    DeleteReplay(usize),
    ResetSettings,
}

#[derive(Clone)]
struct ConfirmDialog {
    title: String,
    message: String,
    confirm_label: String,
    danger: bool,
    action: ConfirmAction,
}

pub struct GameSession {
    pub game: Game,
    pub ai_difficulties: Vec<(u8, AiDifficulty)>,
    pub human_pid: u8,
    pub accum_ms: f64,
    pub last_update: Instant,
    pub paused: bool,
    pub drag_start: Option<Pos2>,
    pub scroll_accum: Vec2,
    pub edge_start: Option<(Pos2, bool)>,
    pub edge_pull_open: bool,
}

#[derive(Clone)]
struct StandingRow {
    pid: u8,
    name: String,
    kind_label: String,
    difficulty_label: &'static str,
    score: u32,
    alive: bool,
    cause_label: &'static str,
    is_human: bool,
}

#[derive(Clone)]
struct ResultState {
    outcome: Outcome,
    reason: EndReason,
    standings: Vec<StandingRow>,
    total_frames: u64,
    elapsed_ms: u64,
    saved_path: Option<PathBuf>,
    saved_replay: Option<ReplayFile>,
    replay_error: Option<String>,
    auto_save_enabled: bool,
    board_w: u16,
    board_h: u16,
    tick_ms: u32,
}

struct ReplayPlayer {
    replay: ReplayFile,
    game: Game,
    frame: u64,
    playing: bool,
    speed: f32,
    accum_ms: f64,
    last_update: Instant,
    verify_msg: String,
    error_msg: Option<String>,
    slider_frame: u64,
    seek_dirty: bool,
    path: Option<PathBuf>,
}

pub struct SnakeApp {
    settings: Settings,
    page: Page,
    palette: Palette,
    effective_kind: ThemeKind,
    last_seen_system_dark: bool,
    pending_system_dark: bool,
    system_theme_modal: bool,
    setup_msg: Option<String>,
    page_msg: Option<String>,
    toast: Option<(String, Instant)>,
    storage_msg: Option<String>,
    session: Option<GameSession>,
    result: Option<ResultState>,
    replays: Vec<ReplayEntry>,
    replay_errors: Vec<String>,
    replay_selected: Option<usize>,
    replay_player: Option<ReplayPlayer>,
    confirm: Option<ConfirmDialog>,
    settings_saved_flash: bool,
}

impl SnakeApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self::from_ctx(&cc.egui_ctx)
    }

    fn from_ctx(ctx: &egui::Context) -> Self {
        install_cjk_fonts(ctx);
        let (settings, mut storage_msg) = load_settings();
        let (replays, replay_errors) = load_replays();
        if !replay_errors.is_empty() {
            let joined = replay_errors.join("；");
            storage_msg = Some(match storage_msg {
                Some(m) => format!("{m}；{joined}"),
                None => joined,
            });
        }
        let last_seen_system_dark = ctx
            .system_theme()
            .map(|t| t == egui::Theme::Dark)
            .unwrap_or(true);
        let effective_kind = resolve_theme(settings.theme, last_seen_system_dark);
        let palette = palette_for(effective_kind);
        apply_egui_style(ctx, &palette);
        Self {
            settings,
            page: Page::Home,
            palette,
            effective_kind,
            last_seen_system_dark,
            pending_system_dark: last_seen_system_dark,
            system_theme_modal: false,
            setup_msg: None,
            page_msg: None,
            toast: None,
            storage_msg,
            session: None,
            result: None,
            replays,
            replay_errors,
            replay_selected: None,
            replay_player: None,
            confirm: None,
            settings_saved_flash: false,
        }
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn persist_settings(&mut self) {
        match save_settings(&self.settings) {
            Ok(()) => {
                self.settings_saved_flash = true;
            }
            Err(e) => {
                self.storage_msg = Some(e);
            }
        }
    }

    fn refresh_replays(&mut self) {
        let (list, errors) = load_replays();
        self.replays = list;
        self.replay_errors = errors;
        if self.replay_selected.map(|i| i >= self.replays.len()).unwrap_or(false) {
            self.replay_selected = None;
        }
    }

    fn start_practice(&mut self) {
        // 校验昵称；非法时拒绝开局并就地提示（不静默替换）。
        let nickname = match validate_nickname(&self.settings.nickname) {
            Ok(n) => n,
            Err(e) => {
                self.setup_msg = Some(format!("昵称无效：{e}"));
                if self.page == Page::Result {
                    self.page = Page::PracticeSetup;
                }
                return;
            }
        };
        self.settings.nickname = nickname.clone();
        let ai_count = self.settings.ai_count.clamp(1, 3);
        self.settings.ai_count = ai_count;
        let cfg_w = self.settings.board_width;
        let cfg_h = self.settings.board_height;
        let cfg_tick = self.settings.tick_ms;
        let cfg_food = self.settings.food_count;
        let cfg_minutes = self.settings.max_minutes;

        let now_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        // 简单混合生成非零种子；只用于本局配置，写入录像，可复现。
        let frame_seed = now_nanos ^ (now_nanos >> 29) ^ 0x9E37_79B9_7F4A_7C15;
        let frame_seed = if frame_seed == 0 { 1 } else { frame_seed };
        let match_id = format!("offline-practice-{}", utc_now_rfc3339());

        let mut players = vec![PlayerConfig {
            pid: 1,
            name: nickname,
            join_seq: 1,
            kind: PlayerKind::Human,
            ai_difficulty: None,
        }];
        let mut ai_difficulties = Vec::new();
        for i in 0..ai_count as usize {
            let pid = (i + 2) as u8;
            let diff = self.settings.ai_difficulties[i];
            players.push(PlayerConfig {
                pid,
                name: format!("AI{}·{}", i + 1, diff.label()),
                join_seq: pid as u64,
                kind: PlayerKind::Ai,
                ai_difficulty: Some(diff),
            });
            ai_difficulties.push((pid, diff));
        }
        let config = GameConfig {
            width: cfg_w,
            height: cfg_h,
            tick_ms: cfg_tick,
            food_count: cfg_food,
            max_minutes: cfg_minutes,
            frame_seed,
            match_id,
            round_no: 1,
        };
        match Game::new(config, players) {
            Ok(game) => {
                self.setup_msg = None;
                self.page_msg = None;
                self.session = Some(GameSession {
                    game,
                    ai_difficulties,
                    human_pid: 1,
                    accum_ms: 0.0,
                    last_update: Instant::now(),
                    paused: false,
                    drag_start: None,
                    scroll_accum: Vec2::ZERO,
                    edge_start: None,
                    edge_pull_open: false,
                });
                self.result = None;
                self.page = Page::Game;
                self.persist_settings();
            }
            Err(e) => {
                self.setup_msg = Some(format!("无法开始对局：{e}"));
                if self.page == Page::Result {
                    self.page = Page::PracticeSetup;
                }
            }
        }
    }

    fn finish_game(&mut self) {
        let Some(sess) = self.session.take() else {
            return;
        };
        let game = &sess.game;
        let outcome = game.outcome.unwrap_or(Outcome::Draw);
        let reason = game.end_reason.unwrap_or(EndReason::Normal);
        let total_frames = game.frame;
        let elapsed_ms = game.elapsed_ms();
        let board_w = game.config.width;
        let board_h = game.config.height;
        let tick_ms = game.config.tick_ms;

        let mut rows: Vec<StandingRow> = game
            .snakes
            .iter()
            .map(|s| StandingRow {
                pid: s.pid,
                name: s.name.clone(),
                kind_label: match s.kind {
                    PlayerKind::Human => "真人".to_owned(),
                    PlayerKind::Ai => "AI".to_owned(),
                },
                difficulty_label: s.ai_difficulty.map(|d| d.label()).unwrap_or("—"),
                score: s.score,
                alive: s.alive,
                cause_label: death_cause_label(s.cause_of_death),
                is_human: s.pid == sess.human_pid,
            })
            .collect();
        rows.sort_by(|a, b| b.score.cmp(&a.score).then(a.pid.cmp(&b.pid)));

        let auto_save_enabled = self.settings.should_save_offline();
        let mut saved_path = None;
        let mut saved_replay = None;
        let mut replay_error = None;
        if auto_save_enabled {
            match game.to_replay(utc_now_rfc3339(), APP_VERSION, snake_ai::STRATEGY_VERSION) {
                Ok(replay) => match save_replay(&replay) {
                    Ok(path) => {
                        saved_path = Some(path);
                        saved_replay = Some(replay);
                    }
                    Err(e) => {
                        replay_error = Some(e);
                        saved_replay = Some(replay);
                    }
                },
                Err(e) => replay_error = Some(format!("生成录像失败：{e}")),
            }
        }
        self.result = Some(ResultState {
            outcome,
            reason,
            standings: rows,
            total_frames,
            elapsed_ms,
            saved_path,
            saved_replay,
            replay_error,
            auto_save_enabled,
            board_w,
            board_h,
            tick_ms,
        });
        self.page = Page::Result;
        self.refresh_replays();
    }

    fn open_replay(&mut self, replay: ReplayFile, path: Option<PathBuf>) {
        if let Err(e) = replay.verify() {
            self.page_msg = Some(format!("录像完整性校验失败，已拒绝回放：{e}"));
            self.page = Page::ReplayLibrary;
            return;
        }
        let init = match replay.rebuild_until(Some(0)) {
            Ok(g) => g,
            Err(e) => {
                self.page_msg = Some(format!("无法初始化回放：{e}"));
                self.page = Page::ReplayLibrary;
                return;
            }
        };
        let hash = replay.result.frames_sha256.clone();
        let short_hash: String = hash.chars().take(12).collect();
        self.replay_player = Some(ReplayPlayer {
            replay,
            game: init,
            frame: 0,
            playing: true,
            speed: 1.0,
            accum_ms: 0.0,
            last_update: Instant::now(),
            verify_msg: format!("完整性校验通过 · 逐帧哈希 {short_hash}…"),
            error_msg: None,
            slider_frame: 0,
            seek_dirty: false,
            path,
        });
        self.page = Page::Replay;
    }

    fn seek_replay(&mut self, target: u64) {
        let Some(p) = self.replay_player.as_mut() else {
            return;
        };
        if p.error_msg.is_some() {
            return;
        }
        let target = target.min(p.replay.result.total_frames);
        if target < p.frame {
            match p.replay.rebuild_until(Some(target)) {
                Ok(g) => {
                    p.game = g;
                    p.frame = target;
                }
                Err(e) => {
                    p.error_msg = Some(format!("回放重建失败：{e}"));
                    p.playing = false;
                }
            }
        } else {
            while p.frame < target {
                let idx = p.frame as usize;
                let Some(fi) = p.replay.inputs.get(idx) else {
                    break;
                };
                feed_recorded_inputs(&mut p.game, &fi.inputs);
                p.game.step();
                p.frame += 1;
                if p.game.ended && p.frame < target {
                    p.error_msg = Some(format!(
                        "录像在第 {} 帧已结束，但目标帧为 {target}",
                        p.frame
                    ));
                    p.playing = false;
                    break;
                }
            }
        }
        p.slider_frame = p.frame;
        p.seek_dirty = false;
        p.accum_ms = 0.0;
        p.last_update = Instant::now();
    }

    fn advance_replay_frames(&mut self, count: usize) {
        let Some(p) = self.replay_player.as_mut() else {
            return;
        };
        if p.error_msg.is_some() {
            p.playing = false;
            return;
        }
        for _ in 0..count {
            if p.frame >= p.replay.result.total_frames {
                p.playing = false;
                break;
            }
            let idx = p.frame as usize;
            let Some(fi) = p.replay.inputs.get(idx) else {
                p.error_msg = Some("录像输入帧缺失".to_owned());
                p.playing = false;
                break;
            };
            feed_recorded_inputs(&mut p.game, &fi.inputs);
            p.game.step();
            p.frame += 1;
            if p.frame >= p.replay.result.total_frames {
                p.playing = false;
            }
        }
        p.slider_frame = p.frame;
    }

    fn queue_human(&mut self, dir: Dir) {
        let Some(sess) = self.session.as_mut() else {
            return;
        };
        if sess.paused || sess.game.ended {
            return;
        }
        let pid = sess.human_pid;
        let _ = sess.game.queue_input(pid, dir);
    }

    fn execute_confirm(&mut self, action: ConfirmAction) {
        match action {
            ConfirmAction::AbortGame => {
                self.session = None;
                self.page = Page::Home;
                self.toast("已退出本局（未保存录像）");
            }
            ConfirmAction::RestartGame => {
                self.session = None;
                self.page = Page::Game;
                self.start_practice();
            }
            ConfirmAction::DeleteReplay(idx) => {
                if let Some(entry) = self.replays.get(idx).cloned() {
                    match delete_replay(&entry.path) {
                        Ok(()) => {
                            self.replay_selected = None;
                            self.refresh_replays();
                            self.toast("已删除录像");
                        }
                        Err(e) => self.page_msg = Some(e),
                    }
                }
            }
            ConfirmAction::ResetSettings => {
                self.settings = Settings::default();
                self.effective_kind = resolve_theme(self.settings.theme, self.last_seen_system_dark);
                self.persist_settings();
                self.toast("已恢复默认设置");
            }
        }
    }

    // ====================== 主循环 ======================

    fn handle_game_keyboard(&mut self, ctx: &egui::Context) {
        if !self.settings.keyboard_shortcuts || self.confirm.is_some() || self.system_theme_modal {
            return;
        }
        let paused = self.session.as_ref().map(|s| s.paused).unwrap_or(true);
        if paused {
            return;
        }
        let dir = ctx.input(|i| {
            if i.key_pressed(egui::Key::ArrowUp) || i.key_pressed(egui::Key::W) {
                Some(Dir::Up)
            } else if i.key_pressed(egui::Key::ArrowRight) || i.key_pressed(egui::Key::D) {
                Some(Dir::Right)
            } else if i.key_pressed(egui::Key::ArrowDown) || i.key_pressed(egui::Key::S) {
                Some(Dir::Down)
            } else if i.key_pressed(egui::Key::ArrowLeft) || i.key_pressed(egui::Key::A) {
                Some(Dir::Left)
            } else {
                None
            }
        });
        if let Some(d) = dir {
            self.queue_human(d);
        }
    }

    fn tick_game(&mut self, ctx: &egui::Context) {
        let Some(sess) = self.session.as_mut() else {
            return;
        };
        let now = Instant::now();
        let dt_ms = (now - sess.last_update).as_secs_f64() * 1000.0;
        sess.last_update = now;
        if sess.paused || sess.game.ended {
            return;
        }
        let tick = sess.game.config.tick_ms.max(1) as f64;
        sess.accum_ms += dt_ms.min(250.0);
        let mut steps = 0;
        while sess.accum_ms >= tick && steps < 4 && !sess.game.ended {
            sess.accum_ms -= tick;
            let view = sess.game.public_view();
            let decisions = snake_ai::choose_all(&view, &sess.ai_difficulties);
            for (pid, dir) in decisions {
                let _ = sess.game.queue_input(pid, dir);
            }
            let _ = sess.game.step();
            steps += 1;
        }
        let ended = sess.game.ended;
        if ended {
            self.finish_game();
        } else {
            ctx.request_repaint_after(Duration::from_millis(8));
        }
    }

    fn tick_replay(&mut self, ctx: &egui::Context) {
        let Some(p) = self.replay_player.as_mut() else {
            return;
        };
        let now = Instant::now();
        let dt_ms = (now - p.last_update).as_secs_f64() * 1000.0;
        p.last_update = now;
        if !p.playing || p.error_msg.is_some() {
            return;
        }
        let total = p.replay.result.total_frames;
        if p.frame >= total {
            p.playing = false;
            return;
        }
        let interval = (p.replay.config.tick_ms.max(1) as f64 / (p.speed.max(0.25) as f64)).max(1.0);
        p.accum_ms += dt_ms.min(250.0);
        let mut advance = 0usize;
        while p.accum_ms >= interval && advance < 8 && p.frame < total {
            p.accum_ms -= interval;
            advance += 1;
        }
        if advance > 0 {
            self.advance_replay_frames(advance);
        }
        if self.page == Page::Replay {
            ctx.request_repaint_after(Duration::from_millis(8));
        }
    }
}

impl eframe::App for SnakeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.update_ui(ctx);
    }
}

impl SnakeApp {
    /// 单帧 UI 驱动（与 eframe 解耦，便于无窗口单元测试覆盖所有页面渲染路径）。
    pub fn update_ui(&mut self, ctx: &egui::Context) {
        // 系统主题变化检测（v6.4 Q22）：仅当用户选择“跟随系统”时弹窗询问是否立即切换。
        let now_dark = ctx
            .system_theme()
            .map(|t| t == egui::Theme::Dark)
            .unwrap_or(self.last_seen_system_dark);
        if now_dark != self.last_seen_system_dark {
            self.last_seen_system_dark = now_dark;
            if self.settings.theme == ThemeKind::System {
                self.pending_system_dark = now_dark;
                self.system_theme_modal = true;
            }
        }
        if self.settings.theme == ThemeKind::System {
            if !self.system_theme_modal {
                self.effective_kind =
                    resolve_theme(ThemeKind::System, self.last_seen_system_dark);
            }
        } else {
            self.effective_kind = self.settings.theme;
        }
        self.palette = palette_for(self.effective_kind);
        apply_egui_style(ctx, &self.palette);

        if self.page == Page::Game {
            self.handle_game_keyboard(ctx);
            self.tick_game(ctx);
            if self.page == Page::Game {
                ctx.request_repaint_after(Duration::from_millis(8));
            }
        } else if self.page == Page::Replay {
            self.tick_replay(ctx);
        }

        if self.page.uses_bottom_nav() {
            self.draw_bottom_nav(ctx);
        }
        let p = self.palette;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.bg)
                    .inner_margin(egui::Margin::symmetric(20, 14)),
            )
            .show(ctx, |ui| match self.page {
                Page::Home => self.ui_home(ui),
                Page::Lobby => self.ui_lobby(ui),
                Page::PracticeSetup => self.ui_practice_setup(ui),
                Page::Game => self.ui_game(ui),
                Page::Result => self.ui_result(ui),
                Page::ReplayLibrary => self.ui_replay_library(ui),
                Page::Replay => self.ui_replay(ui),
                Page::Settings => self.ui_settings(ui),
            });

        self.draw_overlays(ctx);
        self.draw_confirm_dialog(ctx);
        self.draw_system_theme_dialog(ctx);

        if let Some((_, at)) = &self.toast {
            if at.elapsed() > Duration::from_millis(2600) {
                self.toast = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
    }
}

// ====================== 通用控件 ======================

fn install_cjk_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyhbd.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];
    for path in candidates {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let font = egui::FontData::from_owned(bytes);
        fonts.font_data.insert("cjk".to_owned(), Arc::new(font));
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "cjk".to_owned());
        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .push("cjk".to_owned());
        break;
    }
    ctx.set_fonts(fonts);
}

fn card_frame(p: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::same(16))
}

fn primary_button(ui: &mut Ui, p: &Palette, label: &str, min_width: f32) -> bool {
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .color(p.on_accent)
                .strong()
                .size(17.0),
        )
        .fill(p.accent)
        .stroke(Stroke::NONE)
        .min_size(Vec2::new(min_width, 48.0)),
    )
    .clicked()
}

fn secondary_button(ui: &mut Ui, p: &Palette, label: &str, min_width: f32) -> bool {
    ui.add(
        egui::Button::new(RichText::new(label).color(p.text).size(16.0))
            .fill(p.card)
            .stroke(Stroke::new(1.0_f32, p.border))
            .min_size(Vec2::new(min_width, 44.0)),
    )
    .clicked()
}

fn danger_button(ui: &mut Ui, p: &Palette, label: &str, min_width: f32) -> bool {
    ui.add(
        egui::Button::new(RichText::new(label).color(Color32::WHITE).strong())
            .fill(p.danger)
            .stroke(Stroke::NONE)
            .min_size(Vec2::new(min_width, 46.0)),
    )
    .clicked()
}

fn segmented<T: PartialEq + Copy>(
    ui: &mut Ui,
    current: &mut T,
    options: &[(T, &str)],
    p: &Palette,
    min_width: f32,
) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
        for (value, label) in options {
            let selected = *current == *value;
            let (bg, fg, stroke) = if selected {
                (p.accent, p.on_accent, p.accent)
            } else {
                (p.card, p.text, p.border)
            };
            let btn = egui::Button::new(RichText::new(*label).color(fg).strong())
                .fill(bg)
                .stroke(Stroke::new(1.0_f32, stroke))
                .min_size(Vec2::new(min_width, 44.0));
            if ui.add(btn).clicked() && !selected {
                *current = *value;
                changed = true;
            }
        }
    });
    changed
}

fn section_title(ui: &mut Ui, p: &Palette, text: &str) {
    ui.label(RichText::new(text).size(20.0).strong().color(p.text));
}

fn draw_scoreboard(ui: &mut Ui, p: &Palette, game: &Game) {
    ui.horizontal_wrapped(|ui| {
        for s in &game.snakes {
            let color = snake_color(s.pid);
            let status = if s.alive { "存活" } else { "死亡" };
            let diff = s
                .ai_difficulty
                .map(|d| format!(" · {}", d.label()))
                .unwrap_or_default();
            let text = format!("{}  {}分  {}{}{}", s.name, s.score, diff, if diff.is_empty() { "" } else { " · " }, status);
            egui::Frame::new()
                .fill(p.card)
                .stroke(Stroke::new(1.0_f32, if s.alive { color } else { p.border }))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("●").color(color).size(15.0));
                        ui.label(RichText::new(text).color(if s.alive { p.text } else { p.muted }).size(15.0));
                    });
                });
        }
    });
}

impl SnakeApp {
    // ====================== 底部导航 ======================

    fn draw_bottom_nav(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        egui::TopBottomPanel::bottom("bottom_nav")
            .frame(
                egui::Frame::new()
                    .fill(p.nav_bg)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .inner_margin(egui::Margin::symmetric(12, 8)),
            )
            .show(ctx, |ui| {
                let items = [
                    (Page::Home, "首页"),
                    (Page::Lobby, "大厅"),
                    (Page::ReplayLibrary, "录像"),
                    (Page::Settings, "设置"),
                ];
                let width = ui.available_width();
                let gap = 8.0;
                let item_w = (width - gap * 3.0) / 4.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(gap, 0.0);
                    for (page, label) in items {
                        let active = self.page == page;
                        let (bg, fg, stroke) = if active {
                            (p.accent, p.on_accent, p.accent)
                        } else {
                            (p.card, p.text, p.border)
                        };
                        let btn = egui::Button::new(RichText::new(label).color(fg).strong().size(16.0))
                            .fill(bg)
                            .stroke(Stroke::new(1.0_f32, stroke))
                            .min_size(Vec2::new(item_w.max(80.0), 48.0));
                        if ui.add_sized([item_w, 48.0], btn).clicked() && !active {
                            self.page = page;
                            self.page_msg = None;
                            self.setup_msg = None;
                            if page == Page::ReplayLibrary {
                                self.refresh_replays();
                            }
                        }
                    }
                });
            });
    }

    // ====================== 首页 ======================

    fn ui_home(&mut self, ui: &mut Ui) {
        let p = self.palette;
        ui.add_space(6.0);
        ui.label(RichText::new("snake-ss").size(42.0).strong().color(p.text));
        ui.label(
            RichText::new("贪吃蛇 · 多端联机 · 全渠道免费 · 开源 GPL-3.0")
                .size(16.0)
                .color(p.muted),
        );
        ui.add_space(14.0);

        if let Some(msg) = self.storage_msg.take() {
            egui::Frame::new()
                .fill(p.card)
                .stroke(Stroke::new(1.0_f32, p.danger))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.colored_label(p.danger, format!("提示：{msg}"));
                });
            ui.add_space(10.0);
        }

        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            card_frame(&p).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new("离线人机练习").size(24.0).strong().color(p.text));
                ui.add_space(4.0);
                ui.label(
                    RichText::new("玩家 vs 1~3 个 AI，每个 AI 可单独选择难度；全程不联网、不计联机战绩。")
                        .size(16.0)
                        .color(p.muted),
                );
                ui.add_space(12.0);
                if primary_button(ui, &p, "开始离线练习", 220.0) {
                    self.page = Page::PracticeSetup;
                    self.setup_msg = None;
                }
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let col_w = ((ui.available_width() - 12.0) / 2.0).max(200.0);
                ui.allocate_ui_with_layout(Vec2::new(col_w, 150.0), Layout::top_down(Align::Min), |ui| {
                    card_frame(&p).show(ui, |ui| {
                        ui.set_min_size(Vec2::new(col_w - 36.0, 112.0));
                        ui.label(RichText::new("录像库").size(20.0).strong().color(p.text));
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("本地已保存 {} 份离线练习录像，可回放与校验。", self.replays.len()))
                                .size(15.0)
                                .color(p.muted),
                        );
                        ui.add_space(8.0);
                        if secondary_button(ui, &p, "打开录像库", 150.0) {
                            self.refresh_replays();
                            self.replay_selected = None;
                            self.page = Page::ReplayLibrary;
                        }
                    });
                });
                ui.allocate_ui_with_layout(Vec2::new(col_w, 150.0), Layout::top_down(Align::Min), |ui| {
                    card_frame(&p).show(ui, |ui| {
                        ui.set_min_size(Vec2::new(col_w - 36.0, 112.0));
                        ui.label(RichText::new("设置").size(20.0).strong().color(p.text));
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("主题、方向操作方式、自动保存、默认棋盘与 AI 参数。")
                                .size(15.0)
                                .color(p.muted),
                        );
                        ui.add_space(8.0);
                        if secondary_button(ui, &p, "打开设置", 150.0) {
                            self.page = Page::Settings;
                        }
                    });
                });
            });
            ui.add_space(12.0);
            card_frame(&p).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new("本机状态").size(18.0).strong().color(p.text));
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("规则核心 snake-core · AI 策略 {}", snake_ai::STRATEGY_VERSION))
                        .size(15.0)
                        .color(p.muted),
                );
                ui.label(
                    RichText::new(format!("版本 {APP_VERSION} · 本地数据目录：{}", crate::storage::data_dir().display()))
                        .size(14.0)
                        .color(p.muted),
                );
                ui.label(
                    RichText::new("许可证：GPL-3.0（所有衍生作品必须开源）。联机大厅、房间、中继将在后续阶段开放，当前版本不含任何联网行为。")
                        .size(14.0)
                        .color(p.muted),
                );
            });
            ui.add_space(12.0);
        });
    }

    // ====================== 大厅（P1 占位） ======================

    fn ui_lobby(&mut self, ui: &mut Ui) {
        let p = self.palette;
        ui.label(RichText::new("联机大厅").size(28.0).strong().color(p.text));
        ui.add_space(10.0);
        card_frame(&p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new("联机功能尚未开放").size(22.0).strong().color(p.text));
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "当前版本为 P1 单机垂直切片：不创建房间、不监听端口、不发现局域网主机、不发起任何网络连接。后续版本将开放创建房间、加入房间、观战与回放。",
                )
                .size(16.0)
                .color(p.muted),
            );
            ui.add_space(14.0);
            if primary_button(ui, &p, "去离线人机练习", 220.0) {
                self.page = Page::PracticeSetup;
                self.setup_msg = None;
            }
        });
    }

    // ====================== 离线练习设置 ======================

    fn ui_practice_setup(&mut self, ui: &mut Ui) {
        let p = self.palette;
        ui.horizontal(|ui| {
            if secondary_button(ui, &p, "← 返回首页", 130.0) {
                self.page = Page::Home;
                self.setup_msg = None;
            }
            ui.add_space(8.0);
            ui.label(RichText::new("离线人机练习").size(28.0).strong().color(p.text));
        });
        ui.label(
            RichText::new("全程不联网 · 不计联机战绩 · 与联机版共用 snake-core / snake-ai")
                .size(14.0)
                .color(p.muted),
        );
        ui.add_space(8.0);

        if let Some(msg) = self.setup_msg.clone() {
            ui.colored_label(p.danger, msg);
            ui.add_space(4.0);
        }

        let mut changed = false;
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            card_frame(&p).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                section_title(ui, &p, "玩家");
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("昵称").color(p.muted));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings.nickname)
                            .desired_width(260.0)
                            .hint_text("玩家"),
                    );
                });
                match validate_nickname(&self.settings.nickname) {
                    Ok(_) => {
                        ui.label(RichText::new("1~16 字符，允许中文/字母/数字/常用标点，禁止 #+数字结尾。").size(13.0).color(p.muted));
                    }
                    Err(e) => {
                        ui.colored_label(p.danger, format!("昵称无效：{e}"));
                    }
                }
            });
            ui.add_space(10.0);

            card_frame(&p).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                section_title(ui, &p, "AI 对手");
                ui.add_space(6.0);
                let mut ai_count = self.settings.ai_count.clamp(1, 3);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("AI 数量").color(p.muted));
                    let opts = [(1u8, "1 个"), (2u8, "2 个"), (3u8, "3 个")];
                    if segmented(ui, &mut ai_count, &opts, &p, 88.0) {
                        changed = true;
                    }
                });
                self.settings.ai_count = ai_count;
                ui.add_space(6.0);
                for i in 0..ai_count as usize {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("AI {}", i + 1)).strong().color(p.text));
                        let current = &mut self.settings.ai_difficulties[i];
                        let opts = [
                            (AiDifficulty::Easy, "简单"),
                            (AiDifficulty::Normal, "普通"),
                            (AiDifficulty::Hard, "困难"),
                        ];
                        if segmented(ui, current, &opts, &p, 88.0) {
                            changed = true;
                        }
                    });
                }
                ui.label(
                    RichText::new("每个 AI 独立选择难度；总蛇数为 玩家 + AI（2~4 条）。")
                        .size(13.0)
                        .color(p.muted),
                );
            });
            ui.add_space(10.0);

            card_frame(&p).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                section_title(ui, &p, "对局参数");
                ui.add_space(6.0);
                let mut preset = if self.settings.board_width == 32 && self.settings.board_height == 24 {
                    0u8
                } else if self.settings.board_width == 24 && self.settings.board_height == 18 {
                    1u8
                } else if self.settings.board_width == 40 && self.settings.board_height == 30 {
                    2u8
                } else {
                    3u8
                };
                ui.horizontal(|ui| {
                    ui.label(RichText::new("棋盘预设").color(p.muted));
                    let opts = [
                        (0u8, "标准 32×24"),
                        (1u8, "紧凑 24×18"),
                        (2u8, "大棋盘 40×30"),
                        (3u8, "自定义"),
                    ];
                    if segmented(ui, &mut preset, &opts, &p, 110.0) && preset != 3 {
                        match preset {
                            0 => {
                                self.settings.board_width = 32;
                                self.settings.board_height = 24;
                            }
                            1 => {
                                self.settings.board_width = 24;
                                self.settings.board_height = 18;
                            }
                            2 => {
                                self.settings.board_width = 40;
                                self.settings.board_height = 30;
                            }
                            _ => {}
                        }
                        changed = true;
                    }
                });
                ui.add_space(4.0);
                ui.columns(2, |cols| {
                    let c0 = &mut cols[0];
                    c0.add(egui::Slider::new(&mut self.settings.board_width, 16..=64).text("棋盘宽（16~64）"));
                    c0.add(egui::Slider::new(&mut self.settings.board_height, 12..=48).text("棋盘高（12~48）"));
                    c0.add(egui::Slider::new(&mut self.settings.food_count, 1..=8).text("普通食物数（1~8）"));
                    let c1 = &mut cols[1];
                    c1.add(egui::Slider::new(&mut self.settings.tick_ms, 20..=2000).step_by(10.0).text("tick 毫秒（20~2000）"));
                    c1.add(egui::Slider::new(&mut self.settings.max_minutes, 1..=120).text("对局上限分钟（1~120）"));
                    c1.checkbox(&mut self.settings.show_grid, "显示棋盘网格");
                });
            });
            ui.add_space(12.0);

            ui.horizontal(|ui| {
                if primary_button(ui, &p, "开始练习", 240.0) {
                    self.start_practice();
                }
                ui.add_space(8.0);
                if secondary_button(ui, &p, "返回首页", 150.0) {
                    self.page = Page::Home;
                    self.setup_msg = None;
                }
            });
            ui.add_space(10.0);
        });

        if changed {
            self.persist_settings();
        }
    }

    // ====================== 对局页面 ======================

    fn ui_game(&mut self, ui: &mut Ui) {
        let p = self.palette;
        let (view, paused, tick_ms, frame, total_ticks, edge_pull_open) =
            match self.session.as_ref() {
                Some(s) => (
                    s.game.public_view(),
                    s.paused,
                    s.game.config.tick_ms,
                    s.game.frame,
                    s.game.max_ticks,
                    s.edge_pull_open,
                ),
                None => {
                    self.page = Page::Home;
                    return;
                }
            };

        // 顶部标题与操作（≤3 个）
        ui.horizontal(|ui| {
            ui.label(RichText::new("离线人机练习").size(24.0).strong().color(p.text));
            ui.add_space(8.0);
            ui.label(
                RichText::new(format!("人机房 · 不计联机战绩 · tick {tick_ms}ms · 帧 {frame}/{total_ticks}"))
                    .size(13.0)
                    .color(p.muted),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if secondary_button(ui, &p, "退出", 84.0) {
                    self.confirm = Some(ConfirmDialog {
                        title: "退出本局？".to_owned(),
                        message: "当前离线练习将中止，且不会保存录像。".to_owned(),
                        confirm_label: "退出到首页".to_owned(),
                        danger: true,
                        action: ConfirmAction::AbortGame,
                    });
                }
                if secondary_button(ui, &p, "重开", 84.0) {
                    self.confirm = Some(ConfirmDialog {
                        title: "重新开始本局？".to_owned(),
                        message: "当前进度将被放弃，按当前设置生成新的随机种子并重新开局。".to_owned(),
                        confirm_label: "重开一局".to_owned(),
                        danger: true,
                        action: ConfirmAction::RestartGame,
                    });
                }
                let pause_label = if paused { "继续" } else { "暂停" };
                if secondary_button(ui, &p, pause_label, 84.0) {
                    if let Some(s) = self.session.as_mut() {
                        s.paused = !s.paused;
                        s.last_update = Instant::now();
                        s.accum_ms = 0.0;
                        s.drag_start = None;
                        s.edge_start = None;
                        s.scroll_accum = Vec2::ZERO;
                    }
                }
            });
        });
        ui.add_space(6.0);
        if let Some(s) = self.session.as_ref() {
            draw_scoreboard(ui, &p, &s.game);
        }
        ui.add_space(6.0);

        // 计算方向键显示状态。
        let pad_enabled = self.settings.control_mode != ControlMode::SwipeOnly;
        let pad_visible = pad_enabled || edge_pull_open;
        let reserved_bottom = if pad_visible { 186.0 } else { 52.0 };
        let board_max_h = (ui.available_height() - reserved_bottom).max(220.0);
        let show_grid = self.settings.show_grid;
        let board = draw_board(ui, &view, show_grid, board_max_h);

        // 暂停遮罩。
        if paused {
            let center = board.rect.center();
            let overlay = egui::Rect::from_center_size(center, Vec2::new(190.0, 64.0));
            ui.painter()
                .rect_filled(overlay, CornerRadius::same(12), Color32::from_black_alpha(170));
            ui.painter().text(
                center,
                Align2::CENTER_CENTER,
                "已暂停",
                FontId::proportional(24.0),
                Color32::WHITE,
            );
        }

        // 棋盘输入：右键拖动（鼠标）；双指/滚轮滑动（触控板）；仅滑动模式从左右边缘呼出方向键。
        let mut queued: Option<Dir> = None;
        let pointer = ui.input(|i| {
            (
                i.pointer.interact_pos(),
                i.pointer.button_down(egui::PointerButton::Secondary),
                i.pointer.button_down(egui::PointerButton::Primary),
                i.pointer.has_pointer(),
                i.smooth_scroll_delta,
            )
        });
        let (interact_pos, secondary_down, primary_down, has_pointer, scroll_delta) = pointer;
        let board_rect = board.rect;
        let threshold = 36.0;

        if let Some(s) = self.session.as_mut() {
            if !s.paused && !s.game.ended {
                // 右键按住拖动。
                if secondary_down
                    && interact_pos.map(|pos| board_rect.contains(pos)).unwrap_or(false)
                {
                    if s.drag_start.is_none() {
                        s.drag_start = interact_pos;
                    }
                } else if s.drag_start.is_some() && !secondary_down {
                    if let (Some(start), Some(end)) = (s.drag_start.take(), interact_pos) {
                        let delta = end - start;
                        if delta.length() >= threshold {
                            queued = vec_to_dir(delta);
                        }
                    }
                } else if !secondary_down {
                    s.drag_start = None;
                }

                // 触控板双指滑动 / 滚轮（指针位于棋盘内）。
                if has_pointer && interact_pos.map(|pos| board_rect.contains(pos)).unwrap_or(false) {
                    s.scroll_accum += scroll_delta;
                    if s.scroll_accum.length() >= 46.0 {
                        queued = vec_to_dir(s.scroll_accum);
                        s.scroll_accum = Vec2::ZERO;
                    }
                }

                // 仅滑动模式：从棋盘左右边缘向内滑动呼出虚拟方向键。
                if self.settings.control_mode == ControlMode::SwipeOnly {
                    if s.edge_start.is_none()
                        && primary_down
                        && interact_pos
                            .map(|pos| {
                                board_rect.contains(pos)
                                    && (pos.x - board_rect.min.x <= 26.0
                                        || board_rect.max.x - pos.x <= 26.0)
                            })
                            .unwrap_or(false)
                    {
                        if let Some(pos) = interact_pos {
                            let is_left = pos.x - board_rect.min.x <= 26.0;
                            s.edge_start = Some((pos, is_left));
                        }
                    }
                    if let Some((start, is_left)) = s.edge_start {
                        if primary_down {
                            if let Some(pos) = interact_pos {
                                let inward = if is_left {
                                    pos.x - start.x
                                } else {
                                    start.x - pos.x
                                };
                                if inward >= 46.0 {
                                    s.edge_pull_open = true;
                                    s.edge_start = None;
                                }
                            }
                        } else {
                            s.edge_start = None;
                        }
                    }
                }
            }
        }
        if let Some(dir) = queued {
            self.queue_human(dir);
        }

        // 底部控制区：方向键 + 操作提示。
        let pad_clicked = if pad_visible {
            ui.horizontal(|ui| {
                let pad_w = 186.0;
                let avail = ui.available_width();
                if !self.settings.left_handed {
                    let spacer = (avail - pad_w).max(0.0);
                    ui.add_space(spacer);
                }
                let result = draw_dpad(ui, &p);
                if self.settings.left_handed {
                    ui.add_space(12.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("方向操作").strong().color(p.text));
                        ui.label(RichText::new("右键拖动棋盘或触控板双指滑动").size(13.0).color(p.muted));
                        ui.label(RichText::new("键盘方向键 / WASD 为可选快捷键").size(13.0).color(p.muted));
                        if self.settings.control_mode == ControlMode::SwipeOnly {
                            ui.label(RichText::new("仅滑动模式：从棋盘左右边缘向内滑动呼出方向键").size(13.0).color(p.muted));
                        }
                    });
                }
                result
            })
            .inner
        } else {
            None
        };
        if pad_visible && !self.settings.left_handed {
            ui.label(
                RichText::new("右键按住拖动棋盘 / 触控板双指滑动 / 虚拟方向键 · 键盘方向键或 WASD 为可选快捷键")
                    .size(13.0)
                    .color(p.muted),
            );
        }
        if !pad_visible {
            ui.label(
                RichText::new("仅滑动模式：在棋盘上右键拖动或触控板双指滑动；从棋盘左/右边缘向内滑动可呼出方向键")
                    .size(13.0)
                    .color(p.muted),
            );
        }
        if let Some(dir) = pad_clicked {
            self.queue_human(dir);
        }
    }

    // ====================== 结算页面 ======================

    fn ui_result(&mut self, ui: &mut Ui) {
        let p = self.palette;
        let Some(res) = self.result.clone() else {
            self.page = Page::Home;
            return;
        };
        ui.label(RichText::new("对局结束 · 离线人机练习（人机房）").size(20.0).color(p.muted));
        ui.add_space(4.0);

        let (title, subtitle, title_color) = match res.outcome {
            Outcome::Win(pid) if pid == 1 => ("你赢了！".to_owned(), "存活至最后或分数最高".to_owned(), p.success),
            Outcome::Win(pid) => {
                let name = res
                    .standings
                    .iter()
                    .find(|r| r.pid == pid)
                    .map(|r| r.name.clone())
                    .unwrap_or_else(|| format!("玩家 {pid}"));
                (format!("{name} 获胜"), "本局由该玩家拿下".to_owned(), p.text)
            }
            Outcome::Draw => ("平局".to_owned(), "无人胜出，按规则判定平局".to_owned(), p.text),
            Outcome::Aborted => ("对局中止".to_owned(), "对局已主动中止".to_owned(), p.muted),
        };
        ui.label(RichText::new(title).size(36.0).strong().color(title_color));
        ui.label(RichText::new(subtitle).size(15.0).color(p.muted));

        let reason_label = match res.reason {
            EndReason::Normal => "存活决出胜负",
            EndReason::TimeUp => "达到对局时间上限，按分数结算",
            EndReason::BoardFull => "棋盘已满",
            EndReason::Aborted => "主动中止",
        };
        ui.label(RichText::new(format!("结束原因：{reason_label}")).size(15.0).color(p.text));
        ui.add_space(6.0);

        let save_text = if !res.auto_save_enabled {
            "自动保存已关闭：本局未写入本地录像库。".to_owned()
        } else if let Some(path) = &res.saved_path {
            format!("录像已保存：{}", path.display())
        } else if let Some(err) = &res.replay_error {
            format!("录像已生成但写入失败：{err}")
        } else {
            "本局未生成录像。".to_owned()
        };
        let save_color = if res.saved_path.is_some() {
            p.success
        } else if res.replay_error.is_some() {
            p.danger
        } else {
            p.muted
        };
        ui.label(RichText::new(save_text).size(13.0).color(save_color));
        ui.label(
            RichText::new(format!(
                "棋盘 {}×{} · tick {}ms · 总帧数 {} · 耗时 {:.1} 秒",
                res.board_w,
                res.board_h,
                res.tick_ms,
                res.total_frames,
                res.elapsed_ms as f64 / 1000.0
            ))
            .size(13.0)
            .color(p.muted),
        );
        ui.add_space(8.0);

        card_frame(&p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            egui::Grid::new("result_standings")
                .num_columns(6)
                .spacing(Vec2::new(18.0, 8.0))
                .striped(true)
                .show(ui, |ui| {
                    ui.label(RichText::new("名次").strong().color(p.muted));
                    ui.label(RichText::new("玩家").strong().color(p.muted));
                    ui.label(RichText::new("类型").strong().color(p.muted));
                    ui.label(RichText::new("难度").strong().color(p.muted));
                    ui.label(RichText::new("分数").strong().color(p.muted));
                    ui.label(RichText::new("状态").strong().color(p.muted));
                    ui.end_row();
                    for (rank, row) in res.standings.iter().enumerate() {
                        ui.label(RichText::new(format!("{}", rank + 1)).color(p.text));
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("●").color(snake_color(row.pid)));
                            ui.label(
                                RichText::new(&row.name)
                                    .strong()
                                    .color(if row.is_human { p.accent } else { p.text }),
                            );
                        });
                        ui.label(RichText::new(&row.kind_label).color(p.text));
                        ui.label(RichText::new(row.difficulty_label).color(p.muted));
                        ui.label(RichText::new(row.score.to_string()).strong().color(p.text));
                        ui.label(
                            RichText::new(if row.alive {
                                "存活".to_owned()
                            } else {
                                format!("{}（已死亡）", row.cause_label)
                            })
                            .color(if row.alive { p.success } else { p.muted }),
                        );
                        ui.end_row();
                    }
                });
        });
        ui.add_space(14.0);

        let mut action: Option<&'static str> = None;
        ui.horizontal(|ui| {
            if primary_button(ui, &p, "再来一局", 190.0) {
                action = Some("again");
            }
            if secondary_button(ui, &p, "查看录像", 150.0)
                && (res.saved_replay.is_some() || res.saved_path.is_some())
            {
                action = Some("replay");
            }
            if secondary_button(ui, &p, "返回首页", 150.0) {
                action = Some("home");
            }
        });
        match action {
            Some("again") => self.start_practice(),
            Some("home") => {
                self.result = None;
                self.page = Page::Home;
            }
            Some("replay") => {
                if let Some(replay) = res.saved_replay.clone() {
                    self.open_replay(replay, res.saved_path.clone());
                } else if let Some(path) = &res.saved_path {
                    match std::fs::read_to_string(path)
                        .map_err(|e| format!("读取录像失败：{e}"))
                        .and_then(|t| {
                            serde_json::from_str::<ReplayFile>(&t)
                                .map_err(|e| format!("录像 JSON 无效：{e}"))
                        }) {
                        Ok(replay) => self.open_replay(replay, Some(path.clone())),
                        Err(e) => {
                            self.page_msg = Some(e);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // ====================== 录像库 ======================

    fn ui_replay_library(&mut self, ui: &mut Ui) {
        let p = self.palette;
        ui.horizontal(|ui| {
            ui.label(RichText::new("录像库").size(28.0).strong().color(p.text));
            ui.add_space(10.0);
            ui.label(
                RichText::new(format!("共 {} 份 · 目录 {}", self.replays.len(), replays_dir().display()))
                    .size(13.0)
                    .color(p.muted),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if secondary_button(ui, &p, "刷新", 90.0) {
                    self.refresh_replays();
                }
            });
        });
        if let Some(msg) = self.page_msg.clone() {
            ui.colored_label(p.danger, msg);
        }
        for err in &self.replay_errors {
            ui.colored_label(p.danger, err);
        }
        ui.add_space(6.0);

        if self.replays.is_empty() {
            card_frame(&p).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new("暂无录像").size(20.0).strong().color(p.text));
                ui.add_space(4.0);
                ui.label(
                    RichText::new("完成一局离线练习后，若“自动保存”与“保存离线练习录像”均已开启，录像会自动出现在这里。")
                        .size(15.0)
                        .color(p.muted),
                );
            });
            return;
        }

        let available_h = ui.available_height().max(200.0);
        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), available_h), Layout::left_to_right(Align::Min), |ui| {
            let total_w = ui.available_width();
            let list_w = (total_w * 0.48).max(300.0);
            ui.allocate_ui_with_layout(Vec2::new(list_w, available_h), Layout::top_down(Align::Min), |ui| {
                ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    let mut clicked: Option<usize> = None;
                    for (idx, entry) in self.replays.iter().enumerate() {
                        let selected = self.replay_selected == Some(idx);
                        let title = format!(
                            "{} · {}",
                            entry.replay.created_at,
                            outcome_text(&entry.replay)
                        );
                        let sub = format!(
                            "{} 名玩家 · {} 帧 · 种子 {:016x}",
                            entry.replay.players.len(),
                            entry.replay.result.total_frames,
                            entry.replay.config.frame_seed
                        );
                        let (bg, stroke) = if selected {
                            (p.card_hover, p.accent)
                        } else {
                            (p.card, p.border)
                        };
                        egui::Frame::new()
                            .fill(bg)
                            .stroke(Stroke::new(1.0_f32, stroke))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(title).strong().color(p.text).size(15.0),
                                        )
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(Stroke::NONE)
                                        .min_size(Vec2::new(ui.available_width(), 30.0)),
                                    )
                                    .clicked()
                                {
                                    clicked = Some(idx);
                                }
                                ui.label(RichText::new(sub).size(12.5).color(p.muted));
                                ui.label(
                                    RichText::new(&entry.file_name).size(11.5).color(p.muted),
                                );
                            });
                        ui.add_space(6.0);
                    }
                    if let Some(idx) = clicked {
                        self.replay_selected = Some(idx);
                        self.page_msg = None;
                    }
                });
            });
            ui.add_space(12.0);
            let detail_w = (total_w - list_w - 12.0).max(280.0);
            ui.allocate_ui_with_layout(Vec2::new(detail_w, available_h), Layout::top_down(Align::Min), |ui| {
                card_frame(&p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let selected = self.replay_selected.and_then(|i| self.replays.get(i)).cloned();
                    match selected {
                        None => {
                            ui.label(RichText::new("选择一份录像查看详情").size(18.0).strong().color(p.text));
                            ui.add_space(4.0);
                            ui.label(RichText::new("点击左侧列表中的录像卡片。").size(14.0).color(p.muted));
                        }
                        Some(entry) => {
                            let file_name = entry.file_name.clone();
                            let entry_path = entry.path.clone();
                            let entry_replay = entry.replay.clone();
                            let r = &entry_replay;
                            ui.label(RichText::new("录像详情").size(20.0).strong().color(p.text));
                            ui.add_space(4.0);
                            ui.label(RichText::new(format!("保存时间：{}", r.created_at)).color(p.muted));
                            ui.label(RichText::new(format!("模式：{}（离线练习/人机房）", r.mode)).color(p.muted));
                            ui.label(RichText::new(format!("应用版本：{} · AI 策略：{}", r.app_version, r.ai_strategy_version)).color(p.muted));
                            ui.label(RichText::new(format!(
                                "配置：{}×{} · tick {}ms · 普通食物 {} · 上限 {} 分钟",
                                r.config.width, r.config.height, r.config.tick_ms, r.config.food_count, r.config.max_minutes
                            )).color(p.muted));
                            let hash_short: String = r.result.frames_sha256.chars().take(16).collect();
                            ui.label(RichText::new(format!(
                                "结果：{} · {} · 总帧 {} · 耗时 {:.1}s",
                                outcome_text(r),
                                end_reason_text(r.result.reason),
                                r.result.total_frames,
                                r.result.elapsed_ms as f64 / 1000.0
                            )).color(p.muted));
                            ui.label(RichText::new(format!("逐帧哈希：{hash_short}…")).size(12.0).color(p.muted));
                            ui.add_space(6.0);
                            ui.label(RichText::new("玩家与分数").strong().color(p.text));
                            let mut names: Vec<_> = r.players.iter().collect();
                            names.sort_by_key(|pl| pl.pid);
                            for pl in names {
                                let score = r
                                    .result
                                    .scores
                                    .iter()
                                    .find(|(pid, _)| *pid == pl.pid)
                                    .map(|(_, s)| *s)
                                    .unwrap_or(0);
                                let alive = r
                                    .result
                                    .alive
                                    .iter()
                                    .find(|(pid, _)| *pid == pl.pid)
                                    .map(|(_, a)| *a)
                                    .unwrap_or(false);
                                let kind = match pl.kind {
                                    PlayerKind::Human => "真人".to_owned(),
                                    PlayerKind::Ai => format!(
                                        "AI·{}",
                                        pl.ai_difficulty.map(|d| d.label()).unwrap_or("?")
                                    ),
                                };
                                ui.label(RichText::new(format!(
                                    "● {}（{}） {} 分 · {}",
                                    pl.name,
                                    kind,
                                    score,
                                    if alive { "存活" } else { "死亡" }
                                )).color(p.text));
                            }
                            ui.add_space(10.0);
                            let mut play_clicked = false;
                            let mut delete_clicked = false;
                            ui.horizontal(|ui| {
                                if primary_button(ui, &p, "校验并回放", 170.0) {
                                    play_clicked = true;
                                }
                                if danger_button(ui, &p, "删除", 100.0) {
                                    delete_clicked = true;
                                }
                            });
                            if play_clicked {
                                let replay = entry_replay.clone();
                                let path = Some(entry_path.clone());
                                self.open_replay(replay, path);
                            }
                            if delete_clicked {
                                if let Some(idx) = self.replay_selected {
                                    self.confirm = Some(ConfirmDialog {
                                        title: "删除录像？".to_owned(),
                                        message: format!("将永久删除录像文件：{file_name}。此操作不可撤销。"),
                                        confirm_label: "永久删除".to_owned(),
                                        danger: true,
                                        action: ConfirmAction::DeleteReplay(idx),
                                    });
                                }
                            }
                        }
                    }
                });
            });
        });
    }

    // ====================== 回放页面 ======================

    fn ui_replay(&mut self, ui: &mut Ui) {
        let p = self.palette;
        if self.replay_player.is_none() {
            self.page = Page::ReplayLibrary;
            return;
        }
        let mut go_back = false;
        let mut toggle_play = false;
        let mut restart = false;
        let mut speed_changed: Option<f32> = None;
        let mut seek_target: Option<u64> = None;
        let mut slider_changed = false;

        {
            let Some(player) = self.replay_player.as_ref() else {
                return;
            };
            let view = player.game.public_view();
            let total = player.replay.result.total_frames;
            let frame = player.frame;
            let playing = player.playing;
            let speed = player.speed;
            let show_grid = self.settings.show_grid;
            let verify_msg = player.verify_msg.clone();
            let error_msg = player.error_msg.clone();

            ui.horizontal(|ui| {
                if secondary_button(ui, &p, "← 返回录像库", 150.0) {
                    go_back = true;
                }
                ui.add_space(8.0);
                ui.label(RichText::new("回放 · 离线练习").size(24.0).strong().color(p.text));
                ui.add_space(8.0);
                ui.label(RichText::new(&verify_msg).size(12.5).color(p.success));
                if let Some(path) = &player.path {
                    if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                        ui.label(RichText::new(format!("文件：{name}")).size(12.0).color(p.muted));
                    }
                }
            });
            if let Some(err) = &error_msg {
                ui.colored_label(p.danger, err);
            }
            ui.label(
                RichText::new(format!(
                    "{} · 帧 {frame}/{total} · {}",
                    outcome_text(&player.replay),
                    end_reason_text(player.replay.result.reason)
                ))
                .size(14.0)
                .color(p.muted),
            );
            ui.add_space(4.0);
            draw_scoreboard(ui, &p, &player.game);
            ui.add_space(4.0);

            let board_max_h = (ui.available_height() - 132.0).max(180.0);
            draw_board(ui, &view, show_grid, board_max_h);

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("进度").color(p.muted));
                let mut sf = player.slider_frame as f64;
                let slider = egui::Slider::new(&mut sf, 0.0..=(total.max(1) as f64))
                    .show_value(false)
                    .clamping(egui::SliderClamping::Always);
                if ui.add_sized([ui.available_width() - 110.0, 26.0], slider).changed() {
                    slider_changed = true;
                    seek_target = Some(sf.round() as u64);
                }
                ui.label(RichText::new(format!("{frame}/{total}")).color(p.text));
            });

            ui.horizontal(|ui| {
                let play_label = if playing { "暂停" } else { "播放" };
                if primary_button(ui, &p, play_label, 140.0) {
                    toggle_play = true;
                }
                if secondary_button(ui, &p, "重播", 110.0) {
                    restart = true;
                }
                ui.add_space(8.0);
                ui.label(RichText::new("倍速").color(p.muted));
                for opt in [0.5f32, 1.0, 2.0, 4.0] {
                    let selected = (speed - opt).abs() < 0.01;
                    let (bg, fg, stroke) = if selected {
                        (p.accent, p.on_accent, p.accent)
                    } else {
                        (p.card, p.text, p.border)
                    };
                    if ui
                        .add(
                            egui::Button::new(RichText::new(format!("{opt}x")).color(fg).strong())
                                .fill(bg)
                                .stroke(Stroke::new(1.0_f32, stroke))
                                .min_size(Vec2::new(62.0, 42.0)),
                        )
                        .clicked()
                        && !selected
                    {
                        speed_changed = Some(opt);
                    }
                }
                ui.add_space(8.0);
                ui.label(RichText::new("回放中可拖动进度条查看任意帧").size(13.0).color(p.muted));
            });
        }

        if go_back {
            self.replay_player = None;
            self.refresh_replays();
            self.page = Page::ReplayLibrary;
            return;
        }
        if toggle_play {
            if let Some(pl) = self.replay_player.as_mut() {
                if pl.frame >= pl.replay.result.total_frames {
                    // 已到结尾，直接从头重播。
                    self.seek_replay(0);
                    if let Some(pl) = self.replay_player.as_mut() {
                        pl.playing = true;
                        pl.last_update = Instant::now();
                        pl.accum_ms = 0.0;
                    }
                } else {
                    pl.playing = !pl.playing;
                    pl.last_update = Instant::now();
                    if pl.playing {
                        pl.accum_ms = 0.0;
                    }
                }
            }
        }
        if restart {
            self.seek_replay(0);
            if let Some(pl) = self.replay_player.as_mut() {
                pl.playing = true;
                pl.last_update = Instant::now();
                pl.accum_ms = 0.0;
            }
        }
        if let Some(sp) = speed_changed {
            if let Some(pl) = self.replay_player.as_mut() {
                pl.speed = sp;
            }
        }
        if slider_changed {
            if let Some(target) = seek_target {
                if let Some(pl) = self.replay_player.as_mut() {
                    pl.slider_frame = target;
                    pl.seek_dirty = true;
                }
            }
        }
        // 仅在指针未按住时真正跳转，避免拖动进度条时每帧重建导致卡顿。
        let pointer_down = ui.input(|i| i.pointer.primary_down());
        let pending_seek = self
            .replay_player
            .as_ref()
            .filter(|pl| pl.seek_dirty)
            .map(|pl| pl.slider_frame);
        if let Some(target) = pending_seek {
            if !pointer_down {
                self.seek_replay(target);
            }
        }
    }

    // ====================== 设置页面 ======================

    fn ui_settings(&mut self, ui: &mut Ui) {
        let p = self.palette;
        ui.horizontal(|ui| {
            ui.label(RichText::new("设置").size(28.0).strong().color(p.text));
            if self.settings_saved_flash {
                ui.add_space(8.0);
                ui.label(RichText::new("已自动保存").size(13.0).color(p.success));
            }
        });
        ui.label(
            RichText::new("设置仅保存在本机，不影响规则、不上传网络。")
                .size(14.0)
                .color(p.muted),
        );
        if let Some(msg) = self.storage_msg.clone() {
            ui.colored_label(p.danger, msg);
        }
        ui.add_space(6.0);

        let mut changed = false;
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            card_frame(&p).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                section_title(ui, &p, "外观与操作");
                ui.add_space(6.0);
                ui.label(RichText::new("主题（默认跟随系统；游戏感主题只改页面装饰，棋盘配色固定）").color(p.muted));
                let theme_opts = [
                    (ThemeKind::DarkMinimal, "极简深色"),
                    (ThemeKind::LightClean, "明亮浅色"),
                    (ThemeKind::System, "跟随系统"),
                    (ThemeKind::Game, "游戏感"),
                ];
                if segmented(ui, &mut self.settings.theme, &theme_opts, &p, 116.0) {
                    changed = true;
                }
                ui.add_space(8.0);
                ui.label(RichText::new("方向操作方式").color(p.muted));
                let ctrl_opts = [
                    (ControlMode::Both, "滑动+方向键"),
                    (ControlMode::SwipeOnly, "仅滑动"),
                    (ControlMode::JoystickOnly, "仅方向键"),
                ];
                if segmented(ui, &mut self.settings.control_mode, &ctrl_opts, &p, 128.0) {
                    changed = true;
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    changed |= ui.checkbox(&mut self.settings.left_handed, "虚拟方向键放左侧（左手模式）").changed();
                    changed |= ui.checkbox(&mut self.settings.keyboard_shortcuts, "启用键盘方向键 / WASD（可选快捷键）").changed();
                });
                ui.label(
                    RichText::new("桌面端：鼠标按住右键在棋盘区域拖动、触控板双指滑动，屏幕虚拟方向键保留；仅滑动模式默认隐藏方向键，可从棋盘左/右边缘向内滑动呼出。")
                        .size(13.0)
                        .color(p.muted),
                );
            });
            ui.add_space(10.0);

            card_frame(&p).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                section_title(ui, &p, "自动保存与录像");
                ui.add_space(4.0);
                changed |= ui
                    .checkbox(&mut self.settings.auto_save, "自动保存对局录像（总开关）")
                    .changed();
                ui.add_enabled_ui(self.settings.auto_save, |ui| {
                    changed |= ui
                        .checkbox(&mut self.settings.save_offline_practice, "保存离线练习录像到本地录像库")
                        .changed();
                    changed |= ui
                        .checkbox(&mut self.settings.save_player_match, "保存玩家联机录像（联机功能后续开放）")
                        .changed();
                    changed |= ui
                        .checkbox(&mut self.settings.save_spectator_view, "保存观众观战录像（联机功能后续开放）")
                        .changed();
                });
                if !self.settings.auto_save {
                    ui.label(RichText::new("总开关已关闭：三个子开关均不生效，不会保存任何录像。").size(13.0).color(p.danger));
                }
                ui.label(
                    RichText::new(format!("录像目录：{}", replays_dir().display()))
                        .size(13.0)
                        .color(p.muted),
                );
            });
            ui.add_space(10.0);

            card_frame(&p).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                section_title(ui, &p, "默认练习参数");
                ui.add_space(4.0);
                ui.columns(2, |cols| {
                    let c0 = &mut cols[0];
                    changed |= c0
                        .add(egui::Slider::new(&mut self.settings.ai_count, 1..=3).text("默认 AI 数量"))
                        .changed();
                    changed |= c0
                        .add(egui::Slider::new(&mut self.settings.board_width, 16..=64).text("默认棋盘宽"))
                        .changed();
                    changed |= c0
                        .add(egui::Slider::new(&mut self.settings.board_height, 12..=48).text("默认棋盘高"))
                        .changed();
                    let c1 = &mut cols[1];
                    changed |= c1
                        .add(egui::Slider::new(&mut self.settings.tick_ms, 20..=2000).step_by(10.0).text("默认 tick 毫秒"))
                        .changed();
                    changed |= c1
                        .add(egui::Slider::new(&mut self.settings.food_count, 1..=8).text("默认普通食物数"))
                        .changed();
                    changed |= c1
                        .add(egui::Slider::new(&mut self.settings.max_minutes, 1..=120).text("默认对局上限分钟"))
                        .changed();
                });
                changed |= ui.checkbox(&mut self.settings.show_grid, "显示棋盘网格").changed();
            });
            ui.add_space(10.0);

            card_frame(&p).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                section_title(ui, &p, "关于与高级");
                ui.add_space(4.0);
                ui.label(RichText::new(format!("snake-ss {APP_VERSION} · 纯 Rust GUI（egui + wgpu）")).size(14.0).color(p.muted));
                ui.label(RichText::new("规则核心 snake-core · AI 策略 snake-ai/1 · 无任何联网行为").size(14.0).color(p.muted));
                ui.label(RichText::new(format!("数据目录：{}", crate::storage::data_dir().display())).size(13.0).color(p.muted));
                ui.label(RichText::new("开源许可证：GPL-3.0 —— 所有衍生作品必须开源。").size(13.0).color(p.muted));
                ui.add_space(8.0);
                if secondary_button(ui, &p, "恢复默认设置…", 180.0) {
                    self.confirm = Some(ConfirmDialog {
                        title: "恢复默认设置？".to_owned(),
                        message: "主题、操作方式、自动保存开关与默认练习参数将全部恢复默认（不会删除录像库）。".to_owned(),
                        confirm_label: "恢复默认".to_owned(),
                        danger: true,
                        action: ConfirmAction::ResetSettings,
                    });
                }
            });
            ui.add_space(14.0);
        });

        if changed {
            self.persist_settings();
        }
    }

    // ====================== 覆盖层与弹窗 ======================

    fn draw_overlays(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        if let Some((msg, _)) = &self.toast {
            egui::Area::new(egui::Id::new("snake_toast"))
                .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -76.0))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(p.panel)
                        .stroke(Stroke::new(1.0_f32, p.accent))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(16, 10))
                        .show(ui, |ui| {
                            ui.label(RichText::new(msg).color(p.text).size(15.0));
                        });
                });
        }
    }

    fn draw_confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.confirm.clone() else {
            return;
        };
        let p = self.palette;
        let mut chosen: Option<ConfirmAction> = None;
        let mut cancel = false;
        egui::Window::new("confirm_dialog")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_min_width(420.0);
                ui.label(RichText::new(&dialog.title).size(20.0).strong().color(p.text));
                ui.add_space(6.0);
                ui.label(RichText::new(&dialog.message).size(15.0).color(p.text));
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if secondary_button(ui, &p, "取消", 130.0) {
                        cancel = true;
                    }
                    ui.add_space(8.0);
                    let clicked = if dialog.danger {
                        danger_button(ui, &p, &dialog.confirm_label, 170.0)
                    } else {
                        primary_button(ui, &p, &dialog.confirm_label, 170.0)
                    };
                    if clicked {
                        chosen = Some(dialog.action.clone());
                    }
                });
            });
        if cancel {
            self.confirm = None;
        }
        if let Some(action) = chosen {
            self.confirm = None;
            self.execute_confirm(action);
        }
    }

    fn draw_system_theme_dialog(&mut self, ctx: &egui::Context) {
        if !self.system_theme_modal {
            return;
        }
        let p = self.palette;
        let mut choose_switch = false;
        let mut choose_keep = false;
        egui::Window::new("system_theme_dialog")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_min_width(430.0);
                ui.label(RichText::new("系统外观已变化").size(20.0).strong().color(p.text));
                ui.add_space(6.0);
                ui.label(
                    RichText::new("检测到系统深浅色主题发生变化，是否立即切换应用主题？").size(15.0).color(p.text),
                );
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if secondary_button(ui, &p, "保持当前", 140.0) {
                        choose_keep = true;
                    }
                    ui.add_space(8.0);
                    if primary_button(ui, &p, "立即切换", 140.0) {
                        choose_switch = true;
                    }
                });
            });
        if choose_switch {
            self.effective_kind = resolve_theme(ThemeKind::System, self.pending_system_dark);
            self.system_theme_modal = false;
        } else if choose_keep {
            // 保持当前具体主题，不再跟随系统。
            self.settings.theme = self.effective_kind;
            self.persist_settings();
            self.system_theme_modal = false;
        }
    }
}

// ====================== 辅助函数 ======================

fn vec_to_dir(v: Vec2) -> Option<Dir> {
    if v.x.abs() < 1.0 && v.y.abs() < 1.0 {
        return None;
    }
    if v.x.abs() >= v.y.abs() {
        Some(if v.x > 0.0 { Dir::Right } else { Dir::Left })
    } else {
        Some(if v.y > 0.0 { Dir::Down } else { Dir::Up })
    }
}

/// 绘制屏幕虚拟方向键（十字布局，每个按钮 ≥48dp）；返回本帧点击的方向。
fn draw_dpad(ui: &mut Ui, p: &Palette) -> Option<Dir> {
    let mut clicked = None;
    let btn_size = Vec2::new(56.0, 48.0);
    let make_btn = |label: &str| {
        egui::Button::new(RichText::new(label).size(20.0).strong().color(p.text))
            .fill(p.card)
            .stroke(Stroke::new(1.0_f32, p.border))
            .min_size(btn_size)
    };
    ui.vertical(|ui| {
        ui.horizontal(|ui| {
            ui.add_space(62.0);
            if ui.add(make_btn("▲")).clicked() {
                clicked = Some(Dir::Up);
            }
        });
        ui.horizontal(|ui| {
            if ui.add(make_btn("◀")).clicked() {
                clicked = Some(Dir::Left);
            }
            if ui.add(make_btn("▼")).clicked() {
                clicked = Some(Dir::Down);
            }
            if ui.add(make_btn("▶")).clicked() {
                clicked = Some(Dir::Right);
            }
        });
    });
    clicked
}

fn outcome_text(r: &ReplayFile) -> String {
    match r.result.outcome {
        Outcome::Win(pid) => {
            let name = r
                .players
                .iter()
                .find(|p| p.pid == pid)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| format!("玩家 {pid}"));
            format!("{name} 获胜")
        }
        Outcome::Draw => "平局".to_owned(),
        Outcome::Aborted => "中止".to_owned(),
    }
}

fn end_reason_text(reason: EndReason) -> &'static str {
    match reason {
        EndReason::Normal => "存活决出胜负",
        EndReason::TimeUp => "时间上限",
        EndReason::BoardFull => "棋盘已满",
        EndReason::Aborted => "主动中止",
    }
}

#[cfg(test)]
mod ui_tests {
    use super::*;

    fn raw_input() -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                Pos2::ZERO,
                Vec2::new(1180.0, 840.0),
            )),
            ..Default::default()
        }
    }

    fn run_frame(app: &mut SnakeApp, ctx: &egui::Context) {
        let _ = ctx.run(raw_input(), |ctx| app.update_ui(ctx));
    }

    /// 无窗口渲染回归：覆盖所有页面、四主题、AI 完整对局、自动保存、回放校验与删除流程。
    #[test]
    fn headless_all_pages_and_replay_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "snake-ss-gui-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        // 测试进程内仅此一个测试使用该环境变量；设置后所有存储读写都指向临时目录。
        unsafe {
            std::env::set_var("SNAKE_SS_DATA_DIR", &dir);
        }
        let ctx = egui::Context::default();
        let mut app = SnakeApp::from_ctx(&ctx);

        // 首页、大厅、设置、离线练习设置。
        run_frame(&mut app, &ctx);
        app.page = Page::Lobby;
        run_frame(&mut app, &ctx);
        app.page = Page::Settings;
        for theme in ThemeKind::ALL {
            app.settings.theme = theme;
            run_frame(&mut app, &ctx);
        }
        app.settings.theme = ThemeKind::System;
        app.page = Page::PracticeSetup;
        run_frame(&mut app, &ctx);

        // 设置小棋盘与短对局，开始离线练习。
        app.settings.board_width = 16;
        app.settings.board_height = 12;
        app.settings.tick_ms = 50;
        app.settings.food_count = 2;
        app.settings.max_minutes = 1;
        app.settings.ai_count = 2;
        app.settings.ai_difficulties[0] = AiDifficulty::Hard;
        app.settings.ai_difficulties[1] = AiDifficulty::Easy;
        app.settings.nickname = "测试玩家".to_owned();
        app.start_practice();
        assert_eq!(app.page, Page::Game, "开局应进入对局页");
        run_frame(&mut app, &ctx);
        run_frame(&mut app, &ctx);

        // 手动推进 AI 对局直到结束（最多 1 分钟 → 1200 tick）。
        {
            let sess = app.session.as_mut().expect("session");
            let mut guard = 0;
            while !sess.game.ended && guard < 20_000 {
                let view = sess.game.public_view();
                for (pid, dir) in snake_ai::choose_all(&view, &sess.ai_difficulties) {
                    let _ = sess.game.queue_input(pid, dir);
                }
                sess.game.step();
                guard += 1;
            }
            assert!(sess.game.ended, "对局应在时间上限内结束");
        }
        app.finish_game();
        assert_eq!(app.page, Page::Result);
        let res = app.result.as_ref().expect("result");
        assert!(res.saved_replay.is_some(), "默认自动保存应生成录像");
        assert!(res.saved_path.is_some(), "默认自动保存应写入本地文件");
        assert_eq!(app.replays.len(), 1);
        run_frame(&mut app, &ctx);

        // 录像库、详情与回放页面。
        app.page = Page::ReplayLibrary;
        app.replay_selected = Some(0);
        run_frame(&mut app, &ctx);
        let (replay, path) = {
            let e = &app.replays[0];
            (e.replay.clone(), Some(e.path.clone()))
        };
        assert!(replay.verify().is_ok(), "保存的录像应通过完整性校验");
        app.open_replay(replay, path);
        assert_eq!(app.page, Page::Replay);
        run_frame(&mut app, &ctx);
        let total = app.replay_player.as_ref().unwrap().replay.result.total_frames;
        app.seek_replay(total);
        assert_eq!(app.replay_player.as_ref().unwrap().frame, total);
        app.seek_replay(0);
        assert_eq!(app.replay_player.as_ref().unwrap().frame, 0);
        run_frame(&mut app, &ctx);

        // 删除录像流程。
        app.execute_confirm(ConfirmAction::DeleteReplay(0));
        assert!(app.replays.is_empty(), "删除后录像库应为空");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
