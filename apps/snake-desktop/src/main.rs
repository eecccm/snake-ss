//! 桌面统一入口：启动 snake-ss 纯 Rust 原生 GUI（egui + wgpu）。
fn main() {
    if let Err(e) = snake_gui::entry::run() {
        eprintln!("snake-ss 启动失败：{e}");
        std::process::exit(1);
    }
}
