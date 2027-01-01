//! 真实密码学实现：Ed25519 / SM2 设备身份、PoP 与跨套件绑定签名、PSK 确认值派生。
//!
//! 依赖均为 GPL-3.0 兼容的宽松许可证实现（RustCrypto / dalek）：
//! - `ed25519-dalek`（BSD-3-Clause）——标准套件设备签名；
//! - `sm2` / `sm3`（Apache-2.0 OR MIT）——国密套件签名与 SM3 摘要；
//! - `hkdf` / `hmac`（MIT OR Apache-2.0）——国密套件 PSK 确认值派生；
//! - `argon2`（MIT OR Apache-2.0）——标准套件 PSK 确认值派生；
//! - `getrandom`（MIT OR Apache-2.0）——操作系统 CSPRNG。
//!
//! 口径（与方案 §11 一致）：
//! - 标准套件（Ed25519）：PSK 确认值 = Argon2id(psk, salt = context, m = 19 MiB, t = 2, p = 1) 的 32 字节输出；
//! - 国密套件（SM2）：PSK 确认值 = HKDF-SM3(salt = context, ikm = psk, info = "snake-psk-sm3-v1") 的 32 字节输出；
//! - `context = SHA-256("snake-psk-context-v1" ‖ algo ‖ role ‖ nonce(32B) ‖ device_id_hex)`，
//!   所有字段以 `\0` 分隔，绑定本次挑战、套件、角色与设备身份，防止跨连接/跨角色重放；
//! - 确认值在 `hello.psk_proof` 中以小写十六进制传输，口令本身不上线。
//! - SM2 签名区分标识固定为 GM/T 0003 默认值 `"1234567812345678"`（不使用自定义 DistID）。

use crate::device::{bind_payload, device_id_hex, pop_payload};
use crate::handshake::{BindingProof, CryptoVerifier, DevicePubKeys, Hello};
use crate::{Role, SigAlgo};
use argon2::Argon2;
use ed25519_dalek::Signer as EdSigner;
use ed25519_dalek::{
    Signature as EdSignature, SigningKey as EdSigningKey, VerifyingKey as EdVerifyingKey,
};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use sm2::SecretKey as Sm2SecretKey;
use sm2::dsa::signature::{Signer as Sm2Signer, Verifier as Sm2Verifier};
use sm2::dsa::{
    Signature as Sm2Signature, SigningKey as Sm2SigningKey, VerifyingKey as Sm2VerifyingKey,
};
use sm2::elliptic_curve::Generate;
use sm3::Sm3;
use subtle::ConstantTimeEq;

/// SM2 签名区分标识（GM/T 0003 默认值）。
pub const SM2_DIST_ID: &str = "1234567812345678";
/// PSK 确认值输出字节数。
pub const PSK_PROOF_LEN: usize = 32;
/// 标准套件 PSK 派生上下文的域分离前缀。
pub const PSK_CONTEXT_DOMAIN: &[u8] = b"snake-psk-context-v1";
/// 国密套件 HKDF-SM3 的 info 字段。
pub const PSK_SM3_INFO: &[u8] = b"snake-psk-sm3-v1";

/// 密码学操作错误（不包含任何密钥材料）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    /// 操作系统随机源失败。
    Rng,
    /// 公钥/私钥长度或编码无效。
    InvalidKey,
    /// 签名生成失败或签名编码无效。
    InvalidSignature,
    /// 签名生成过程失败。
    Sign,
    /// PSK 派生失败（参数或输出长度异常）。
    Kdf,
}

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            CryptoError::Rng => "系统随机源失败",
            CryptoError::InvalidKey => "密钥格式无效",
            CryptoError::InvalidSignature => "签名格式无效",
            CryptoError::Sign => "签名生成失败",
            CryptoError::Kdf => "口令确认值派生失败",
        };
        f.write_str(s)
    }
}

impl std::error::Error for CryptoError {}

/// 原始公钥字节（Ed25519 32 字节；SM2 未压缩 SEC1 65 字节，`0x04` 开头）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPublicKeys {
    pub ed25519: [u8; 32],
    pub sm2: Vec<u8>,
}

/// 设备长期身份：同时持有 Ed25519 与 SM2 两套私钥（v6.2 Q7 C）。
#[derive(Clone)]
pub struct DeviceIdentity {
    ed_signing: EdSigningKey,
    sm2_signing: Sm2SigningKey,
}

impl std::fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("device_id", &self.device_id())
            .finish_non_exhaustive()
    }
}

