//! 纯规则校验与文本规范化（无网络、无文件 IO）。
//!
//! 对应方案 §10.2 第 4、9 条与 §11 第 2 条：
//! - PSK：ASCII `0x21..=0x7E`（不含空格）、区分大小写、长度 6~32；
//! - 6 位房间号 / 观战码：ASCII 大小写字母+数字，排除 `0`、`O`、`1`、`I`；
//! - 昵称基础 1~16 字符、房间名 1~24 字符；先裁掉首尾空白，内部不允许任何空白；
//!   允许中文汉字、ASCII 字母数字与可见标点、固定中文标点；禁止 emoji/控制字符/零宽字符；
//! - 基础昵称禁止以 `#`+数字结尾；
//! - 聊天文本：删除控制字符、换行转一个半角空格、裁剪首尾空白，按 Unicode 码点数 ≤200。

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const PSK_MIN_LEN: usize = 6;
pub const PSK_MAX_LEN: usize = 32;
pub const NICKNAME_MAX_CHARS: usize = 16;
pub const ROOM_NAME_MAX_CHARS: usize = 24;
pub const CHAT_MAX_CHARS: usize = 200;
pub const CODE_LEN: usize = 6;

/// 6 位码字符集：大写 A-Z 去掉 `I`、`O`；小写 a-z；数字 2-9；合计 58 个字符。
pub const CODE_ALPHABET: &str =
    "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz23456789";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PskError {
    TooShort,
    TooLong,
    InvalidChar,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum NameError {
    Empty,
    TooLong { max: usize },
    DisallowedChar,
    NicknameHasAutoSuffixShape,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ChatTextError {
    Empty,
    TooLong { max: usize },
}

/// 校验房间口令 PSK。
pub fn validate_psk(psk: &str) -> Result<(), PskError> {
    let len = psk.len();
    if len < PSK_MIN_LEN {
        return Err(PskError::TooShort);
    }
    if len > PSK_MAX_LEN {
        return Err(PskError::TooLong);
    }
    if !psk.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return Err(PskError::InvalidChar);
    }
    Ok(())
}

/// 校验 6 位房间号或观战码（恰好 6 个字节，字符集见 [`CODE_ALPHABET`]）。
pub fn validate_code(code: &str) -> bool {
    code.len() == CODE_LEN && code.bytes().all(|b| CODE_ALPHABET.as_bytes().contains(&b))
}

/// 由调用方提供的随机熵（建议 32 字节 CSPRNG）派生两个互不相同的 6 位码。
/// 同一份熵产生确定结果，便于测试；真实运行时由主机用系统 CSPRNG 提供熵。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodePair {
    pub room_code: String,
    pub spectator_code: String,
}

pub fn generate_code_pair(entropy: &[u8]) -> CodePair {
    let room_code = derive_code("snake-code-room-v1", entropy, 0);
    let mut salt = 1u32;
    let spectator_code = loop {
        let c = derive_code("snake-code-spectator-v1", entropy, salt);
        if c != room_code {
            break c;
        }
        salt = salt.wrapping_add(1);
    };
    CodePair {
        room_code,
        spectator_code,
    }
}

fn derive_code(domain: &str, entropy: &[u8], salt: u32) -> String {
    let mut out = String::with_capacity(CODE_LEN);
    let mut counter = 0u32;
    let alphabet = CODE_ALPHABET.as_bytes();
    let limit = 256 - (256 % alphabet.len()); // 232：拒绝采样，避免取模偏差
    'outer: loop {
        let mut hasher = Sha256::new();
        hasher.update(domain.as_bytes());
        hasher.update(entropy);
        hasher.update(salt.to_le_bytes());
        hasher.update(counter.to_le_bytes());
        let block = hasher.finalize();
        for &b in block.iter() {
            if (b as usize) < limit {
                out.push(alphabet[b as usize % alphabet.len()] as char);
                if out.len() == CODE_LEN {
                    break 'outer;
                }
            }
        }
        counter = counter.wrapping_add(1);
    }
    out
}

