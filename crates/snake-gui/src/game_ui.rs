//! 棋盘自绘（egui Painter），所有页面（对局 / 回放）与主题共用固定高对比配色。

use crate::theme::{
    snake_color, snake_head_color, BOARD_BG, BOARD_BORDER, BOARD_GRID, FOOD_CORPSE, FOOD_ORDINARY,
    OBSTACLE_DYING, OBSTACLE_FIXED,
};
use egui::{Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use snake_core::{Dir, GameView, Point};

pub struct BoardWidget {
    pub rect: Rect,
    pub response: egui::Response,
}

/// 按可用空间等比绘制棋盘并返回棋盘矩形与交互响应。
pub fn draw_board(ui: &mut Ui, view: &GameView, show_grid: bool, max_height: f32) -> BoardWidget {
    let w = view.width.max(1) as f32;
    let h = view.height.max(1) as f32;
    let avail_w = ui.available_width().max(160.0);
    let avail_h = max_height.max(120.0);

    let mut bw = avail_w;
    let mut bh = bw * h / w;
    if bh > avail_h {
        bh = avail_h;
        bw = bh * w / h;
    }

    let (slot, _) = ui.allocate_exact_size(Vec2::new(avail_w, bh), Sense::hover());
    let rect = Rect::from_center_size(slot.center(), Vec2::new(bw, bh));
    let response = ui.interact(rect, ui.id().with("snake_board"), Sense::click_and_drag());
    let painter = ui.painter();

    // 外边框用两层填充绘制，避免依赖不同版本 Stroke 枚举差异。
    painter.rect_filled(rect, CornerRadius::same(8), BOARD_BORDER);
    let inner = rect.shrink(2.0);
    painter.rect_filled(inner, CornerRadius::same(6), BOARD_BG);

    let cw = inner.width() / w;
    let ch = inner.height() / h;

    if show_grid && cw >= 5.0 && ch >= 5.0 {
        let stroke = Stroke::new(1.0_f32, BOARD_GRID);
        for x in 1..view.width {
            let px = inner.min.x + x as f32 * cw;
            painter.line_segment(
                [Pos2::new(px, inner.min.y), Pos2::new(px, inner.max.y)],
                stroke,
            );
        }
        for y in 1..view.height {
            let py = inner.min.y + y as f32 * ch;
            painter.line_segment(
                [Pos2::new(inner.min.x, py), Pos2::new(inner.max.x, py)],
                stroke,
            );
        }
    }

    let cell_rect = |p: Point| -> Rect {
        Rect::from_min_size(
            Pos2::new(inner.min.x + p.x as f32 * cw, inner.min.y + p.y as f32 * ch),
            Vec2::new(cw, ch),
        )
    };
    let unit = cw.min(ch);
    let pad = (unit * 0.08).clamp(0.8, 2.5);

    // 下一 tick 将生效的尸体障碍（半透明琥珀色提示，下 tick 实心灰色）。
    for p in &view.dying_obstacles {
        let r = cell_rect(*p).shrink(pad);
        painter.rect_filled(r, CornerRadius::same(3), Color32::from_rgba_unmultiplied(255, 169, 64, 130));
        let mid = r.center();
        let dot = (unit * 0.12).max(1.5);
        painter.circle_filled(mid, dot, OBSTACLE_DYING);
    }
    // 固定障碍。
    for p in &view.obstacles {
        let r = cell_rect(*p).shrink(pad);
        painter.rect_filled(r, CornerRadius::same(3), OBSTACLE_FIXED);
    }
    // 普通食物（红色实心圆）。
    for p in &view.ordinary_foods {
        let c = cell_rect(*p).center();
        painter.circle_filled(c, unit * 0.32, FOOD_ORDINARY);
        painter.circle_filled(c, unit * 0.10, Color32::from_rgb(255, 220, 180));
    }
    // 尸体食物（紫色圆环，提示只加分不增长）。
    for p in &view.corpse_foods {
        let c = cell_rect(*p).center();
        painter.circle_filled(c, unit * 0.34, FOOD_CORPSE);
        painter.circle_filled(c, unit * 0.16, BOARD_BG);
    }

    // 先画蛇身（不含头），再画所有蛇头，保证蛇头在最上层。
    for s in &view.snakes {
        if !s.alive || s.body.is_empty() {
            continue;
        }
        let body_color = snake_color(s.pid);
        for (i, p) in s.body.iter().enumerate().skip(1) {
            let tail_ratio = i as f32 / s.body.len() as f32;
            let shrink = pad + tail_ratio * unit * 0.05;
            let r = cell_rect(*p).shrink(shrink);
            painter.rect_filled(r, CornerRadius::same(3), body_color);
        }
    }
    for s in &view.snakes {
        if !s.alive || s.body.is_empty() {
            continue;
        }
        let head = s.body[0];
        let r = cell_rect(head).shrink((pad * 0.5).max(0.5));
        let color = snake_head_color(s.pid);
        painter.rect_filled(r, CornerRadius::same(4), color);
        // 眼睛：沿运动方向两侧的两个深色小点，便于辨认蛇头朝向。
        let c = r.center();
        let eye_r = (unit * 0.075).max(1.0);
        let (fx, fy) = (s.dir.dx() as f32, s.dir.dy() as f32);
        let (sx, sy) = (-fy, fx); // 垂直于方向
        let forward = unit * 0.16;
        let side = unit * 0.18;
        let e1 = Pos2::new(c.x + fx * forward + sx * side, c.y + fy * forward + sy * side);
        let e2 = Pos2::new(c.x + fx * forward - sx * side, c.y + fy * forward - sy * side);
        painter.circle_filled(e1, eye_r, BOARD_BG);
        painter.circle_filled(e2, eye_r, BOARD_BG);
    }

    BoardWidget { rect, response }
}

/// 死亡原因中文显示。
pub fn death_cause_label(cause: Option<snake_core::DeathCause>) -> &'static str {
    use snake_core::DeathCause::*;
    match cause {
        None => "存活",
        Some(Wall) => "撞墙",
        Some(SelfCollision) => "撞自身",
        Some(Body) => "撞其他蛇身体",
        Some(HeadOn) => "蛇头对撞",
        Some(Obstacle) => "撞障碍",
        Some(CorpseObstacle) => "撞尸体障碍",
    }
}

pub fn dir_label(d: Dir) -> &'static str {
    match d {
        Dir::Up => "上",
        Dir::Right => "右",
        Dir::Down => "下",
        Dir::Left => "左",
    }
}