impl DeviceIdentity {
    /// 从操作系统 CSPRNG 生成两套长期密钥。
    pub fn generate() -> Result<Self, CryptoError> {
        let mut ed_seed = [0u8; 32];
        getrandom::fill(&mut ed_seed).map_err(|_| CryptoError::Rng)?;
        let ed_signing = EdSigningKey::from_bytes(&ed_seed);
        let sm2_secret = Sm2SecretKey::generate();
        let sm2_signing =
            Sm2SigningKey::new(SM2_DIST_ID, &sm2_secret).map_err(|_| CryptoError::InvalidKey)?;
        Ok(Self {
            ed_signing,
            sm2_signing,
        })
    }

    /// 从两个 32 字节小写/大写十六进制私钥恢复（对应 `identity-ed25519.key` / `identity-sm2.key`）。
    pub fn from_secret_hex(
        ed25519_secret_hex: &str,
        sm2_secret_hex: &str,
    ) -> Result<Self, CryptoError> {
        let ed_bytes = decode_fixed::<32>(ed25519_secret_hex).ok_or(CryptoError::InvalidKey)?;
        let sm2_bytes = decode_fixed::<32>(sm2_secret_hex).ok_or(CryptoError::InvalidKey)?;
        let ed_signing = EdSigningKey::from_bytes(&ed_bytes);
        let sm2_signing = Sm2SigningKey::from_slice(SM2_DIST_ID, &sm2_bytes)
            .map_err(|_| CryptoError::InvalidKey)?;
        Ok(Self {
            ed_signing,
            sm2_signing,
        })
    }

    /// Ed25519 私钥种子（32 字节小写 hex）。
    pub fn ed25519_secret_hex(&self) -> String {
        encode_hex(&self.ed_signing.to_bytes())
    }

    /// SM2 私钥标量（32 字节大端小写 hex）。
    pub fn sm2_secret_hex(&self) -> String {
        encode_hex(&self.sm2_signing.to_bytes())
    }

    /// 两套原始公钥。
    pub fn public_keys(&self) -> RawPublicKeys {
        RawPublicKeys {
            ed25519: self.ed_signing.verifying_key().to_bytes(),
            sm2: self.sm2_signing.verifying_key().to_sec1_bytes().to_vec(),
        }
    }

    /// 直接用于 `hello.device_pubkeys` 的十六进制双公钥。
    pub fn device_pubkeys_hex(&self) -> DevicePubKeys {
        let keys = self.public_keys();
        DevicePubKeys {
            ed25519: encode_hex(&keys.ed25519),
            sm2: encode_hex(&keys.sm2),
        }
    }

    /// 稳定设备标识：`device_id_hex(ed25519_pub, sm2_pub)`。
    pub fn device_id(&self) -> String {
        let keys = self.public_keys();
        device_id_hex(&keys.ed25519, &keys.sm2)
    }

    /// 用指定套件私钥签名任意消息（Ed25519 64 字节，SM2 64 字节 r‖s）。
    pub fn sign(&self, algo: SigAlgo, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        match algo {
            SigAlgo::Ed25519 => Ok(EdSigner::sign(&self.ed_signing, message)
                .to_bytes()
                .to_vec()),
            SigAlgo::Sm2 => {
                let sig = Sm2Signer::try_sign(&self.sm2_signing, message)
                    .map_err(|_| CryptoError::Sign)?;
                Ok(sig.to_bytes().to_vec())
            }
        }
    }

    /// 对 PoP 原文 `snake-pop-v1 ‖ nonce ‖ role` 签名并返回小写 hex。
    pub fn sign_pop_hex(
        &self,
        algo: SigAlgo,
        nonce: &[u8; 32],
        role: Role,
    ) -> Result<String, CryptoError> {
        let sig = self.sign(algo, &pop_payload(nonce, role))?;
        Ok(encode_hex(&sig))
    }

    /// 生成跨套件绑定证明：Ed25519 与 SM2 两把私钥都对同一 `bind_payload` 签名。
    pub fn binding_proof(&self) -> Result<BindingProof, CryptoError> {
        let keys = self.public_keys();
        let device_id = device_id_hex(&keys.ed25519, &keys.sm2);
        let message = bind_payload(&device_id, &keys.ed25519, &keys.sm2);
        let ed_sig = self.sign(SigAlgo::Ed25519, &message)?;
        let sm2_sig = self.sign(SigAlgo::Sm2, &message)?;
        Ok(BindingProof {
            ed25519_sig: encode_hex(&ed_sig),
            sm2_sig: encode_hex(&sm2_sig),
        })
    }
}

