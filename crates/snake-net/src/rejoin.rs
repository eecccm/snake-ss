//! 重连令牌账本（`rejoin_token`，纯离线、无网络 IO）。
//!
//! 对应方案 v4.7 Q5 A / v4.8 Q3 A / v4.9 Q3 C / v5.0 Q3 A、Q5 A / v5.8 Q1、Q2 / v6.3 Q11：
//! - 主机为每名玩家（以及观众）签发不透明随机令牌 `rj1:<64 位小写 hex>`（32 字节系统 CSPRNG）；
//! - 令牌绑定席位（`Player{pid}` / `Spectator{sid}`）与设备稳定标识 `device_id`，仅同一设备可用；
//! - 同一席位重新签发会立即作废旧令牌；房主强制释放/主动退出/被踢/房间销毁由调用方
//!   `revoke` / 丢弃账本作废；玩家网络掉线重连成功不消耗令牌，仍可继续用于后续重连；
//! - 令牌本身不是自包含签名，而是房主内存账本中的高熵凭据；校验失败按新成员处理
//!   （由会话层决定是否受隐藏房票据或系列赛锁定限制）。

use crate::Role;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

/// 生成的 `rejoin_token` 前缀与随机字节数。
pub const REJOIN_TOKEN_PREFIX: &str = "rj1:";
pub const REJOIN_TOKEN_BYTES: usize = 32;
const REJOIN_TOKEN_HEX_LEN: usize = REJOIN_TOKEN_BYTES * 2;

/// 重连令牌指向的席位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum RejoinSeat {
    Player { pid: u8 },
    Spectator { sid: u32 },
}

impl RejoinSeat {
    pub const fn role(self) -> Role {
        match self {
            RejoinSeat::Player { .. } => Role::Player,
            RejoinSeat::Spectator { .. } => Role::Spectator,
        }
    }
}

/// 账本中的一条令牌记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejoinEntry {
    pub seat: RejoinSeat,
    pub device_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejoinError {
    Rng,
}

impl fmt::Display for RejoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RejoinError::Rng => f.write_str("系统随机数生成失败"),
        }
    }
}

impl std::error::Error for RejoinError {}

/// 主机侧重连令牌账本。
#[derive(Debug, Default)]
pub struct RejoinBook {
    by_token: HashMap<String, RejoinEntry>,
    by_seat: HashMap<RejoinSeat, String>,
}

impl RejoinBook {
    pub fn new() -> Self {
        Self::default()
    }

    /// 为席位签发新令牌；同一席位旧令牌立即失效。
    pub fn issue(
        &mut self,
        seat: RejoinSeat,
        device_id: impl Into<String>,
    ) -> Result<String, RejoinError> {
        let device_id = device_id.into();
        let token = loop {
            let mut raw = [0u8; REJOIN_TOKEN_BYTES];
            getrandom::fill(&mut raw).map_err(|_| RejoinError::Rng)?;
            let candidate = encode_token(&raw);
            if !self.by_token.contains_key(&candidate) {
                break candidate;
            }
        };
        if let Some(old) = self.by_seat.insert(seat, token.clone()) {
            self.by_token.remove(&old);
        }
        self.by_token
            .insert(token.clone(), RejoinEntry { seat, device_id });
        Ok(token)
    }

    /// 校验令牌与设备；仅当令牌存在且 `device_id` 一致时返回对应席位。
    pub fn resolve(&self, token: &str, device_id: &str) -> Option<RejoinSeat> {
        let entry = self.by_token.get(token)?;
        (entry.device_id == device_id).then_some(entry.seat)
    }

    pub fn entry(&self, token: &str) -> Option<&RejoinEntry> {
        self.by_token.get(token)
    }

    /// 当前席位对应的有效令牌（若已签发且未作废）。
    pub fn token_for(&self, seat: RejoinSeat) -> Option<&str> {
        self.by_seat.get(&seat).map(String::as_str)
    }

    /// 作废席位当前令牌；返回是否确实存在并移除。
    pub fn revoke(&mut self, seat: RejoinSeat) -> bool {
        let Some(token) = self.by_seat.remove(&seat) else {
            return false;
        };
        self.by_token.remove(&token);
        true
    }

    /// 按令牌作废（例如会话层发现令牌指向的席位已不存在）。
    pub fn revoke_token(&mut self, token: &str) -> bool {
        let Some(entry) = self.by_token.remove(token) else {
            return false;
        };
        if self.by_seat.get(&entry.seat).map(String::as_str) == Some(token) {
            self.by_seat.remove(&entry.seat);
        }
        true
    }

