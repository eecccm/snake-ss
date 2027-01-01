//! snake-ss 桌面 GUI（egui + wgpu 自绘）。
//!
//! - `entry`：四端统一入口（桌面端二进制 `snake` 由此启动）。
//! - `app`：页面与状态（首页 / 大厅占位 / 离线练习设置 / 对局 / 结算 / 录像库 / 回放 / 设置）。
//! - `storage`：本地设置与离线练习录像（`%APPDATA%\snake-ss`）。
//! - `theme`：四主题与固定高对比棋盘配色。
//! - `game_ui`：棋盘自绘。

pub mod app;
pub mod entry;
pub mod game_ui;
pub mod storage;
pub mod theme;

pub use app::SnakeApp;
