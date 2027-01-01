//! 四套界面主题（极简深色 / 明亮浅色 / 跟随系统 / 游戏感）与固定高对比棋盘配色。
//!
//! 方案 §13.1 v6.4 Q21：游戏感主题只改变页面背景/卡片/边框/按钮等装饰；
//! 棋盘背景、网格线、蛇、食物、障碍在所有主题下共用同一套固定高对比配色。

use crate::storage::ThemeKind;
use egui::Color32;

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub is_dark: bool,
    pub bg: Color32,
    pub panel: Color32,
    pub card: Color32,
    pub card_hover: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub border: Color32,
    pub danger: Color32,
    pub success: Color32,
    pub nav_bg: Color32,
    pub header_bg: Color32,
}

pub fn resolve_theme(kind: ThemeKind, system_dark: bool) -> ThemeKind {
    match kind {
        ThemeKind::System => {
            if system_dark {
                ThemeKind::DarkMinimal
            } else {
                ThemeKind::LightClean
            }
        }
        other => other,
    }
}

pub fn palette_for(kind: ThemeKind) -> Palette {
    match kind {
        ThemeKind::DarkMinimal | ThemeKind::System => Palette {
            is_dark: true,
            bg: Color32::from_rgb(15, 17, 22),
            panel: Color32::from_rgb(23, 26, 34),
            card: Color32::from_rgb(31, 36, 47),
            card_hover: Color32::from_rgb(40, 47, 61),
            text: Color32::from_rgb(240, 243, 248),
            muted: Color32::from_rgb(154, 164, 178),
            accent: Color32::from_rgb(79, 140, 255),
            on_accent: Color32::from_rgb(255, 255, 255),
            border: Color32::from_rgb(51, 60, 78),
            danger: Color32::from_rgb(255, 107, 107),
            success: Color32::from_rgb(74, 222, 128),
            nav_bg: Color32::from_rgb(20, 23, 30),
            header_bg: Color32::from_rgb(20, 23, 30),
        },
        ThemeKind::LightClean => Palette {
            is_dark: false,
            bg: Color32::from_rgb(244, 246, 250),
            panel: Color32::from_rgb(255, 255, 255),
            card: Color32::from_rgb(255, 255, 255),
            card_hover: Color32::from_rgb(238, 243, 252),
            text: Color32::from_rgb(25, 33, 46),
            muted: Color32::from_rgb(95, 107, 122),
            accent: Color32::from_rgb(37, 99, 235),
            on_accent: Color32::from_rgb(255, 255, 255),
            border: Color32::from_rgb(213, 221, 232),
            danger: Color32::from_rgb(220, 38, 38),
            success: Color32::from_rgb(22, 163, 74),
            nav_bg: Color32::from_rgb(255, 255, 255),
            header_bg: Color32::from_rgb(255, 255, 255),
        },
        ThemeKind::Game => Palette {
            is_dark: true,
            bg: Color32::from_rgb(10, 12, 26),
            panel: Color32::from_rgb(20, 23, 48),
            card: Color32::from_rgb(29, 33, 72),
            card_hover: Color32::from_rgb(42, 48, 98),
            text: Color32::from_rgb(240, 243, 255),
            muted: Color32::from_rgb(168, 176, 214),
            accent: Color32::from_rgb(139, 92, 246),
            on_accent: Color32::from_rgb(255, 255, 255),
            border: Color32::from_rgb(70, 80, 140),
            danger: Color32::from_rgb(255, 110, 130),
            success: Color32::from_rgb(56, 210, 122),
            nav_bg: Color32::from_rgb(16, 19, 42),
            header_bg: Color32::from_rgb(16, 19, 42),
        },
    }
}

/// 将主题套用到 egui 全局视觉样式。
pub fn apply_egui_style(ctx: &egui::Context, p: &Palette) {
    let mut visuals = if p.is_dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.panel_fill = p.bg;
    visuals.window_fill = p.panel;
    visuals.window_stroke = egui::Stroke::new(1.0_f32, p.border);
    visuals.override_text_color = Some(p.text);
    visuals.selection.bg_fill = p.accent;
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, p.on_accent);
    visuals.widgets.noninteractive.bg_fill = p.card;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, p.border);
    visuals.widgets.inactive.bg_fill = p.card;
    visuals.widgets.inactive.weak_bg_fill = p.card;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, p.border);
    visuals.widgets.hovered.bg_fill = p.card_hover;
    visuals.widgets.hovered.weak_bg_fill = p.card_hover;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, p.accent);
    visuals.widgets.active.bg_fill = p.accent;
    visuals.widgets.active.weak_bg_fill = p.accent;
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, p.accent);
    visuals.extreme_bg_color = if p.is_dark {
        Color32::from_rgb(12, 14, 19)
    } else {
        Color32::from_rgb(236, 240, 246)
    };
    ctx.set_visuals(visuals);
}

// ===== 棋盘固定高对比配色（所有主题一致，游戏感主题不得覆盖） =====
pub const BOARD_BG: Color32 = Color32::from_rgb(12, 17, 23);
pub const BOARD_GRID: Color32 = Color32::from_rgb(30, 42, 55);
pub const BOARD_BORDER: Color32 = Color32::from_rgb(104, 124, 146);
pub const FOOD_ORDINARY: Color32 = Color32::from_rgb(255, 77, 79);
pub const FOOD_CORPSE: Color32 = Color32::from_rgb(197, 108, 240);
pub const OBSTACLE_FIXED: Color32 = Color32::from_rgb(124, 132, 146);
pub const OBSTACLE_DYING: Color32 = Color32::from_rgb(255, 169, 64);

/// 按 pid 固定分配高对比蛇身颜色（玩家 1 为亮绿）。
pub fn snake_color(pid: u8) -> Color32 {
    match pid {
        1 => Color32::from_rgb(56, 210, 122),
        2 => Color32::from_rgb(255, 176, 32),
        3 => Color32::from_rgb(77, 163, 255),
        4 => Color32::from_rgb(255, 92, 122),
        5 => Color32::from_rgb(45, 212, 191),
        6 => Color32::from_rgb(244, 114, 182),
        7 => Color32::from_rgb(192, 132, 252),
        _ => Color32::from_rgb(163, 230, 53),
    }
}

/// 蛇头高亮色（在蛇身色基础上提亮）。
pub fn snake_head_color(pid: u8) -> Color32 {
    let c = snake_color(pid);
    Color32::from_rgb(
        c.r().saturating_add(45),
        c.g().saturating_add(45),
        c.b().saturating_add(45),
    )
}
