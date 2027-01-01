//! 握手协议消息与状态机（proto=3 / v6.4，纯离线、假时钟可测）。
//!
//! 流程：连接建立 → 主机发 `auth_challenge(nonce, expires_ms, sig_algo)` → 客户端发 `hello`
//! → 主机依次校验版本 → 挑战有效期 → 双公钥与 `device_id` → 设备 PoP → TOFU/跨套件交叉签名
//! → 设备级 PSK 冷却 → 单连接退避 → PSK 确认值 → 认证成功。
//!
//! 边界：本模块只编排握手顺序与限流；具体签名算法与 PSK 确认值派生见 [`crate::crypto`]，
//! 通过 [`CryptoVerifier`] 与 `psk_verify` 回调注入（真实实现用 [`crate::RealCryptoVerifier`]
//! 与 [`crate::verify_hello_psk_proof`]）；单元测试仍用假验签器验证状态机与域分离。

use crate::device::{
    bind_payload, device_id_hex, pop_payload, TofuBook, TofuError,
};
use crate::guards::{ConnectionPskBlock, ConnectionPskGuard, DevicePskGuard, IpConnGuard};
use crate::rules::CODE_LEN;
use crate::{Role, SigAlgo, PROTOCOL_VERSION};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const AUTH_CHALLENGE_TTL_MS: u64 = 30_000;

/// 签名验证器接口；真实实现为 [`crate::RealCryptoVerifier`]（Ed25519 严格验签 + SM2 GM/T 0003 验签）。
pub trait CryptoVerifier {
    fn verify(&self, algo: SigAlgo, pubkey: &[u8], message: &[u8], signature: &[u8]) -> bool;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthChallenge {
    /// 32 字节随机 nonce 的小写十六进制（64 个字符）。
    pub nonce: String,
    pub expires_ms: u64,
    pub sig_algo: SigAlgo,
}

impl AuthChallenge {
    /// 由调用方提供的熵（建议 32 字节 CSPRNG）派生一次性 30 秒有效的挑战。
    pub fn issue(entropy: &[u8], now_ms: u64, sig_algo: SigAlgo) -> Self {
        let mut h = Sha256::new();
        h.update(b"snake-auth-nonce-v1");
        h.update(entropy);
        h.update(now_ms.to_be_bytes());
        let nonce = encode_hex(&h.finalize());
        Self {
            nonce,
            expires_ms: now_ms.saturating_add(AUTH_CHALLENGE_TTL_MS),
            sig_algo,
        }
    }

