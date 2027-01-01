//! 本地设置与离线练习录像存储（仅本机，不联网）。
//!
//! 默认目录：
//! - Windows：`%APPDATA%\snake-ss`
//! - 其他桌面系统：`$XDG_DATA_HOME/snake-ss` 或 `$HOME/.local/share/snake-ss`
//! - 可用环境变量 `SNAKE_SS_DATA_DIR` 覆盖（便于测试）。

use serde::{Deserialize, Serialize};
use snake_core::{AiDifficulty, ReplayFile};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_NICKNAME: &str = "玩家";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeKind {
    DarkMinimal,
    LightClean,
    #[default]
    System,
    Game,
}

impl ThemeKind {
    pub const ALL: [ThemeKind; 4] = [
        ThemeKind::DarkMinimal,
        ThemeKind::LightClean,
        ThemeKind::System,
        ThemeKind::Game,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            ThemeKind::DarkMinimal => "极简深色",
            ThemeKind::LightClean => "明亮浅色",
            ThemeKind::System => "跟随系统",
            ThemeKind::Game => "游戏感",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlMode {
    #[default]
    Both,
    SwipeOnly,
    JoystickOnly,
}

impl ControlMode {
    pub const ALL: [ControlMode; 3] = [
        ControlMode::Both,
        ControlMode::SwipeOnly,
        ControlMode::JoystickOnly,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            ControlMode::Both => "滑动+方向键",
            ControlMode::SwipeOnly => "仅滑动",
            ControlMode::JoystickOnly => "仅方向键",
        }
    }
}

/// 本地设置；字段缺省时由 `Default` 补齐（向后兼容旧 settings.json）。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub nickname: String,
    pub theme: ThemeKind,
    pub control_mode: ControlMode,
    pub left_handed: bool,
    pub auto_save: bool,
    pub save_player_match: bool,
    pub save_spectator_view: bool,
    pub save_offline_practice: bool,
    pub keyboard_shortcuts: bool,
    pub board_width: u16,
    pub board_height: u16,
    pub tick_ms: u32,
    pub food_count: u8,
    pub max_minutes: u32,
    pub ai_count: u8,
    pub ai_difficulties: [AiDifficulty; 3],
    pub show_grid: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            nickname: DEFAULT_NICKNAME.to_owned(),
            theme: ThemeKind::System,
            control_mode: ControlMode::Both,
            left_handed: false,
            auto_save: true,
            save_player_match: true,
            save_spectator_view: true,
            save_offline_practice: true,
            keyboard_shortcuts: true,
            board_width: 32,
            board_height: 24,
            tick_ms: 100,
            food_count: 3,
            max_minutes: 15,
            ai_count: 1,
            ai_difficulties: [AiDifficulty::Normal; 3],
            show_grid: true,
        }
    }
}

impl Settings {
    /// 是否允许保存离线练习录像：受 `auto_save` 总开关与 `save_offline_practice` 子开关共同控制。
    pub fn should_save_offline(&self) -> bool {
        self.auto_save && self.save_offline_practice
    }
}

/// 昵称校验（方案 §13.1 / §21.1）：1~16 字符；仅中文汉字、ASCII 英文字母/数字、
/// 固定中文标点与 ASCII 可见标点；禁空格、emoji、控制符、零宽字符；基础昵称禁 `#`+数字结尾。
pub fn validate_nickname(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("昵称不能为空");
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() > 16 {
        return Err("昵称最多 16 个字符");
    }
    const CN_PUNCT: &str = "。，！？；：、‘’“”（）【】《》—…·";
    for &c in &chars {
        let ok = c.is_ascii_alphanumeric()
            || ('\u{4E00}'..='\u{9FFF}').contains(&c)
            || CN_PUNCT.contains(c)
            || c.is_ascii_graphic();
        if !ok {
            return Err("昵称仅允许中文、英文字母、数字及常用标点（不含空格/emoji）");
        }
    }
    // 基础昵称禁止以 #+数字结尾（如 玩家#2），避免与自动重名后缀混淆。
    let s: String = chars.iter().collect();
    if let Some(hash_pos) = s.rfind('#') {
        let tail = &s[hash_pos + 1..];
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            return Err("禁止基础昵称以 #+数字 结尾");
        }
    }
    Ok(s)
}

/// 当前 UTC 时间，RFC3339 秒精度字符串。
pub fn utc_now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_rfc3339(secs)
}