/// 允许的固定中文标点（与方案 §10.2 第 9 条完全一致）。
const CN_PUNCT: &[char] = &[
    '。', '，', '！', '？', '；', '：', '、', '‘', '’', '“', '”', '（', '）', '【', '】', '《',
    '》', '—', '…', '·',
];

fn is_cjk(c: char) -> bool {
    // 基本汉字 + 扩展 A，覆盖常用中文姓名与昵称用字。
    matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}')
}

fn is_allowed_name_char(c: char) -> bool {
    if c.is_ascii() {
        // ASCII 可见字符（0x21..=0x7E），不含空格；字母、数字、标点均在此范围。
        (0x21..=0x7E).contains(&(c as u32))
    } else {
        is_cjk(c) || CN_PUNCT.contains(&c)
    }
}

fn validate_name_common(raw: &str, max: usize) -> Result<String, NameError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(NameError::Empty);
    }
    if trimmed.chars().count() > max {
        return Err(NameError::TooLong { max });
    }
    if trimmed.chars().any(|c| c.is_whitespace() || !is_allowed_name_char(c)) {
        return Err(NameError::DisallowedChar);
    }
    Ok(trimmed.to_owned())
}

fn ends_with_hash_digits(s: &str) -> bool {
    let mut digits = 0usize;
    for c in s.chars().rev() {
        if c.is_ascii_digit() {
            digits += 1;
        } else {
            return digits > 0 && c == '#';
        }
    }
    false
}

/// 校验并返回裁剪后的昵称基础部分（1~16 字符，禁止以 `#`+数字结尾）。
pub fn validate_nickname(raw: &str) -> Result<String, NameError> {
    let name = validate_name_common(raw, NICKNAME_MAX_CHARS)?;
    if ends_with_hash_digits(&name) {
        return Err(NameError::NicknameHasAutoSuffixShape);
    }
    Ok(name)
}

/// 校验并返回裁剪后的房间名（1~24 字符）。
pub fn validate_room_name(raw: &str) -> Result<String, NameError> {
    validate_name_common(raw, ROOM_NAME_MAX_CHARS)
}