    pub fn len(&self) -> usize {
        self.by_token.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_token.is_empty()
    }
}

/// 检查令牌字符串形状：`rj1:` + 64 位小写 hex（不检查账本中是否存在）。
pub fn rejoin_token_format_ok(token: &str) -> bool {
    let Some(hex) = token.strip_prefix(REJOIN_TOKEN_PREFIX) else {
        return false;
    };
    hex.len() == REJOIN_TOKEN_HEX_LEN
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn encode_token(raw: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(REJOIN_TOKEN_PREFIX.len() + raw.len() * 2);
    out.push_str(REJOIN_TOKEN_PREFIX);
    for &b in raw {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICE: &str = "device-aaaa";
    const OTHER: &str = "device-bbbb";

    #[test]
    fn issued_token_is_bound_to_seat_and_device() {
        let mut book = RejoinBook::new();
        let token = book.issue(RejoinSeat::Player { pid: 2 }, DEVICE).unwrap();
        assert!(rejoin_token_format_ok(&token));
        assert_eq!(token.len(), 4 + 64);
        assert_eq!(book.len(), 1);
        assert_eq!(
            book.resolve(&token, DEVICE),
            Some(RejoinSeat::Player { pid: 2 })
        );
        assert_eq!(book.resolve(&token, OTHER), None);
        assert_eq!(book.resolve("rj1:deadbeef", DEVICE), None);
        assert_eq!(
            book.token_for(RejoinSeat::Player { pid: 2 }),
            Some(token.as_str())
        );
        assert!(book.entry(&token).unwrap().device_id == DEVICE);
    }

    #[test]
    fn reissue_for_same_seat_revokes_old_token() {
        let mut book = RejoinBook::new();
        let old = book.issue(RejoinSeat::Player { pid: 2 }, DEVICE).unwrap();
        let new = book.issue(RejoinSeat::Player { pid: 2 }, OTHER).unwrap();
        assert_ne!(old, new);
        assert_eq!(book.len(), 1);
        assert_eq!(book.resolve(&old, DEVICE), None);
        assert_eq!(
            book.resolve(&new, OTHER),
            Some(RejoinSeat::Player { pid: 2 })
        );
        assert_eq!(
            book.token_for(RejoinSeat::Player { pid: 2 }),
            Some(new.as_str())
        );
    }

    #[test]
    fn revoke_removes_seat_and_token_independently() {
        let mut book = RejoinBook::new();
        let a = book.issue(RejoinSeat::Player { pid: 2 }, DEVICE).unwrap();
        let b = book
            .issue(RejoinSeat::Spectator { sid: 1 }, DEVICE)
            .unwrap();
        assert_eq!(book.len(), 2);

        assert!(book.revoke(RejoinSeat::Player { pid: 2 }));
        assert!(!book.revoke(RejoinSeat::Player { pid: 2 }));
        assert_eq!(book.resolve(&a, DEVICE), None);
        assert_eq!(
            book.resolve(&b, DEVICE),
            Some(RejoinSeat::Spectator { sid: 1 })
        );

        assert!(book.revoke_token(&b));
        assert!(!book.revoke_token(&b));
        assert!(book.is_empty());
        assert_eq!(book.token_for(RejoinSeat::Spectator { sid: 1 }), None);
    }

    #[test]
    fn seats_are_independent_and_serialize_with_role_tag() {
        let mut book = RejoinBook::new();
        let p2 = book.issue(RejoinSeat::Player { pid: 2 }, DEVICE).unwrap();
        let p3 = book.issue(RejoinSeat::Player { pid: 3 }, DEVICE).unwrap();
        assert_ne!(p2, p3);
        assert_eq!(book.len(), 2);
        assert_eq!(
            book.resolve(&p3, DEVICE),
            Some(RejoinSeat::Player { pid: 3 })
        );

        let player = serde_json::to_value(RejoinSeat::Player { pid: 2 }).unwrap();
        assert_eq!(player, serde_json::json!({"role": "player", "pid": 2}));
        let spectator = serde_json::to_value(RejoinSeat::Spectator { sid: 4 }).unwrap();
        assert_eq!(
            spectator,
            serde_json::json!({"role": "spectator", "sid": 4})
        );
        assert_eq!(RejoinSeat::Player { pid: 2 }.role(), Role::Player);
        assert_eq!(RejoinSeat::Spectator { sid: 4 }.role(), Role::Spectator);
    }
}