    pub fn nonce_bytes(&self) -> Option<[u8; 32]> {
        let bytes = decode_hex(&self.nonce)?;
        let arr: [u8; 32] = bytes.try_into().ok()?;
        Some(arr)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevicePubKeys {
    /// Ed25519 长期公钥（十六进制）。
    pub ed25519: String,
    /// SM2 长期公钥（十六进制）。
    pub sm2: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingProof {
    pub ed25519_sig: String,
    pub sm2_sig: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub proto: u32,
    pub role: Role,
    /// 当前套件对应公钥（十六进制），必须等于 `device_pubkeys` 中对应算法的那一把。
    pub device_pubkey: String,
    pub device_pubkey_algo: SigAlgo,
    /// 对 `snake-pop-v1 ‖ nonce ‖ role` 的签名（十六进制）。
    pub pop_sig: String,
    #[serde(default)]
    pub code6: Option<String>,
    pub psk_proof: String,
    pub name: String,
    pub client_ver: String,
    #[serde(default)]
    pub invite_ticket: Option<String>,
    #[serde(default)]
    pub rejoin_token: Option<String>,
    #[serde(default)]
    pub device_pubkeys: Option<DevicePubKeys>,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub binding_proof: Option<BindingProof>,
}

impl Hello {
    /// 校验 6 位码格式（玩家房间号或观众观战码；大厅进入/重连可省略）。
    pub fn code6_format_ok(&self) -> bool {
        match &self.code6 {
            None => true,
            Some(c) => c.len() == CODE_LEN && crate::rules::validate_code(c),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinRejectReason {
    BadPsk,
    BadCode,
    InviteRequired,
    InviteUsed,
    Kicked,
    RoomFull,
    HiddenRootOnly,
    GameInProgress,
    SeriesLocked,
    VersionMismatch,
    PskRateLimited,
    PopInvalid,
    ConnectionRateLimited,
    SpectateDisabled,
    RoleAlreadyActive,
    ChatDisabled,
    LobbyChannelDisabled,
    HostUnavailable,
    DeviceBindingMismatch,
    BindingProofRequired,
    BindingProofInvalid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HandshakeMessage {
    AuthChallenge {
        nonce: String,
        expires_ms: u64,
        sig_algo: SigAlgo,
    },
    Hello {
        #[serde(flatten)]
        hello: Hello,
    },
    JoinRejected {
        reason: JoinRejectReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthenticatedIdentity {
    pub role: Role,
    pub name: String,
    pub device_id: String,
    pub sig_algo: SigAlgo,
    pub device_pubkey: Vec<u8>,
    pub code6: Option<String>,
    pub invite_ticket: Option<String>,
    pub rejoin_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandshakeRejection {
    pub reason: JoinRejectReason,
    pub retry_after_ms: Option<u64>,
    /// `true` 表示该连接必须断开（pop_invalid / version_mismatch / 第 5 次 PSK 失败等）。
    pub close: bool,
}

impl HandshakeRejection {
    pub fn to_message(&self) -> HandshakeMessage {
        HandshakeMessage::JoinRejected {
            reason: self.reason,
            retry_after_ms: self.retry_after_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandshakeOutcome {
    Authenticated(AuthenticatedIdentity),
    Rejected(HandshakeRejection),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HandshakePhase {
    AwaitingHello,
    Authenticated(AuthenticatedIdentity),
    Closed,
}

#[derive(Debug, Clone)]
pub struct Handshake {
    challenge: AuthChallenge,
    nonce: [u8; 32],
    sig_algo: SigAlgo,
    phase: HandshakePhase,
}

/// 比较客户端版本号是否 ≥ `6.4.0`（必须为三段数字，语义化数值比较）。
pub fn client_version_supported(version: &str) -> bool {
    parse_version(version).is_some_and(|v| v >= (6, 4, 0))
}

fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let mut parts = v.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    // 拒绝 "+6.4.0" 之类的宽松解析
    if v.chars().any(|c| !(c.is_ascii_digit() || c == '.')) {
        return None;
    }
    Some((major, minor, patch))
}

impl Handshake {
    /// 主机在连接建立时为客户端签发挑战。`entropy` 由主机 CSPRNG 提供。
    pub fn new(sig_algo: SigAlgo, entropy: &[u8], now_ms: u64) -> Self {
        let challenge = AuthChallenge::issue(entropy, now_ms, sig_algo);
        Self::from_challenge(challenge).expect("issued challenge always has valid 32B nonce")
    }

    pub fn from_challenge(challenge: AuthChallenge) -> Result<Self, &'static str> {
        let nonce = challenge.nonce_bytes().ok_or("invalid nonce")?;
        let sig_algo = challenge.sig_algo;
        Ok(Self {
            challenge,
            nonce,
            sig_algo,
            phase: HandshakePhase::AwaitingHello,
        })
    }

    pub fn challenge(&self) -> &AuthChallenge {
        &self.challenge
    }

    pub fn nonce(&self) -> &[u8; 32] {
        &self.nonce
    }

    pub fn challenge_message(&self) -> HandshakeMessage {
        HandshakeMessage::AuthChallenge {
            nonce: self.challenge.nonce.clone(),
            expires_ms: self.challenge.expires_ms,
            sig_algo: self.challenge.sig_algo,
        }
    }

    pub fn is_authenticated(&self) -> bool {
        matches!(self.phase, HandshakePhase::Authenticated(_))
    }

    pub fn is_closed(&self) -> bool {
        matches!(self.phase, HandshakePhase::Closed)
    }

    fn rejected(
        &mut self,
        reason: JoinRejectReason,
        retry_after_ms: Option<u64>,
        close: bool,
    ) -> HandshakeOutcome {
        if close {
            self.phase = HandshakePhase::Closed;
        }
        HandshakeOutcome::Rejected(HandshakeRejection {
            reason,
            retry_after_ms,
            close,
        })
    }

    fn reject_pop_invalid(
        &mut self,
        ip_guard: &mut IpConnGuard,
        ip: &str,
        now_ms: u64,
    ) -> HandshakeOutcome {
        ip_guard.on_pop_invalid(ip, now_ms);
        self.rejected(JoinRejectReason::PopInvalid, None, true)
    }

    /// 处理客户端 `hello`。
    ///
    /// - `psk_verify`：返回 `true` 表示 `hello.psk_proof` 通过房间口令确认值校验；
    ///   真实实现直接调用 [`crate::verify_hello_psk_proof`]（标准套件 Argon2id / 国密套件 HKDF-SM3）。
    /// - `ip_guard` 的建连计数由调用方在连接建立时已计入；连接以 `close=true` 关闭时
    ///   调用方应调用 `ip_guard.release_unauth(ip)` 归还未认证名额。
    #[allow(clippy::too_many_arguments)]
    pub fn handle_hello<F>(
        &mut self,
        hello: &Hello,
        now_ms: u64,
        ip: &str,
        ip_guard: &mut IpConnGuard,
        tofu: &mut TofuBook,
        device_psk: &mut DevicePskGuard,
        conn_psk: &mut ConnectionPskGuard,
        verifier: &dyn CryptoVerifier,
        psk_verify: F,
    ) -> HandshakeOutcome
    where
        F: FnOnce(&Hello) -> bool,
    {
        if !matches!(self.phase, HandshakePhase::AwaitingHello) {
            return HandshakeOutcome::Rejected(HandshakeRejection {
                reason: JoinRejectReason::PopInvalid,
                retry_after_ms: None,
                close: true,
            });
        }

        // 1. 版本门禁（proto 必须为 3；client_ver ≥ 6.4.0）。
        if hello.proto != PROTOCOL_VERSION || !client_version_supported(&hello.client_ver) {
            return self.rejected(JoinRejectReason::VersionMismatch, None, true);
        }

        // 2. 挑战有效期（30 秒一次性 nonce）。
        if now_ms >= self.challenge.expires_ms {
            return self.reject_pop_invalid(ip_guard, ip, now_ms);
        }

        // 3. 双公钥、当前套件公钥与 device_id 绑定检查；任一不符按 pop_invalid 断开。
        let Some(keys) = &hello.device_pubkeys else {
            return self.reject_pop_invalid(ip_guard, ip, now_ms);
        };
        let Some(claimed_device_id) = &hello.device_id else {
            return self.reject_pop_invalid(ip_guard, ip, now_ms);
        };
        let Some(ed_pub) = decode_hex(&keys.ed25519) else {
            return self.reject_pop_invalid(ip_guard, ip, now_ms);
        };
        let Some(sm2_pub) = decode_hex(&keys.sm2) else {
            return self.reject_pop_invalid(ip_guard, ip, now_ms);
        };
        let Some(current_pub) = decode_hex(&hello.device_pubkey) else {
            return self.reject_pop_invalid(ip_guard, ip, now_ms);
        };
        if ed_pub.is_empty() || sm2_pub.is_empty() || current_pub.is_empty() {
            return self.reject_pop_invalid(ip_guard, ip, now_ms);
        }
        if hello.device_pubkey_algo != self.sig_algo {
            return self.reject_pop_invalid(ip_guard, ip, now_ms);
        }
        let expected_current = match self.sig_algo {
            SigAlgo::Ed25519 => &ed_pub,
            SigAlgo::Sm2 => &sm2_pub,
        };
        if &current_pub != expected_current {
            return self.reject_pop_invalid(ip_guard, ip, now_ms);
        }
        let computed_device_id = device_id_hex(&ed_pub, &sm2_pub);
        if claimed_device_id != &computed_device_id {
            return self.reject_pop_invalid(ip_guard, ip, now_ms);
        }

        // 4. PoP 验签：snake-pop-v1 ‖ nonce ‖ role，失败不计 PSK 只记 IP pop_invalid。
        let Some(pop_sig) = decode_hex(&hello.pop_sig) else {
            return self.reject_pop_invalid(ip_guard, ip, now_ms);
        };
        let payload = pop_payload(&self.nonce, hello.role);
        if !verifier.verify(self.sig_algo, &current_pub, &payload, &pop_sig) {
            return self.reject_pop_invalid(ip_guard, ip, now_ms);
        }
        ip_guard.on_pop_success(ip);

        // 5. TOFU 映射与跨套件交叉签名绑定证明。
        match tofu.check_or_bind(self.sig_algo, &current_pub, &computed_device_id) {
            Ok(()) => {}
            Err(TofuError::DeviceBindingMismatch) => {
                return self.rejected(JoinRejectReason::DeviceBindingMismatch, None, true);
            }
            Err(TofuError::BindingProofRequired) => {
                let Some(proof) = &hello.binding_proof else {
                    return self.rejected(JoinRejectReason::BindingProofRequired, None, true);
                };
                let Some(ed_sig) = decode_hex(&proof.ed25519_sig) else {
                    return self.rejected(JoinRejectReason::BindingProofInvalid, None, true);
                };
                let Some(sm2_sig) = decode_hex(&proof.sm2_sig) else {
                    return self.rejected(JoinRejectReason::BindingProofInvalid, None, true);
                };
                let bind_msg =
                    bind_payload(&computed_device_id, &ed_pub, &sm2_pub);
                let ok = verifier.verify(SigAlgo::Ed25519, &ed_pub, &bind_msg, &ed_sig)
                    && verifier.verify(SigAlgo::Sm2, &sm2_pub, &bind_msg, &sm2_sig);
                if !ok {
                    return self.rejected(JoinRejectReason::BindingProofInvalid, None, true);
                }
                tofu.bind_cross_signed(self.sig_algo, &current_pub, &computed_device_id);
            }
        }

        // 6. 设备级 PSK 冷却（固定 24h 周期，周期到期立即清空）。
        if let Err(retry_after_ms) = device_psk.check(&computed_device_id, now_ms) {
            return self.rejected(JoinRejectReason::PskRateLimited, Some(retry_after_ms), true);
        }

        // 7. 单连接退避与关闭状态（前 4 次失败后 1/2/4/8 秒退避，第 5 次关闭）。
        match conn_psk.can_attempt(now_ms) {
            Ok(()) => {}
            Err(ConnectionPskBlock::Closed) => {
                return self.rejected(JoinRejectReason::BadPsk, None, true);
            }
            Err(ConnectionPskBlock::Backoff { retry_after_ms }) => {
                return self.rejected(JoinRejectReason::BadPsk, Some(retry_after_ms), false);
            }
        }

        // 8. PSK 确认值校验。
        if !psk_verify(hello) {
            let conn_out = conn_psk.record_failure(now_ms);
            // 设备级按 device_id 跨连接累计；第 5/10/… 次触发 60→…→900 秒冷却。
            let _device_out = device_psk.record_failure(&computed_device_id, now_ms);
            return match conn_out {
                crate::guards::ConnectionFailureOutcome::Backoff { retry_after_ms, .. } => {
                    self.rejected(JoinRejectReason::BadPsk, Some(retry_after_ms), false)
                }
                crate::guards::ConnectionFailureOutcome::Closed { .. } => {
                    self.rejected(JoinRejectReason::BadPsk, None, true)
                }
            };
        }

        // 9. 认证成功：清零设备累计与连接退避，进入已认证态。
        device_psk.auth_success(&computed_device_id);
        conn_psk.auth_success();
        ip_guard.on_pop_success(ip);

        let identity = AuthenticatedIdentity {
            role: hello.role,
            name: hello.name.clone(),
            device_id: computed_device_id,
            sig_algo: self.sig_algo,
            device_pubkey: current_pub,
            code6: hello.code6.clone(),
            invite_ticket: hello.invite_ticket.clone(),
            rejoin_token: hello.rejoin_token.clone(),
        };
        self.phase = HandshakePhase::Authenticated(identity.clone());
        HandshakeOutcome::Authenticated(identity)
    }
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

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_val(pair[0])?;
        let lo = hex_val(pair[1])?;
        out.push((hi << 4) | lo);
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
    use crate::guards::{ConnectionPskGuard, DevicePskGuard, IpConnGuard, IP_POP_INVALID_LIMIT};
    use sha2::{Digest, Sha256};

    /// 假验签器：签名 = SHA-256(algo ‖ pubkey ‖ message)，仅用于验证状态机与域分离。
    struct FakeVerifier;

    fn fake_sign(algo: SigAlgo, pubkey: &[u8], message: &[u8]) -> Vec<u8> {
        let mut h = Sha256::new();
        h.update(algo.as_str().as_bytes());
        h.update(pubkey);
        h.update(message);
        h.finalize().to_vec()
    }

    impl CryptoVerifier for FakeVerifier {
        fn verify(&self, algo: SigAlgo, pubkey: &[u8], message: &[u8], signature: &[u8]) -> bool {
            fake_sign(algo, pubkey, message) == signature
        }
    }

    struct Device {
        ed: Vec<u8>,
        sm2: Vec<u8>,
        id: String,
    }

    impl Device {
        fn new(ed_seed: u8, sm2_seed: u8) -> Self {
            let ed = vec![ed_seed; 32];
            let sm2 = vec![sm2_seed; 65];
            let id = device_id_hex(&ed, &sm2);
            Self { ed, sm2, id }
        }

        fn pubkey(&self, algo: SigAlgo) -> &[u8] {
            match algo {
                SigAlgo::Ed25519 => &self.ed,
                SigAlgo::Sm2 => &self.sm2,
            }
        }
    }

    fn make_hello(dev: &Device, algo: SigAlgo, role: Role, nonce: &[u8; 32]) -> Hello {
        let current = dev.pubkey(algo);
        let pop_sig = fake_sign(algo, current, &pop_payload(nonce, role));
        Hello {
            proto: 3,
            role,
            device_pubkey: encode_hex(current),
            device_pubkey_algo: algo,
            pop_sig: encode_hex(&pop_sig),
            code6: Some("ABCDEF".to_owned()),
            psk_proof: "opaque-psk-proof".to_owned(),
            name: "玩家".to_owned(),
            client_ver: "6.4.0".to_owned(),
            invite_ticket: None,
            rejoin_token: None,
            device_pubkeys: Some(DevicePubKeys {
                ed25519: encode_hex(&dev.ed),
                sm2: encode_hex(&dev.sm2),
            }),
            device_id: Some(dev.id.clone()),
            binding_proof: None,
        }
    }

    struct Host {
        tofu: TofuBook,
        device_psk: DevicePskGuard,
        ip_guard: IpConnGuard,
    }

    impl Host {
        fn new() -> Self {
            Self {
                tofu: TofuBook::new(),
                device_psk: DevicePskGuard::new(),
                ip_guard: IpConnGuard::new(),
            }
        }
    }

    fn run_hello(
        host: &mut Host,
        hs: &mut Handshake,
        hello: &Hello,
        now_ms: u64,
        ip: &str,
        conn_psk: &mut ConnectionPskGuard,
        psk_ok: bool,
    ) -> HandshakeOutcome {
        hs.handle_hello(
            hello,
            now_ms,
            ip,
            &mut host.ip_guard,
            &mut host.tofu,
            &mut host.device_psk,
            conn_psk,
            &FakeVerifier,
            |_| psk_ok,
        )
    }

    #[test]
    fn version_gate_and_json_shapes() {
        assert!(client_version_supported("6.4.0"));
        assert!(client_version_supported("6.4.1"));
        assert!(client_version_supported("6.10.0"));
        assert!(client_version_supported("7.0.0"));
        assert!(!client_version_supported("6.3.9"));
        assert!(!client_version_supported("6.4"));
        assert!(!client_version_supported("v6.4.0"));
        assert!(!client_version_supported("6.4.0-beta"));
        assert!(!client_version_supported(""));

        let mut host = Host::new();
        let hs0 = Handshake::new(SigAlgo::Ed25519, b"entropy", 0);
        let challenge_json = serde_json::to_value(hs0.challenge_message()).unwrap();
        assert_eq!(challenge_json["type"], "auth_challenge");
        assert_eq!(challenge_json["sig_algo"], "ed25519");
        assert_eq!(challenge_json["expires_ms"], 30_000);
        assert_eq!(challenge_json["nonce"].as_str().unwrap().len(), 64);

        let dev = Device::new(1, 2);
        let mut hello = make_hello(&dev, SigAlgo::Ed25519, Role::Player, hs0.nonce());
        let hello_json = serde_json::to_value(HandshakeMessage::Hello { hello: hello.clone() }).unwrap();
        assert_eq!(hello_json["type"], "hello");
        assert_eq!(hello_json["proto"], 3);
        assert_eq!(hello_json["device_pubkey_algo"], "ed25519");
        let roundtrip: Hello = serde_json::from_value(hello_json).unwrap();
        assert_eq!(roundtrip, hello);
        assert!(hello.code6_format_ok());
        let mut bad_code = hello.clone();
        bad_code.code6 = Some("ABCDE0".to_owned());
        assert!(!bad_code.code6_format_ok());
        assert!(Hello { code6: None, ..hello.clone() }.code6_format_ok());

        for (proto, ver, reason) in [
            (2u32, "6.4.0", JoinRejectReason::VersionMismatch),
            (3, "6.3.9", JoinRejectReason::VersionMismatch),
            (3, "6.4.0", JoinRejectReason::VersionMismatch), // placeholder replaced below
        ] {
            if ver == "6.4.0" && proto == 3 {
                continue;
            }
            let mut hs = Handshake::new(SigAlgo::Ed25519, b"version", 0);
            let mut conn = ConnectionPskGuard::new();
            let mut h = hello.clone();
            h.proto = proto;
            h.client_ver = ver.to_owned();
            // hello 的 pop_sig 仍对应原 nonce，版本门禁在最前，不进入 PoP/PSK。
            let out = run_hello(&mut host, &mut hs, &h, 0, "1.1.1.1", &mut conn, true);
            match out {
                HandshakeOutcome::Rejected(r) => {
                    assert_eq!(r.reason, reason);
                    assert!(r.close);
                    assert_eq!(r.to_message(), HandshakeMessage::JoinRejected { reason, retry_after_ms: None });
                }
                other => panic!("expected rejected, got {other:?}"),
            }
            assert!(hs.is_closed());
            assert_eq!(conn.failures(), 0);
            assert_eq!(host.device_psk.failures_in_cycle(&dev.id, 0), 0);
            assert_eq!(host.ip_guard.pop_cooldown_remaining_ms("1.1.1.1", 0), None);
        }
        // 占位循环中确保有效组合仍通过
        hello.proto = 3;
        hello.client_ver = "6.4.0".to_owned();
        let mut hs = Handshake::new(SigAlgo::Ed25519, b"ver-ok", 0);
        let mut hello_ok = hello;
        let nonce = *hs.nonce();
        hello_ok.pop_sig = encode_hex(&fake_sign(
            SigAlgo::Ed25519,
            &dev.ed,
            &pop_payload(&nonce, hello_ok.role),
        ));
        let mut conn = ConnectionPskGuard::new();
        assert!(matches!(
            run_hello(&mut host, &mut hs, &hello_ok, 0, "1.1.1.1", &mut conn, true),
            HandshakeOutcome::Authenticated(_)
        ));
        let hijack = hello_ok.clone();
        let out = hs.handle_hello(
            &hijack,
            0,
            "1.1.1.1",
            &mut host.ip_guard,
            &mut host.tofu,
            &mut host.device_psk,
            &mut conn,
            &FakeVerifier,
            |_| true,
        );
        assert!(matches!(
            out,
            HandshakeOutcome::Rejected(HandshakeRejection {
                reason: JoinRejectReason::PopInvalid,
                close: true,
                ..
            })
        ));
    }

    #[test]
    fn happy_path_ed25519_and_sm2() {
        for algo in [SigAlgo::Ed25519, SigAlgo::Sm2] {
            let mut host = Host::new();
            let mut hs = Handshake::new(algo, b"happy", 1_000);
            let dev = Device::new(11, 22);
            let nonce = *hs.nonce();
            let hello = make_hello(&dev, algo, Role::Player, &nonce);
            let mut conn = ConnectionPskGuard::new();
            let out = run_hello(&mut host, &mut hs, &hello, 1_500, "2.2.2.2", &mut conn, true);
            match out {
                HandshakeOutcome::Authenticated(id) => {
                    assert_eq!(id.role, Role::Player);
                    assert_eq!(id.name, "玩家");
                    assert_eq!(id.device_id, dev.id);
                    assert_eq!(id.sig_algo, algo);
                    assert_eq!(id.device_pubkey, dev.pubkey(algo));
                    assert_eq!(id.code6.as_deref(), Some("ABCDEF"));
                }
                other => panic!("algo {algo:?} expected authenticated, got {other:?}"),
            }
            assert!(hs.is_authenticated());
            assert!(!hs.is_closed());
            assert_eq!(conn.failures(), 0);
        }
    }

    #[test]
    fn pop_invalid_variants_close_without_touching_psk_counters() {
        let dev = Device::new(3, 4);
        let ip = "3.3.3.3";
        let mut host = Host::new();

        // ① 缺失双公钥
        let mut hs = Handshake::new(SigAlgo::Ed25519, b"a", 0);
        let mut conn = ConnectionPskGuard::new();
        let mut h = make_hello(&dev, SigAlgo::Ed25519, Role::Player, hs.nonce());
        h.device_pubkeys = None;        let out = run_hello(&mut host, &mut hs, &h, 0, ip, &mut conn, true);
        assert_rejected(&out, JoinRejectReason::PopInvalid, true);
        assert!(hs.is_closed());

        // ② device_id 与双公钥不一致
        let mut hs = Handshake::new(SigAlgo::Ed25519, b"b", 0);
        let mut h = make_hello(&dev, SigAlgo::Ed25519, Role::Player, hs.nonce());
        h.device_id = Some("0".repeat(64));
        let mut conn = ConnectionPskGuard::new();
        let out = run_hello(&mut host, &mut hs, &h, 0, ip, &mut conn, true);
        assert_rejected(&out, JoinRejectReason::PopInvalid, true);

        // ③ hello.device_pubkey_algo 与挑战/套件不一致
        let mut hs = Handshake::new(SigAlgo::Sm2, b"c", 0);
        let mut h = make_hello(&dev, SigAlgo::Sm2, Role::Player, hs.nonce());
        h.device_pubkey_algo = SigAlgo::Ed25519;
        let mut conn = ConnectionPskGuard::new();
        let out = run_hello(&mut host, &mut hs, &h, 0, ip, &mut conn, true);
        assert_rejected(&out, JoinRejectReason::PopInvalid, true);

        // ④ device_pubkey 与双公钥中对应算法公钥不一致
        let mut hs = Handshake::new(SigAlgo::Ed25519, b"d", 0);
        let other = Device::new(9, 4);
        let mut h = make_hello(&dev, SigAlgo::Ed25519, Role::Player, hs.nonce());
        h.device_pubkey = encode_hex(&other.ed);
        let mut conn = ConnectionPskGuard::new();
        let out = run_hello(&mut host, &mut hs, &h, 0, ip, &mut conn, true);
        assert_rejected(&out, JoinRejectReason::PopInvalid, true);

        // ⑤ PoP 签名错误（角色被篡改）
        let mut hs = Handshake::new(SigAlgo::Ed25519, b"e", 0);
        let mut h = make_hello(&dev, SigAlgo::Ed25519, Role::Player, hs.nonce());
        h.role = Role::Spectator;
        let mut conn = ConnectionPskGuard::new();
        let out = run_hello(&mut host, &mut hs, &h, 0, ip, &mut conn, true);
        assert_rejected(&out, JoinRejectReason::PopInvalid, true);
        assert_eq!(conn.failures(), 0, "pop_invalid 不计入 PSK 失败");
        assert_eq!(host.device_psk.failures_in_cycle(&dev.id, 0), 0);

        // ⑥ 挑战过期（恰好 30 秒也算过期）
        let mut hs = Handshake::new(SigAlgo::Ed25519, b"f", 0);
        let h = make_hello(&dev, SigAlgo::Ed25519, Role::Player, hs.nonce());
        let mut conn = ConnectionPskGuard::new();
        let out = run_hello(&mut host, &mut hs, &h, 30_000, ip, &mut conn, true);
        assert_rejected(&out, JoinRejectReason::PopInvalid, true);

        // 上方 6 个负例各产生 1 次 pop_invalid；同 IP 连续满 10 次触发 5 秒连接层冷却。
        for i in 0..(IP_POP_INVALID_LIMIT as usize - 6) {
            let mut hs = Handshake::new(SigAlgo::Ed25519, format!("x{i}").as_bytes(), 0);
            let mut h = make_hello(&dev, SigAlgo::Ed25519, Role::Player, hs.nonce());
            h.pop_sig = "00".to_owned();
            let mut conn = ConnectionPskGuard::new();
            let out = run_hello(&mut host, &mut hs, &h, 0, ip, &mut conn, true);
            assert_rejected(&out, JoinRejectReason::PopInvalid, true);
        }
        assert_eq!(
            host.ip_guard.try_new_connection(ip, 0),
            Err(crate::guards::IpReject { retry_after_ms: 5_000 })
        );
        assert_eq!(
            host.ip_guard.try_new_connection(ip, 4_999),
            Err(crate::guards::IpReject { retry_after_ms: 1 })
        );
        assert_eq!(host.ip_guard.try_new_connection(ip, 5_000), Ok(()));
    }

    fn assert_rejected(out: &HandshakeOutcome, reason: JoinRejectReason, close: bool) {
        match out {
            HandshakeOutcome::Rejected(r) => {
                assert_eq!(r.reason, reason);
                assert_eq!(r.close, close);
            }
            other => panic!("expected rejected {reason:?}, got {other:?}"),
        }
    }

    #[test]
    fn tofu_binding_and_cross_suite_proof() {
        let mut host = Host::new();
        let dev = Device::new(7, 8);
        let ip = "4.4.4.4";

        // 首次 Ed25519 入房：建立 ed 公钥 ↔ device_id
        let mut hs = Handshake::new(SigAlgo::Ed25519, b"first", 0);
        let mut conn = ConnectionPskGuard::new();
        let hello = make_hello(&dev, SigAlgo::Ed25519, Role::Player, hs.nonce());
        let out = run_hello(&mut host, &mut hs, &hello, 0, ip, &mut conn, true);
        assert!(matches!(out, HandshakeOutcome::Authenticated(_)));

        // 同一 Ed25519 公钥但换 SM2 公钥 → 不同 device_id，PoP 合法但 TOFU 拒绝 device_binding_mismatch
        let evil_sm2 = Device::new(7, 99); // 同 ed 公钥、不同 sm2 公钥
        let mut hs = Handshake::new(SigAlgo::Ed25519, b"mismatch", 0);
        let hello = make_hello(&evil_sm2, SigAlgo::Ed25519, Role::Player, hs.nonce());
        let mut conn = ConnectionPskGuard::new();
        let out = run_hello(&mut host, &mut hs, &hello, 0, ip, &mut conn, true);
        assert_rejected(&out, JoinRejectReason::DeviceBindingMismatch, true);

        // 同一 device_id 改用 SM2 套件：缺 binding_proof
        let mut hs = Handshake::new(SigAlgo::Sm2, b"sm2-no-proof", 0);
        let hello = make_hello(&dev, SigAlgo::Sm2, Role::Spectator, hs.nonce());
        let mut conn = ConnectionPskGuard::new();
        let out = run_hello(&mut host, &mut hs, &hello, 0, ip, &mut conn, true);
        assert_rejected(&out, JoinRejectReason::BindingProofRequired, true);

        // 错误签名 → binding_proof_invalid
        let mut hs = Handshake::new(SigAlgo::Sm2, b"sm2-bad-proof", 0);
        let mut hello = make_hello(&dev, SigAlgo::Sm2, Role::Spectator, hs.nonce());
        let bind_msg = bind_payload(&dev.id, &dev.ed, &dev.sm2);
        hello.binding_proof = Some(BindingProof {
            ed25519_sig: encode_hex(&fake_sign(SigAlgo::Ed25519, &dev.ed, &bind_msg)),
            sm2_sig: encode_hex(&fake_sign(SigAlgo::Sm2, &evil_sm2.sm2, &bind_msg)),
        });
        let mut conn = ConnectionPskGuard::new();
        let out = run_hello(&mut host, &mut hs, &hello, 0, ip, &mut conn, true);
        assert_rejected(&out, JoinRejectReason::BindingProofInvalid, true);

        // 正确交叉签名 → 通过并记入双套件可信集合
        let mut hs = Handshake::new(SigAlgo::Sm2, b"sm2-good-proof", 0);
        let mut hello = make_hello(&dev, SigAlgo::Sm2, Role::Spectator, hs.nonce());
        hello.binding_proof = Some(BindingProof {
            ed25519_sig: encode_hex(&fake_sign(SigAlgo::Ed25519, &dev.ed, &bind_msg)),
            sm2_sig: encode_hex(&fake_sign(SigAlgo::Sm2, &dev.sm2, &bind_msg)),
        });
        let mut conn = ConnectionPskGuard::new();
        let out = run_hello(&mut host, &mut hs, &hello, 0, ip, &mut conn, true);
        match out {
            HandshakeOutcome::Authenticated(id) => {
                assert_eq!(id.sig_algo, SigAlgo::Sm2);
                assert_eq!(id.role, Role::Spectator);
            }
            other => panic!("expected authenticated, got {other:?}"),
        }

        // 已验证双套件后：再切回 Ed25519 无需重复证明
        let mut hs = Handshake::new(SigAlgo::Ed25519, b"back-ed", 0);
        let hello = make_hello(&dev, SigAlgo::Ed25519, Role::Player, hs.nonce());
        let mut conn = ConnectionPskGuard::new();
        let out = run_hello(&mut host, &mut hs, &hello, 0, ip, &mut conn, true);
        assert!(matches!(out, HandshakeOutcome::Authenticated(_)));
    }

    #[test]
    fn psk_backoff_close_device_cooldown_and_success_reset() {
        let mut host = Host::new();
        let dev = Device::new(5, 6);
        let ip = "5.5.5.5";
        let mut hs = Handshake::new(SigAlgo::Ed25519, b"psk", 0);
        let hello = make_hello(&dev, SigAlgo::Ed25519, Role::Player, hs.nonce());
        let mut conn = ConnectionPskGuard::new();
        let mut now = 0u64;

        // 前 4 次失败：1/2/4/8 秒退避，不关闭连接
        for (i, expect_retry) in [1_000u64, 2_000, 4_000, 8_000].into_iter().enumerate() {
            let out = run_hello(&mut host, &mut hs, &hello, now, ip, &mut conn, false);
            match out {
                HandshakeOutcome::Rejected(r) => {
                    assert_eq!(r.reason, JoinRejectReason::BadPsk);
                    assert_eq!(r.retry_after_ms, Some(expect_retry));
                    assert!(!r.close);
                }
                other => panic!("expected bad_psk, got {other:?}"),
            }
            assert_eq!(conn.failures(), (i + 1) as u8);
            assert!(!hs.is_closed(), "前 4 次失败不关闭连接");
            // 退避期内重试不再计失败，只返回剩余等待时间
            let early = run_hello(&mut host, &mut hs, &hello, now + expect_retry - 1, ip, &mut conn, true);
            match early {
                HandshakeOutcome::Rejected(r) => {
                    assert_eq!(r.reason, JoinRejectReason::BadPsk);
                    assert_eq!(r.retry_after_ms, Some(1));
                    assert!(!r.close);
                }
                other => panic!("expected backoff reject, got {other:?}"),
            }
            assert_eq!(conn.failures(), (i + 1) as u8, "退避期内不计新失败");
            now += expect_retry;
        }
        // 第 5 次失败：立即关闭连接，同时设备级累计满 5 触发 60 秒冷却
        let out = run_hello(&mut host, &mut hs, &hello, now, ip, &mut conn, false);
        match out {
            HandshakeOutcome::Rejected(r) => {
                assert_eq!(r.reason, JoinRejectReason::BadPsk);
                assert_eq!(r.retry_after_ms, None);
                assert!(r.close);
            }
            other => panic!("expected closed bad_psk, got {other:?}"),
        }
        assert!(conn.is_closed());
        assert!(hs.is_closed());
        assert_eq!(host.device_psk.failures_in_cycle(&dev.id, now), 5);
        assert_eq!(host.device_psk.check(&dev.id, now), Err(60_000));

        // 新连接、新握手、有效 PoP，但设备冷却中：返回 psk_rate_limited 且不调用 PSK 校验
        let mut hs2 = Handshake::new(SigAlgo::Ed25519, b"psk-new", now);
        let hello2 = make_hello(&dev, SigAlgo::Ed25519, Role::Player, hs2.nonce());
        let mut conn2 = ConnectionPskGuard::new();
        let out = hs2.handle_hello(
            &hello2,
            now,
            ip,
            &mut host.ip_guard,
            &mut host.tofu,
            &mut host.device_psk,
            &mut conn2,
            &FakeVerifier,
            |_| panic!("冷却期间不应进入 PSK 校验"),
        );
        match out {
            HandshakeOutcome::Rejected(r) => {
                assert_eq!(r.reason, JoinRejectReason::PskRateLimited);
                assert_eq!(r.retry_after_ms, Some(60_000));
                assert!(r.close);
            }
            other => panic!("expected psk_rate_limited, got {other:?}"),
        }
        assert_eq!(host.device_psk.failures_in_cycle(&dev.id, now), 5, "冷却拒绝不增加失败次数");

        // 60 秒冷却结束：正确 PSK 认证成功并清零设备累计
        let after = now + 60_000;
        let mut hs3 = Handshake::new(SigAlgo::Ed25519, b"psk-ok", after);
        let hello3 = make_hello(&dev, SigAlgo::Ed25519, Role::Player, hs3.nonce());
        let mut conn3 = ConnectionPskGuard::new();
        let out = run_hello(&mut host, &mut hs3, &hello3, after, ip, &mut conn3, true);
        assert!(matches!(out, HandshakeOutcome::Authenticated(_)));
        assert_eq!(host.device_psk.failures_in_cycle(&dev.id, after), 0);
        assert_eq!(host.device_psk.check(&dev.id, after), Ok(()));
    }
}