pub fn format_rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// 公历日期换算（Howard Hinnant 算法，1970-01-01 起）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// 数据目录（自动创建）。
pub fn data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("SNAKE_SS_DATA_DIR") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    if cfg!(windows) {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("snake-ss");
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            return PathBuf::from(profile)
                .join("AppData")
                .join("Roaming")
                .join("snake-ss");
        }
    } else {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            return PathBuf::from(xdg).join("snake-ss");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("snake-ss");
        }
    }
    PathBuf::from(".snake-ss")
}

pub fn replays_dir() -> PathBuf {
    data_dir().join("replays")
}

fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

/// 读取设置；文件缺失或损坏时回退默认值，并把损坏文件改名为 `.bak` 保留排查。
pub fn load_settings() -> (Settings, Option<String>) {
    let path = settings_path();
    match fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Settings>(&text) {
            Ok(s) => (s, None),
            Err(e) => {
                let _ = fs::rename(&path, data_dir().join("settings.json.bak"));
                (
                    Settings::default(),
                    Some(format!("设置文件无法解析，已恢复默认并备份原文件：{e}")),
                )
            }
        },
        Err(e) if e.kind() == ErrorKind::NotFound => (Settings::default(), None),
        Err(e) => (
            Settings::default(),
            Some(format!("读取设置失败，已使用默认值：{e}")),
        ),
    }
}

pub fn save_settings(settings: &Settings) -> Result<(), String> {
    let dir = data_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建数据目录失败：{e}"))?;
    let text = serde_json::to_string_pretty(settings).map_err(|e| format!("序列化设置失败：{e}"))?;
    fs::write(dir.join("settings.json"), text).map_err(|e| format!("写入设置失败：{e}"))
}

#[derive(Clone, Debug)]
pub struct ReplayEntry {
    pub path: PathBuf,
    pub file_name: String,
    pub replay: ReplayFile,
}

/// 读取录像库（按文件名倒序，最新在前）；损坏文件跳过并返回提示。
pub fn load_replays() -> (Vec<ReplayEntry>, Vec<String>) {
    let dir = replays_dir();
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    let rd = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == ErrorKind::NotFound => return (entries, errors),
        Err(e) => {
            errors.push(format!("读取录像目录失败：{e}"));
            return (entries, errors);
        }
    };
    for item in rd.flatten() {
        let path = item.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        match fs::read_to_string(&path)
            .map_err(|e| format!("读取失败：{e}"))
            .and_then(|t| serde_json::from_str::<ReplayFile>(&t).map_err(|e| format!("JSON 无效：{e}")))
        {
            Ok(replay) => entries.push(ReplayEntry {
                file_name: path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("replay.json")
                    .to_owned(),
                path,
                replay,
            }),
            Err(e) => errors.push(format!(
                "已跳过损坏录像 {}：{e}",
                path.file_name().and_then(|s| s.to_str()).unwrap_or("?")
            )),
        }
    }
    entries.sort_by(|a, b| b.file_name.cmp(&a.file_name));
    (entries, errors)
}

/// 保存离线练习录像到 `replays/`，返回文件路径。
pub fn save_replay(replay: &ReplayFile) -> Result<PathBuf, String> {
    let dir = replays_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建录像目录失败：{e}"))?;
    let now_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = format!("replay-{now_nanos:020}-{:016x}.json", replay.config.frame_seed);
    let path = dir.join(name);
    let text = serde_json::to_string_pretty(replay).map_err(|e| format!("序列化录像失败：{e}"))?;
    fs::write(&path, text).map_err(|e| format!("写入录像失败：{e}"))?;
    Ok(path)
}

pub fn delete_replay(path: &Path) -> Result<(), String> {
    fs::remove_file(path).map_err(|e| format!("删除录像失败：{e}"))
}

/// 测试专用：把数据目录指向临时目录（仅 storage 单测使用）。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nickname_rules() {
        assert_eq!(validate_nickname(" 玩家 ").unwrap(), "玩家");
        assert_eq!(validate_nickname("Snake_1").unwrap(), "Snake_1");
        assert!(validate_nickname("").is_err());
        assert!(validate_nickname("有 空格").is_err());
        assert!(validate_nickname("玩家#2").is_err());
        assert!(validate_nickname("玩家#a").is_ok());
        assert!(validate_nickname(&"a".repeat(17)).is_err());
        assert!(validate_nickname("玩家😀").is_err());
    }

    #[test]
    fn rfc3339_known_epochs() {
        assert_eq!(format_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_rfc3339(951_782_400), "2000-02-29T00:00:00Z");
    }
}
