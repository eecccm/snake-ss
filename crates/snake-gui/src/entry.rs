//! 统一入口定义：Windows / macOS / Linux 正式版共用同一可执行 `snake` 与同一首页。

use crate::app::SnakeApp;

pub const APP_TITLE: &str = "snake-ss";

/// 启动桌面 GUI（egui + wgpu）。
pub fn run() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 840.0])
            .with_min_inner_size([940.0, 680.0])
            .with_title(APP_TITLE),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        APP_TITLE,
        options,
        Box::new(|cc| Ok(Box::new(SnakeApp::new(cc)))),
    )
}