/// 真实验签器：接入 [`Handshake`](crate::handshake::Handshake) 的 `CryptoVerifier`。
#[derive(Debug, Default, Clone, Copy)]
pub struct RealCryptoVerifier;

impl CryptoVerifier for RealCryptoVerifier {
    fn verify(&self, algo: SigAlgo, pubkey: &[u8], message: &[u8], signature: &[u8]) -> bool {
        verify_signature(algo, pubkey, message, signature)
    }
}

/// 验签：Ed25519 用严格校验（拒绝弱公钥/非规范签名），SM2 用 GM/T 0003 默认 DistID。
pub fn verify_signature(algo: SigAlgo, pubkey: &[u8], message: &[u8], signature: &[u8]) -> bool {
    match algo {
        SigAlgo::Ed25519 => {
            let Ok(pk_bytes) = <[u8; 32]>::try_from(pubkey) else {
                return false;
            };
            let Ok(vk) = EdVerifyingKey::from_bytes(&pk_bytes) else {
                return false;
            };
            let Ok(sig) = EdSignature::from_slice(signature) else {
                return false;
            };
            vk.verify_strict(message, &sig).is_ok()
        }
        SigAlgo::Sm2 => {
            let Ok(vk) = Sm2VerifyingKey::from_sec1_bytes(SM2_DIST_ID, pubkey) else {
                return false;
            };
            let Ok(sig) = Sm2Signature::from_slice(signature) else {
                return false;
            };
            Sm2Verifier::verify(&vk, message, &sig).is_ok()
        }
    }
}

/// 计算 PSK 确认值的 32 字节原始结果。
pub fn derive_psk_proof(
    algo: SigAlgo,
    psk: &str,
    nonce: &[u8; 32],
    role: Role,
    device_id_hex: &str,
) -> Result<[u8; PSK_PROOF_LEN], CryptoError> {
    let context = psk_context(algo, nonce, role, device_id_hex);
    let mut out = [0u8; PSK_PROOF_LEN];
    match algo {
        SigAlgo::Ed25519 => {
            // Argon2::default() = Argon2id v0x13, m=19 MiB, t=2, p=1。
            Argon2::default()
                .hash_password_into(psk.as_bytes(), &context, &mut out)
                .map_err(|_| CryptoError::Kdf)?;
        }
        SigAlgo::Sm2 => {
            let hk = Hkdf::<Sm3>::new(Some(&context), psk.as_bytes());
            hk.expand(PSK_SM3_INFO, &mut out)
                .map_err(|_| CryptoError::Kdf)?;
        }
    }
    Ok(out)
}

/// 计算 PSK 确认值的小写 hex（用于填写 `hello.psk_proof`）。
pub fn psk_proof_hex(
    algo: SigAlgo,
    psk: &str,
    nonce: &[u8; 32],
    role: Role,
    device_id_hex: &str,
) -> Result<String, CryptoError> {
    Ok(encode_hex(&derive_psk_proof(
        algo,
        psk,
        nonce,
        role,
        device_id_hex,
    )?))
}

/// 恒定时间校验 `hello.psk_proof`（小写/大写 hex 均可，长度必须为 64 个 hex 字符）。
pub fn verify_psk_proof_hex(
    algo: SigAlgo,
    psk: &str,
    nonce: &[u8; 32],
    role: Role,
    device_id_hex: &str,
    proof_hex: &str,
) -> bool {
    let Some(claimed) = decode_fixed::<PSK_PROOF_LEN>(proof_hex) else {
        return false;
    };
    let Ok(expected) = derive_psk_proof(algo, psk, nonce, role, device_id_hex) else {
        return false;
    };
    bool::from(expected.ct_eq(&claimed))
}

/// 标准套件与国密套件统一使用的 PSK 派生上下文（32 字节）。
pub fn psk_context(algo: SigAlgo, nonce: &[u8; 32], role: Role, device_id_hex: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(PSK_CONTEXT_DOMAIN);
    h.update([0u8]);
    h.update(algo.as_str().as_bytes());
    h.update([0u8]);
    h.update(role.as_str().as_bytes());
    h.update([0u8]);
    h.update(nonce);
    h.update([0u8]);
    h.update(device_id_hex.as_bytes());
    h.finalize().into()
}

