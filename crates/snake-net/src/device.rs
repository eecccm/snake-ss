//! 设备身份基础：`device_id` 计算、PoP / 跨套件绑定签名载荷、TOFU 映射。
//!
//! 这里只负责“确定性字节拼接与哈希”和映射规则，不包含签名算法实现本身；
//! Ed25519 / SM2 的签名与验签将在后续迭代接入成熟库（RustCrypto / 审计过的实现）。

use crate::{Role, SigAlgo};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

pub const DEVICE_ID_DOMAIN: &[u8] = b"snake-device-v1";
pub const POP_DOMAIN: &[u8] = b"snake-pop-v1";
pub const BIND_DOMAIN: &[u8] = b"snake-bind-v1";

/// `device_id = SHA-256("snake-device-v1" ‖ len(ed25519_pub) ‖ ed25519_pub ‖ len(sm2_pub) ‖ sm2_pub)`
/// 返回小写十六进制（64 个字符）。两个长度前缀均为 4 字节大端。
pub fn device_id_hex(ed25519_pub: &[u8], sm2_pub: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(DEVICE_ID_DOMAIN);
    hasher.update((ed25519_pub.len() as u32).to_be_bytes());
    hasher.update(ed25519_pub);
    hasher.update((sm2_pub.len() as u32).to_be_bytes());
    hasher.update(sm2_pub);
    hex_lower(&hasher.finalize())
}

/// PoP 签名原文：`snake-pop-v1 ‖ nonce(32B 原始字节) ‖ role`。
/// `auth_challenge.nonce` 在协议中以 32 字节十六进制字符串传输，验签前先解码回原始 32 字节。
pub fn pop_payload(nonce: &[u8; 32], role: Role) -> Vec<u8> {
    let mut out = Vec::with_capacity(POP_DOMAIN.len() + 32 + 8);
    out.extend_from_slice(POP_DOMAIN);
    out.extend_from_slice(nonce);
    out.extend_from_slice(role.as_str().as_bytes());
    out
}

/// 跨套件绑定签名原文：`snake-bind-v1 ‖ device_id(小写 hex ASCII) ‖ ed25519_pub ‖ sm2_pub`。
/// Ed25519 与 SM2 两把私钥都需对同一原文签名，作为 `hello.binding_proof` 提交。
pub fn bind_payload(device_id_hex: &str, ed25519_pub: &[u8], sm2_pub: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(
        BIND_DOMAIN.len() + device_id_hex.len() + ed25519_pub.len() + sm2_pub.len(),
    );
    out.extend_from_slice(BIND_DOMAIN);
    out.extend_from_slice(device_id_hex.as_bytes());
    out.extend_from_slice(ed25519_pub);
    out.extend_from_slice(sm2_pub);
    out
}

/// 公钥指纹（用于日志/录像 `pubkey_fp`，不暴露完整 `device_id`）：SHA-256 前 16 字节小写 hex。
pub fn pubkey_fingerprint(algo: SigAlgo, pubkey: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(algo.as_str().as_bytes());
    hasher.update(pubkey);
    let digest = hasher.finalize();
    hex_lower(&digest[..16])
}

/// TOFU（首次信任）映射违规类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TofuError {
    /// 同一个当前套件公钥被声明为不同的 device_id。
    DeviceBindingMismatch,
    /// 同一个 device_id 换了当前套件公钥，需要两把私钥的交叉签名 `binding_proof`。
    BindingProofRequired,
}

/// TOFU 映射：`公钥指纹 ↔ device_id`。
/// 同一设备完成双私钥交叉签名后，两套套件公钥都记入该设备的可信公钥集合，
/// 之后在 Ed25519 与 SM2 房间之间切换无需重复提交 `binding_proof`。
#[derive(Debug, Default, Clone)]
pub struct TofuBook {
    by_pubkey: HashMap<String, String>,
    by_device: HashMap<String, HashSet<String>>,
}

impl TofuBook {
    pub fn new() -> Self {
        Self::default()
    }