/// 按方案 v6.0 Q8 A 规范化聊天文本并校验长度（≤200 Unicode 码点）。
pub fn normalize_chat_text(raw: &str) -> Result<String, ChatTextError> {
    // 先把换行统一为一个半角空格（\r\n 只算一个），再移除其余控制字符。
    let unified = raw.replace("\r\n", " ").replace(['\r', '\n'], " ");
    let cleaned: String = unified.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return Err(ChatTextError::Empty);
    }
    if trimmed.chars().count() > CHAT_MAX_CHARS {
        return Err(ChatTextError::TooLong { max: CHAT_MAX_CHARS });
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psk_rules() {
        assert!(validate_psk("123456").is_ok());
        assert!(validate_psk("AbCdEf123!~").is_ok());
        assert_eq!(validate_psk("12345"), Err(PskError::TooShort));
        assert_eq!(validate_psk(&"a".repeat(33)), Err(PskError::TooLong));
        assert_eq!(validate_psk("123 45"), Err(PskError::InvalidChar));
        assert_eq!(validate_psk("12345汉"), Err(PskError::InvalidChar));
        assert_eq!(validate_psk(""), Err(PskError::TooShort));
    }

    #[test]
    fn code_rules_and_generation() {
        assert_eq!(CODE_ALPHABET.len(), 58);
        assert_eq!(CODE_ALPHABET.chars().count(), 58);
        for forbidden in ['0', 'O', '1', 'I'] {
            assert!(!CODE_ALPHABET.contains(forbidden), "字符集不应包含 {forbidden}");
        }
        let pair = generate_code_pair(b"snake-ss-test-entropy");
        assert_eq!(pair.room_code.len(), 6);
        assert_eq!(pair.spectator_code.len(), 6);
        assert!(validate_code(&pair.room_code));
        assert!(validate_code(&pair.spectator_code));
        assert_ne!(pair.room_code, pair.spectator_code);
        // 同一份熵确定复现
        assert_eq!(pair, generate_code_pair(b"snake-ss-test-entropy"));
        // 不同熵不同结果
        assert_ne!(pair, generate_code_pair(b"snake-ss-test-entropy-2"));
        // 非法码
        assert!(!validate_code("ABCDE"));
        assert!(!validate_code("ABCDE0"));
        assert!(!validate_code("ABCDEI"));
        assert!(!validate_code("ABCDE "));
    }

    #[test]
    fn nickname_rules() {
        assert_eq!(validate_nickname("玩家"), Ok("玩家".to_owned()));
        assert_eq!(validate_nickname("  Player_01  "), Ok("Player_01".to_owned()));
        assert_eq!(validate_nickname("玩家#a"), Ok("玩家#a".to_owned()));
        assert_eq!(validate_nickname("玩家#"), Ok("玩家#".to_owned()));
        assert_eq!(
            validate_nickname("玩家#2"),
            Err(NameError::NicknameHasAutoSuffixShape)
        );
        assert!(validate_nickname(&"a".repeat(16)).is_ok());
        assert_eq!(
            validate_nickname(&"a".repeat(17)),
            Err(NameError::TooLong { max: 16 })
        );
        assert_eq!(validate_nickname("   "), Err(NameError::Empty));
        assert_eq!(validate_nickname("玩 家"), Err(NameError::DisallowedChar));
        assert_eq!(validate_nickname("玩　家"), Err(NameError::DisallowedChar));
        assert_eq!(validate_nickname("玩家😀"), Err(NameError::DisallowedChar));
        assert_eq!(validate_nickname("玩家\u{200B}"), Err(NameError::DisallowedChar));
        assert_eq!(validate_nickname("玩家\n"), Ok("玩家".to_owned()));
        assert_eq!(validate_nickname("中文，标点！？"), Ok("中文，标点！？".to_owned()));
        assert_eq!(validate_nickname("零宽\u{FEFF}"), Err(NameError::DisallowedChar));
    }

    #[test]
    fn room_name_rules() {
        assert_eq!(validate_room_name(" 周末房间 "), Ok("周末房间".to_owned()));
        assert_eq!(validate_room_name(&"房".repeat(24)), Ok("房".repeat(24)));
        assert_eq!(
            validate_room_name(&"房".repeat(25)),
            Err(NameError::TooLong { max: 24 })
        );
        assert_eq!(validate_room_name(""), Err(NameError::Empty));
        assert_eq!(validate_room_name("a b"), Err(NameError::DisallowedChar));
        // 房间名允许以 #+数字 结尾（限制只针对基础昵称）
        assert_eq!(validate_room_name("房间#2"), Ok("房间#2".to_owned()));
    }

    #[test]
    fn chat_text_rules() {
        assert_eq!(normalize_chat_text("  你好😀  "), Ok("你好😀".to_owned()));
        assert_eq!(normalize_chat_text("a\r\nb"), Ok("a b".to_owned()));
        assert_eq!(normalize_chat_text("a\rb\nc"), Ok("a b c".to_owned()));
        assert_eq!(normalize_chat_text("a\u{0007}b"), Ok("ab".to_owned()));
        assert_eq!(normalize_chat_text(" \r\n "), Err(ChatTextError::Empty));
        let ok = "😀".repeat(200);
        assert_eq!(normalize_chat_text(&ok), Ok(ok.clone()));
        let too_long = "😀".repeat(201);
        assert_eq!(
            normalize_chat_text(&too_long),
            Err(ChatTextError::TooLong { max: 200 })
        );
        // 换行也算 1 个码点：总长 99 + 1 + 100 = 200 通过
        let with_newline = format!("{}\n{}", "a".repeat(99), "b".repeat(100));
        assert_eq!(
            normalize_chat_text(&with_newline),
            Ok(format!("{} {}", "a".repeat(99), "b".repeat(100)))
        );
        let over = format!("{}\n{}", "a".repeat(100), "b".repeat(100));
        assert_eq!(
            normalize_chat_text(&over),
            Err(ChatTextError::TooLong { max: 200 })
        );
    }
}