/// 从 `hello` 直接校验 PSK 确认值（要求含 `device_id`，并与尝试的套件一致）。
pub fn verify_hello_psk_proof(psk: &str, algo: SigAlgo, nonce: &[u8; 32], hello: &Hello) -> bool {
    let Some(device_id) = hello.device_id.as_deref() else {
        return false;
    };
    verify_psk_proof_hex(algo, psk, nonce, hello.role, device_id, &hello.psk_proof)
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

fn decode_fixed<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = [0u8; N];
    for (i, pair) in bytes.chunks_exact(2).enumerate() {
        let hi = hex_val(pair[0])?;
        let lo = hex_val(pair[1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PROTOCOL_VERSION;
    use crate::device::TofuBook;
    use crate::guards::{ConnectionPskGuard, DevicePskGuard, IpConnGuard};
    use crate::handshake::{Handshake, HandshakeOutcome, JoinRejectReason};

    fn hello_for(
        identity: &DeviceIdentity,
        algo: SigAlgo,
        nonce: &[u8; 32],
        role: Role,
        psk: &str,
    ) -> Hello {
        let keys = identity.public_keys();
        let current = match algo {
            SigAlgo::Ed25519 => keys.ed25519.to_vec(),
            SigAlgo::Sm2 => keys.sm2.clone(),
        };
        Hello {
            proto: PROTOCOL_VERSION,
            role,
            device_pubkey: encode_hex(&current),
            device_pubkey_algo: algo,
            pop_sig: identity.sign_pop_hex(algo, nonce, role).unwrap(),
            code6: Some("ABCDEF".to_owned()),
            psk_proof: psk_proof_hex(algo, psk, nonce, role, &identity.device_id()).unwrap(),
            name: "玩家".to_owned(),
            client_ver: "6.4.0".to_owned(),
            invite_ticket: None,
            rejoin_token: None,
            device_pubkeys: Some(identity.device_pubkeys_hex()),
            device_id: Some(identity.device_id()),
            binding_proof: None,
        }
    }

    #[test]
    fn ed25519_and_sm2_sign_verify_roundtrip() {
        let identity = DeviceIdentity::generate().unwrap();
        let keys = identity.public_keys();
        assert_eq!(keys.ed25519.len(), 32);
        assert_eq!(keys.sm2.len(), 65);
        assert_eq!(keys.sm2[0], 0x04);

        for algo in [SigAlgo::Ed25519, SigAlgo::Sm2] {
            let msg = b"snake-ss test message";
            let sig = identity.sign(algo, msg).unwrap();
            assert_eq!(sig.len(), 64);
            let pubkey = match algo {
                SigAlgo::Ed25519 => keys.ed25519.as_slice(),
                SigAlgo::Sm2 => keys.sm2.as_slice(),
            };
            assert!(verify_signature(algo, pubkey, msg, &sig));
            let mut bad_msg = msg.to_vec();
            bad_msg[0] ^= 1;
            assert!(!verify_signature(algo, pubkey, &bad_msg, &sig));
            let mut bad_sig = sig.clone();
            bad_sig[5] ^= 1;
            assert!(!verify_signature(algo, pubkey, msg, &bad_sig));
            assert!(!verify_signature(algo, pubkey, msg, &sig[..63]));
        }
    }

    #[test]
    fn identity_secret_roundtrip_and_device_id_stable() {
        let identity = DeviceIdentity::generate().unwrap();
        let ed_hex = identity.ed25519_secret_hex();
        let sm2_hex = identity.sm2_secret_hex();
        assert_eq!(ed_hex.len(), 64);
        assert_eq!(sm2_hex.len(), 64);

        let restored = DeviceIdentity::from_secret_hex(&ed_hex, &sm2_hex).unwrap();
        assert_eq!(restored.public_keys(), identity.public_keys());
        assert_eq!(restored.device_id(), identity.device_id());
        assert_eq!(restored.device_id().len(), 64);

        assert!(matches!(
            DeviceIdentity::from_secret_hex("00", &sm2_hex),
            Err(CryptoError::InvalidKey)
        ));
        assert!(matches!(
            DeviceIdentity::from_secret_hex(&ed_hex, &"00".repeat(32)),
            Err(CryptoError::InvalidKey)
        ));
    }

    #[test]
    fn psk_proof_binds_suite_role_device_and_nonce() {
        let identity = DeviceIdentity::generate().unwrap();
        let other = DeviceIdentity::generate().unwrap();
        let nonce = [0x5au8; 32];
        let device_id = identity.device_id();
        let psk = "123456";

        for algo in [SigAlgo::Ed25519, SigAlgo::Sm2] {
            let proof = psk_proof_hex(algo, psk, &nonce, Role::Player, &device_id).unwrap();
            assert_eq!(proof.len(), PSK_PROOF_LEN * 2);
            // 大写 hex 也接受
            assert!(verify_psk_proof_hex(
                algo,
                psk,
                &nonce,
                Role::Player,
                &device_id,
                &proof.to_uppercase()
            ));
            assert!(!verify_psk_proof_hex(
                algo,
                "654321",
                &nonce,
                Role::Player,
                &device_id,
                &proof
            ));
            assert!(!verify_psk_proof_hex(
                algo,
                psk,
                &nonce,
                Role::Spectator,
                &device_id,
                &proof
            ));
            assert!(!verify_psk_proof_hex(
                algo,
                psk,
                &nonce,
                Role::Player,
                &other.device_id(),
                &proof
            ));
            let mut other_nonce = nonce;
            other_nonce[0] ^= 1;
            assert!(!verify_psk_proof_hex(
                algo,
                psk,
                &other_nonce,
                Role::Player,
                &device_id,
                &proof
            ));
            assert!(!verify_psk_proof_hex(
                algo,
                psk,
                &nonce,
                Role::Player,
                &device_id,
                "zz"
            ));
        }

        let ed = psk_proof_hex(SigAlgo::Ed25519, psk, &nonce, Role::Player, &device_id).unwrap();
        let sm = psk_proof_hex(SigAlgo::Sm2, psk, &nonce, Role::Player, &device_id).unwrap();
        assert_ne!(ed, sm);
    }

    #[test]
    fn handshake_with_real_crypto_authenticates_both_suites() {
        for algo in [SigAlgo::Ed25519, SigAlgo::Sm2] {
            let identity = DeviceIdentity::generate().unwrap();
            let psk = "654321";
            let mut hs = Handshake::new(algo, b"host-entropy", 1_000);
            let nonce = *hs.nonce();
            let hello = hello_for(&identity, algo, &nonce, Role::Player, psk);

            let mut tofu = TofuBook::new();
            let mut device_psk = DevicePskGuard::new();
            let mut ip_guard = IpConnGuard::new();
            let mut conn_psk = ConnectionPskGuard::new();
            ip_guard.try_new_connection("10.0.0.2", 1_000).unwrap();

            let outcome = hs.handle_hello(
                &hello,
                2_000,
                "10.0.0.2",
                &mut ip_guard,
                &mut tofu,
                &mut device_psk,
                &mut conn_psk,
                &RealCryptoVerifier,
                |h| verify_hello_psk_proof(psk, algo, &nonce, h),
            );
            let HandshakeOutcome::Authenticated(id) = outcome else {
                panic!("expected authenticated, got {outcome:?}");
            };
            assert_eq!(id.device_id, identity.device_id());
            assert_eq!(id.sig_algo, algo);
            assert_eq!(id.role, Role::Player);
            assert!(hs.is_authenticated());
        }
    }

    #[test]
    fn handshake_rejects_wrong_psk_and_forged_pop_with_real_crypto() {
        let identity = DeviceIdentity::generate().unwrap();
        let psk = "654321";
        let algo = SigAlgo::Ed25519;
        let mut hs = Handshake::new(algo, b"host-entropy", 0);
        let nonce = *hs.nonce();
        let mut hello = hello_for(&identity, algo, &nonce, Role::Player, psk);
        hello.psk_proof =
            psk_proof_hex(algo, "000000", &nonce, Role::Player, &identity.device_id()).unwrap();

        let mut tofu = TofuBook::new();
        let mut device_psk = DevicePskGuard::new();
        let mut ip_guard = IpConnGuard::new();
        let mut conn_psk = ConnectionPskGuard::new();
        let outcome = hs.handle_hello(
            &hello,
            1_000,
            "10.0.0.3",
            &mut ip_guard,
            &mut tofu,
            &mut device_psk,
            &mut conn_psk,
            &RealCryptoVerifier,
            |h| verify_hello_psk_proof(psk, algo, &nonce, h),
        );
        match outcome {
            HandshakeOutcome::Rejected(rej) => {
                assert_eq!(rej.reason, JoinRejectReason::BadPsk);
                assert!(!rej.close);
                assert_eq!(rej.retry_after_ms, Some(1_000));
            }
            other => panic!("expected bad_psk, got {other:?}"),
        }

        // PoP 签名篡改：pop_invalid 且关闭，不进入 PSK、不计 PSK 失败。
        let mut hs2 = Handshake::new(algo, b"host-entropy-2", 0);
        let nonce2 = *hs2.nonce();
        let mut bad_pop = hello_for(&identity, algo, &nonce2, Role::Player, psk);
        bad_pop.pop_sig = encode_hex(&[0u8; 64]);
        let mut tofu2 = TofuBook::new();
        let mut device_psk2 = DevicePskGuard::new();
        let mut ip_guard2 = IpConnGuard::new();
        let mut conn_psk2 = ConnectionPskGuard::new();
        let outcome2 = hs2.handle_hello(
            &bad_pop,
            1_000,
            "10.0.0.3",
            &mut ip_guard2,
            &mut tofu2,
            &mut device_psk2,
            &mut conn_psk2,
            &RealCryptoVerifier,
            |h| verify_hello_psk_proof(psk, algo, &nonce2, h),
        );
        match outcome2 {
            HandshakeOutcome::Rejected(rej) => {
                assert_eq!(rej.reason, JoinRejectReason::PopInvalid);
                assert!(rej.close);
            }
            other => panic!("expected pop_invalid, got {other:?}"),
        }
        assert_eq!(
            device_psk2.failures_in_cycle(&identity.device_id(), 1_000),
            0
        );
    }

    #[test]
    fn cross_suite_switch_requires_and_accepts_cross_signature() {
        let identity = DeviceIdentity::generate().unwrap();
        let psk = "654321";

        // 先在 Ed25519 房间建立 TOFU。
        let mut hs_ed = Handshake::new(SigAlgo::Ed25519, b"e1", 0);
        let nonce_ed = *hs_ed.nonce();
        let hello_ed = hello_for(&identity, SigAlgo::Ed25519, &nonce_ed, Role::Player, psk);
        let mut tofu = TofuBook::new();
        let mut device_psk = DevicePskGuard::new();
        let mut ip_guard = IpConnGuard::new();
        let mut conn_psk = ConnectionPskGuard::new();
        let out = hs_ed.handle_hello(
            &hello_ed,
            1_000,
            "10.0.0.4",
            &mut ip_guard,
            &mut tofu,
            &mut device_psk,
            &mut conn_psk,
            &RealCryptoVerifier,
            |h| verify_hello_psk_proof(psk, SigAlgo::Ed25519, &nonce_ed, h),
        );
        assert!(matches!(out, HandshakeOutcome::Authenticated(_)));

        // 切到 SM2 房间且不带交叉签名：binding_proof_required。
        let mut hs_sm = Handshake::new(SigAlgo::Sm2, b"e2", 0);
        let nonce_sm = *hs_sm.nonce();
        let hello_sm = hello_for(&identity, SigAlgo::Sm2, &nonce_sm, Role::Player, psk);
        let mut conn_psk2 = ConnectionPskGuard::new();
        let out = hs_sm.handle_hello(
            &hello_sm,
            2_000,
            "10.0.0.4",
            &mut ip_guard,
            &mut tofu,
            &mut device_psk,
            &mut conn_psk2,
            &RealCryptoVerifier,
            |h| verify_hello_psk_proof(psk, SigAlgo::Sm2, &nonce_sm, h),
        );
        match out {
            HandshakeOutcome::Rejected(rej) => {
                assert_eq!(rej.reason, JoinRejectReason::BindingProofRequired);
                assert!(rej.close);
            }
            other => panic!("expected binding_proof_required, got {other:?}"),
        }

        // 带上双私钥交叉签名后通过。
        let mut hs_sm2 = Handshake::new(SigAlgo::Sm2, b"e3", 0);
        let nonce_sm2 = *hs_sm2.nonce();
        let mut hello_sm2 = hello_for(&identity, SigAlgo::Sm2, &nonce_sm2, Role::Player, psk);
        hello_sm2.binding_proof = Some(identity.binding_proof().unwrap());
        let mut conn_psk3 = ConnectionPskGuard::new();
        let out = hs_sm2.handle_hello(
            &hello_sm2,
            3_000,
            "10.0.0.4",
            &mut ip_guard,
            &mut tofu,
            &mut device_psk,
            &mut conn_psk3,
            &RealCryptoVerifier,
            |h| verify_hello_psk_proof(psk, SigAlgo::Sm2, &nonce_sm2, h),
        );
        let HandshakeOutcome::Authenticated(id) = out else {
            panic!("expected authenticated after cross-sign, got {out:?}");
        };
        assert_eq!(id.sig_algo, SigAlgo::Sm2);
    }
}