    /// 首次见到某公钥：建立 公钥指纹 → device_id 与 device_id → 公钥指纹集合。
    /// 已存在相同映射时直接通过；冲突时返回对应错误。
    pub fn check_or_bind(
        &mut self,
        algo: SigAlgo,
        pubkey: &[u8],
        device_id_hex: &str,
    ) -> Result<(), TofuError> {
        let fp = pubkey_fingerprint(algo, pubkey);
        if let Some(existing_device) = self.by_pubkey.get(&fp) {
            if existing_device != device_id_hex {
                return Err(TofuError::DeviceBindingMismatch);
            }
        }
        if let Some(known_fps) = self.by_device.get(device_id_hex) {
            if !known_fps.is_empty() && !known_fps.contains(&fp) {
                return Err(TofuError::BindingProofRequired);
            }
        }
        self.by_pubkey.insert(fp.clone(), device_id_hex.to_owned());
        self.by_device
            .entry(device_id_hex.to_owned())
            .or_default()
            .insert(fp);
        Ok(())
    }

    /// 调用方已验签通过 ed25519 与 sm2 两把私钥对 `bind_payload` 的签名后，把新套件公钥加入该设备可信集合。
    pub fn bind_cross_signed(
        &mut self,
        new_algo: SigAlgo,
        new_pubkey: &[u8],
        device_id_hex: &str,
    ) {
        let fp = pubkey_fingerprint(new_algo, new_pubkey);
        // 该公钥若曾错误绑定到其他设备，交由 check_or_bind 提前拦截；这里仅登记可信关系。
        self.by_pubkey.insert(fp.clone(), device_id_hex.to_owned());
        self.by_device
            .entry(device_id_hex.to_owned())
            .or_default()
            .insert(fp);
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_id_is_deterministic_and_prefixed() {
        let ed = [7u8; 32];
        let sm2 = [9u8; 65];
        let id = device_id_hex(&ed, &sm2);
        assert_eq!(id.len(), 64);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(id, device_id_hex(&ed, &sm2));

        let mut h = Sha256::new();
        h.update(b"snake-device-v1");
        h.update(32u32.to_be_bytes());
        h.update(ed);
        h.update(65u32.to_be_bytes());
        h.update(sm2);
        let expect: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(id, expect);
    }

    #[test]
    fn device_id_changes_with_either_key() {
        let a = device_id_hex(&[1u8; 32], &[2u8; 65]);
        let b = device_id_hex(&[3u8; 32], &[2u8; 65]);
        let c = device_id_hex(&[1u8; 32], &[4u8; 65]);
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_ne!(b, c);
    }

    #[test]
    fn pop_and_bind_payload_are_domain_separated() {
        let nonce = [5u8; 32];
        let pop_p = pop_payload(&nonce, Role::Player);
        let pop_s = pop_payload(&nonce, Role::Spectator);
        assert!(pop_p.starts_with(b"snake-pop-v1"));
        assert_ne!(pop_p, pop_s);
        assert!(pop_p.ends_with(b"player"));
        assert!(pop_s.ends_with(b"spectator"));

        let id = device_id_hex(&[1u8; 32], &[2u8; 65]);
        let bind = bind_payload(&id, &[1u8; 32], &[2u8; 65]);
        assert!(bind.starts_with(b"snake-bind-v1"));
        assert!(bind.windows(id.len()).any(|w| w == id.as_bytes()));
    }

    #[test]
    fn tofu_rules() {
        let mut book = TofuBook::new();
        let ed = [1u8; 32];
        let sm2 = [2u8; 65];
        let id = device_id_hex(&ed, &sm2);
        assert_eq!(book.check_or_bind(SigAlgo::Ed25519, &ed, &id), Ok(()));
        // 相同映射重复通过
        assert_eq!(book.check_or_bind(SigAlgo::Ed25519, &ed, &id), Ok(()));
        // 同一公钥换 device_id
        let other_id = device_id_hex(&[3u8; 32], &sm2);
        assert_eq!(
            book.check_or_bind(SigAlgo::Ed25519, &ed, &other_id),
            Err(TofuError::DeviceBindingMismatch)
        );
        // 同一 device_id 换当前套件公钥（另一把）→ 需要交叉签名证明
        assert_eq!(
            book.check_or_bind(SigAlgo::Sm2, &sm2, &id),
            Err(TofuError::BindingProofRequired)
        );
        // 调用方验签通过后可更新
        book.bind_cross_signed(SigAlgo::Sm2, &sm2, &id);
        assert_eq!(book.check_or_bind(SigAlgo::Sm2, &sm2, &id), Ok(()));
    }
}
