//! 玩家/观战邀请票据、手动短串与一键链接（纯离线，可注入时钟/熵）。
//!
//! 对应方案 §5.4 / §6.2 / §6.3 / §11：
//! - 票据由主机按房间加密套件对应的设备私钥签名（标准套件 Ed25519，国密套件 SM2）；
//!   签名原文 `snake-invite-v1\0schema\0ticket_id\0role\0code6\0expires_at_ms(8B 大端)`；
//! - `InvitePayload` 绑定 `ticket_id`、角色、6 位房间号/观战码、过期时间；
//! - 玩家票据一次性（首次成功加入后消耗，口令错误等失败尝试不消耗）；观战票据在有效期内可重复使用；
//! - 手动短串：`SNK-S <P|S> <6位码> <短票据> <房间口令>`（短票据 6~8 位 ASCII 字母数字；生成时用 8 位
//!   并排除易混淆的 `0/O/1/I`）；
//! - 一键链接：`snake-ss://invite?ticket=<snkt1:hex(JSON)>&code=<6位码>&role=<P|S>`。
//!   链接当前只携带签名票据与码/角色，**不携带口令密文**（`pw_enc` 待房间临时票据密钥接入后补充；
//!   打开链接后仍需按规则卡输入口令确认）；未知查询参数会被忽略，便于后续扩展 `pw_enc`。
//! - 有效期 TTL 60~3600 秒（默认 600 秒），房间销毁后 `InviteBook` 丢弃即全部失效。

use crate::crypto::{CryptoError, DeviceIdentity, verify_signature};
use crate::rules::{CODE_ALPHABET, validate_code, validate_psk};
use crate::{Role, SigAlgo};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;

pub const INVITE_SCHEMA: &str = "snake-invite/1";
pub const INVITE_SIGN_DOMAIN: &[u8] = b"snake-invite-v1";
pub const INVITE_TTL_MIN_SEC: u64 = 60;
pub const INVITE_TTL_MAX_SEC: u64 = 3600;
pub const INVITE_TTL_DEFAULT_SEC: u64 = 600;
pub const SHORT_TICKET_MIN_LEN: usize = 6;
pub const SHORT_TICKET_MAX_LEN: usize = 8;
pub const SHORT_TICKET_LEN: usize = 8;
pub const SHORT_STRING_PREFIX: &str = "SNK-S";
pub const TOKEN_PREFIX: &str = "snkt1:";
pub const INVITE_LINK_PREFIX: &str = "snake-ss://invite?";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InviteError {
    InvalidTtl,
    TimeOverflow,
    InvalidCode,
    InvalidPsk,
    InvalidShortTicket,
    InvalidShortString,
    InvalidToken,
    InvalidLink,
    InvalidSignature,
    SchemaMismatch,
    RoleMismatch,
    CodeMismatch,
    Expired,
    Used,
    NotIssued,
    Crypto(CryptoError),
}

impl From<CryptoError> for InviteError {
    fn from(value: CryptoError) -> Self {
        InviteError::Crypto(value)
    }
}

impl fmt::Display for InviteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            InviteError::InvalidTtl => "邀请有效期必须是 60~3600 秒",
            InviteError::TimeOverflow => "邀请过期时间计算溢出",
            InviteError::InvalidCode => "6 位房间号/观战码格式无效",
            InviteError::InvalidPsk => "房间口令格式无效",
            InviteError::InvalidShortTicket => "短票据格式无效（应为 6~8 位字母数字）",
            InviteError::InvalidShortString => "手动短串格式无效",
            InviteError::InvalidToken => "邀请票据令牌格式无效",
            InviteError::InvalidLink => "一键邀请链接格式无效",
            InviteError::InvalidSignature => "邀请票据签名验证失败",
            InviteError::SchemaMismatch => "邀请票据版本不匹配",
            InviteError::RoleMismatch => "邀请票据角色不匹配",
            InviteError::CodeMismatch => "邀请票据房间号/观战码不匹配",
            InviteError::Expired => "邀请票据已过期",
            InviteError::Used => "玩家邀请票据已被使用",
            InviteError::NotIssued => "邀请票据不是本房间签发的",
            InviteError::Crypto(_) => "邀请票据签名/随机数生成失败",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for InviteError {}

/// 签名票据的载荷（同时用于绑定玩家一次性/观战可复用语义）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitePayload {
    pub schema: String,
    pub ticket_id: String,
    pub role: Role,
    pub code6: String,
    pub expires_at_ms: u64,
}

impl InvitePayload {
    /// 观战票据有效期内可复用；玩家票据一次性。
    pub fn is_reusable(&self) -> bool {
        self.role == Role::Spectator
    }
}

/// 主机签名的完整邀请票据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedInviteTicket {
    pub payload: InvitePayload,
    pub sig_algo: SigAlgo,
    /// 主机当前套件公钥（hex）。
    pub signer_pubkey: String,
    /// 对 `invite_signing_bytes(payload)` 的签名（hex）。
    pub signature: String,
}

/// 主机侧票据检查结果（不消耗次数；成功发出 `welcome` 后再调用 [`InviteBook::consume`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteClaim {
    ticket_id: String,
    short_ticket: String,
    role: Role,
    code6: String,
    expires_at_ms: u64,
    reusable: bool,
    via_signed_token: bool,
}

impl InviteClaim {
    pub fn ticket_id(&self) -> &str {
        &self.ticket_id
    }

    pub fn short_ticket(&self) -> &str {
        &self.short_ticket
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn code6(&self) -> &str {
        &self.code6
    }

    pub fn expires_at_ms(&self) -> u64 {
        self.expires_at_ms
    }

    pub fn reusable(&self) -> bool {
        self.reusable
    }

    /// 本次校验使用的是签名令牌（true）还是短票据（false）。
    pub fn via_signed_token(&self) -> bool {
        self.via_signed_token
    }
}

/// 手动短串解析结果（Debug 会隐藏口令）。
#[derive(Clone, PartialEq, Eq)]
pub struct ShortInvite {
    pub role: Role,
    pub code6: String,
    pub short_ticket: String,
    pub psk: String,
}

impl fmt::Debug for ShortInvite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShortInvite")
            .field("role", &self.role)
            .field("code6", &self.code6)
            .field("short_ticket", &self.short_ticket)
            .field("psk", &"<redacted>")
            .finish()
    }
}

impl fmt::Display for ShortInvite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{SHORT_STRING_PREFIX} {} {} {} {}",
            role_short_code(self.role),
            self.code6,
            self.short_ticket,
            self.psk
        )
    }
}

impl ShortInvite {
    /// 解析 `SNK-S <P|S> <6位码> <短票据> <房间口令>`（允许首尾/中间多余空白）。
    pub fn parse(input: &str) -> Result<Self, InviteError> {
        let parts: Vec<&str> = input.split_whitespace().collect();
        if parts.len() != 5 || parts[0] != SHORT_STRING_PREFIX {
            return Err(InviteError::InvalidShortString);
        }
        let role = parse_role_short_code(parts[1]).ok_or(InviteError::InvalidShortString)?;
        let code6 = parts[2];
        if !validate_code(code6) {
            return Err(InviteError::InvalidCode);
        }
        let short_ticket = parts[3];
        if !valid_short_ticket_format(short_ticket) {
            return Err(InviteError::InvalidShortTicket);
        }
        let psk = parts[4];
        if validate_psk(psk).is_err() {
            return Err(InviteError::InvalidPsk);
        }
        Ok(Self {
            role,
            code6: code6.to_owned(),
            short_ticket: short_ticket.to_owned(),
            psk: psk.to_owned(),
        })
    }
}

impl std::str::FromStr for ShortInvite {
    type Err = InviteError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// 一键链接解析结果（不包含口令；口令仍需用户输入/后续 `pw_enc`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedInviteLink {
    pub role: Role,
    pub code6: String,
    pub ticket_ref: String,
}

/// 主机签发结果（Debug 隐藏含口令的短串）。
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedInvite {
    pub short_ticket: String,
    pub signed: SignedInviteTicket,
    /// 手动短串（含明文口令，按方案仅适合可信渠道传递）。
    pub short_string: String,
    /// 一键链接（签名票据 + 码 + 角色，不含口令密文）。
    pub link: String,
}

impl fmt::Debug for IssuedInvite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedInvite")
            .field("short_ticket", &self.short_ticket)
            .field("signed", &self.signed)
            .field("short_string", &"<redacted>")
            .field("link", &self.link)
            .finish()
    }
}

impl IssuedInvite {
    pub fn role(&self) -> Role {
        self.signed.payload.role
    }

    pub fn code6(&self) -> &str {
        &self.signed.payload.code6
    }

    pub fn expires_at_ms(&self) -> u64 {
        self.signed.payload.expires_at_ms
    }

    pub fn reusable(&self) -> bool {
        self.signed.payload.is_reusable()
    }

    /// 用于 `hello.invite_ticket` 的完整签名令牌。
    pub fn token(&self) -> String {
        encode_signed_token(&self.signed)
    }
}

/// 主机侧已签发邀请账本；房间销毁时整体丢弃即可让全部邀请失效。
#[derive(Debug, Default)]
pub struct InviteBook {
    by_short: HashMap<String, StoredInvite>,
    by_id: HashMap<String, String>,
}

#[derive(Debug)]
struct StoredInvite {
    signed: SignedInviteTicket,
    short_ticket: String,
    used: bool,
}

impl InviteBook {
    pub fn new() -> Self {
        Self::default()
    }

    /// 用系统 CSPRNG 签发邀请。
    #[allow(clippy::too_many_arguments)]
    pub fn issue(
        &mut self,
        identity: &DeviceIdentity,
        algo: SigAlgo,
        role: Role,
        code6: &str,
        psk: &str,
        now_ms: u64,
        ttl_sec: u64,
    ) -> Result<IssuedInvite, InviteError> {
        let mut entropy = [0u8; 32];
        getrandom::fill(&mut entropy).map_err(|_| InviteError::Crypto(CryptoError::Rng))?;
        self.issue_with_entropy(identity, algo, role, code6, psk, now_ms, ttl_sec, &entropy)
    }

    /// 用调用方提供的熵签发邀请（同一熵+同一账本状态可复现，用于测试）。
    #[allow(clippy::too_many_arguments)]
    pub fn issue_with_entropy(
        &mut self,
        identity: &DeviceIdentity,
        algo: SigAlgo,
        role: Role,
        code6: &str,
        psk: &str,
        now_ms: u64,
        ttl_sec: u64,
        entropy: &[u8],
    ) -> Result<IssuedInvite, InviteError> {
        if !(INVITE_TTL_MIN_SEC..=INVITE_TTL_MAX_SEC).contains(&ttl_sec) {
            return Err(InviteError::InvalidTtl);
        }
        if !validate_code(code6) {
            return Err(InviteError::InvalidCode);
        }
        if validate_psk(psk).is_err() {
            return Err(InviteError::InvalidPsk);
        }
        let ttl_ms = ttl_sec.checked_mul(1000).ok_or(InviteError::TimeOverflow)?;
        let expires_at_ms = now_ms
            .checked_add(ttl_ms)
            .ok_or(InviteError::TimeOverflow)?;

        let mut counter = 0u32;
        let (ticket_id, short_ticket) = loop {
            let ticket_id = derive_ticket_id(entropy, counter);
            let short_ticket = derive_short_ticket(entropy, counter);
            if !self.by_short.contains_key(&short_ticket) && !self.by_id.contains_key(&ticket_id) {
                break (ticket_id, short_ticket);
            }
            counter = counter.checked_add(1).ok_or(InviteError::TimeOverflow)?;
        };

        let payload = InvitePayload {
            schema: INVITE_SCHEMA.to_owned(),
            ticket_id,
            role,
            code6: code6.to_owned(),
            expires_at_ms,
        };
        let signed = sign_invite_ticket(identity, algo, &payload)?;

        let short_invite = ShortInvite {
            role,
            code6: code6.to_owned(),
            short_ticket: short_ticket.clone(),
            psk: psk.to_owned(),
        };
        let short_string = short_invite.to_string();
        let link = build_invite_link(role, code6, &signed);

        self.by_id
            .insert(payload.ticket_id.clone(), short_ticket.clone());
        self.by_short.insert(
            short_ticket.clone(),
            StoredInvite {
                signed: signed.clone(),
                short_ticket: short_ticket.clone(),
                used: false,
            },
        );

        Ok(IssuedInvite {
            short_ticket,
            signed,
            short_string,
            link,
        })
    }

    /// 检查票据（短票据或签名令牌）是否可入房；**不消耗次数**。
    ///
    /// 调用方在口令、席位、可见性等全部通过并真正发出 `welcome` 后，再调用 [`Self::consume`]。
    pub fn check(
        &self,
        invite_ref: &str,
        role: Role,
        code6: &str,
        now_ms: u64,
        expected_algo: SigAlgo,
        host_pubkey_hex: &str,
    ) -> Result<InviteClaim, InviteError> {
        let (stored, via_signed_token) = if invite_ref.starts_with(TOKEN_PREFIX) {
            let supplied = decode_signed_token(invite_ref)?;
            verify_signed_ticket(&supplied, expected_algo, host_pubkey_hex)?;
            let Some(short_ticket) = self.by_id.get(&supplied.payload.ticket_id) else {
                return Err(InviteError::NotIssued);
            };
            let Some(stored) = self.by_short.get(short_ticket) else {
                return Err(InviteError::NotIssued);
            };
            if stored.signed.payload != supplied.payload || stored.short_ticket != *short_ticket {
                return Err(InviteError::InvalidToken);
            }
            (stored, true)
        } else {
            if !valid_short_ticket_format(invite_ref) {
                return Err(InviteError::InvalidShortTicket);
            }
            let Some(stored) = self.by_short.get(invite_ref) else {
                return Err(InviteError::NotIssued);
            };
            // 防御性复验已存签名，避免账本记录被内部错误污染。
            verify_signed_ticket(&stored.signed, expected_algo, host_pubkey_hex)?;
            (stored, false)
        };

        let payload = &stored.signed.payload;
        if payload.schema != INVITE_SCHEMA {
            return Err(InviteError::SchemaMismatch);
        }
        if payload.role != role {
            return Err(InviteError::RoleMismatch);
        }
        if payload.code6 != code6 {
            return Err(InviteError::CodeMismatch);
        }
        if now_ms >= payload.expires_at_ms {
            return Err(InviteError::Expired);
        }
        let reusable = payload.is_reusable();
        if stored.used && !reusable {
            return Err(InviteError::Used);
        }
        Ok(InviteClaim {
            ticket_id: payload.ticket_id.clone(),
            short_ticket: stored.short_ticket.clone(),
            role: payload.role,
            code6: payload.code6.clone(),
            expires_at_ms: payload.expires_at_ms,
            reusable,
            via_signed_token,
        })
    }

    /// 成功加入/转职后消耗票据：玩家票据标记已用；观战票据不消耗次数但仍校验过期。
    pub fn consume(&mut self, claim: &InviteClaim, now_ms: u64) -> Result<(), InviteError> {
        let Some(stored) = self.by_short.get_mut(&claim.short_ticket) else {
            return Err(InviteError::NotIssued);
        };
        if stored.signed.payload.ticket_id != claim.ticket_id
            || stored.signed.payload.code6 != claim.code6
            || stored.signed.payload.role != claim.role
        {
            return Err(InviteError::InvalidToken);
        }
        if now_ms >= stored.signed.payload.expires_at_ms {
            return Err(InviteError::Expired);
        }
        let reusable = stored.signed.payload.is_reusable();
        if stored.used && !reusable {
            return Err(InviteError::Used);
        }
        if !reusable {
            stored.used = true;
        }
        Ok(())
    }

    /// 查询某短票据是否已消耗（未知短票据返回 `None`）。
    pub fn is_used(&self, short_ticket: &str) -> Option<bool> {
        self.by_short
            .get(short_ticket)
            .map(|stored| stored.used && !stored.signed.payload.is_reusable())
    }

    pub fn len(&self) -> usize {
        self.by_short.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_short.is_empty()
    }
}

/// 角色对应的短串字符（P=玩家，S=观众）。
pub fn role_short_code(role: Role) -> &'static str {
    match role {
        Role::Player => "P",
        Role::Spectator => "S",
    }
}

pub fn parse_role_short_code(raw: &str) -> Option<Role> {
    match raw {
        "P" => Some(Role::Player),
        "S" => Some(Role::Spectator),
        _ => None,
    }
}

/// 校验短票据格式：6~8 位 ASCII 字母数字（手动短串/`hello.invite_ticket` 的短票据形态）。
pub fn valid_short_ticket_format(s: &str) -> bool {
    (SHORT_TICKET_MIN_LEN..=SHORT_TICKET_MAX_LEN).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// 票据签名原文（域分离 + 定界符 + 过期时间大端 8 字节）。
pub fn invite_signing_bytes(payload: &InvitePayload) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + payload.code6.len() + payload.ticket_id.len());
    out.extend_from_slice(INVITE_SIGN_DOMAIN);
    out.push(0);
    out.extend_from_slice(payload.schema.as_bytes());
    out.push(0);
    out.extend_from_slice(payload.ticket_id.as_bytes());
    out.push(0);
    out.extend_from_slice(payload.role.as_str().as_bytes());
    out.push(0);
    out.extend_from_slice(payload.code6.as_bytes());
    out.push(0);
    out.extend_from_slice(&payload.expires_at_ms.to_be_bytes());
    out
}

/// 使用主机设备身份按房间套件签名邀请票据。
pub fn sign_invite_ticket(
    identity: &DeviceIdentity,
    algo: SigAlgo,
    payload: &InvitePayload,
) -> Result<SignedInviteTicket, InviteError> {
    let keys = identity.public_keys();
    let pubkey = match algo {
        SigAlgo::Ed25519 => keys.ed25519.to_vec(),
        SigAlgo::Sm2 => keys.sm2.clone(),
    };
    let message = invite_signing_bytes(payload);
    let signature = identity.sign(algo, &message)?;
    Ok(SignedInviteTicket {
        payload: payload.clone(),
        sig_algo: algo,
        signer_pubkey: encode_hex(&pubkey),
        signature: encode_hex(&signature),
    })
}

/// 验证签名票据的版本、套件、签名者公钥与签名。
pub fn verify_signed_ticket(
    ticket: &SignedInviteTicket,
    expected_algo: SigAlgo,
    host_pubkey_hex: &str,
) -> Result<(), InviteError> {
    if ticket.payload.schema != INVITE_SCHEMA {
        return Err(InviteError::SchemaMismatch);
    }
    if !validate_code(&ticket.payload.code6) {
        return Err(InviteError::InvalidCode);
    }
    if !valid_hex(&ticket.payload.ticket_id) {
        return Err(InviteError::InvalidToken);
    }
    if ticket.sig_algo != expected_algo {
        return Err(InviteError::InvalidSignature);
    }
    let Some(signer_pubkey) = decode_hex(&ticket.signer_pubkey) else {
        return Err(InviteError::InvalidSignature);
    };
    let Some(expected_pubkey) = decode_hex(host_pubkey_hex) else {
        return Err(InviteError::InvalidSignature);
    };
    if signer_pubkey != expected_pubkey {
        return Err(InviteError::InvalidSignature);
    }
    let Some(signature) = decode_hex(&ticket.signature) else {
        return Err(InviteError::InvalidSignature);
    };
    let message = invite_signing_bytes(&ticket.payload);
    if verify_signature(expected_algo, &expected_pubkey, &message, &signature) {
        Ok(())
    } else {
        Err(InviteError::InvalidSignature)
    }
}

/// 把签名票据编码为可放入 `hello.invite_ticket` / 链接参数的令牌：`snkt1:<hex(JSON)>`。
pub fn encode_signed_token(ticket: &SignedInviteTicket) -> String {
    let json = serde_json::to_vec(ticket).expect("SignedInviteTicket serialization cannot fail");
    format!("{TOKEN_PREFIX}{}", encode_hex(&json))
}

/// 解码 `snkt1:<hex(JSON)>`；只解析结构，不验证签名（由 [`InviteBook::check`] 验证）。
pub fn decode_signed_token(token: &str) -> Result<SignedInviteTicket, InviteError> {
    let Some(hex) = token.strip_prefix(TOKEN_PREFIX) else {
        return Err(InviteError::InvalidToken);
    };
    let bytes = decode_hex(hex).ok_or(InviteError::InvalidToken)?;
    let ticket: SignedInviteTicket =
        serde_json::from_slice(&bytes).map_err(|_| InviteError::InvalidToken)?;
    Ok(ticket)
}

/// 构造一键邀请链接（不含口令密文）。
pub fn build_invite_link(role: Role, code6: &str, ticket: &SignedInviteTicket) -> String {
    format!(
        "{INVITE_LINK_PREFIX}ticket={}&code={}&role={}",
        encode_signed_token(ticket),
        code6,
        role_short_code(role)
    )
}

/// 解析一键邀请链接，校验码/角色并与票据载荷交叉核对（签名由后续 [`InviteBook::check`] 验证）。
pub fn parse_invite_link(link: &str) -> Result<ParsedInviteLink, InviteError> {
    let Some(query) = link.strip_prefix(INVITE_LINK_PREFIX) else {
        return Err(InviteError::InvalidLink);
    };
    let mut ticket_ref = None;
    let mut code6 = None;
    let mut role_raw = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(InviteError::InvalidLink);
        };
        match key {
            "ticket" => ticket_ref = Some(value.to_owned()),
            "code" => code6 = Some(value.to_owned()),
            "role" => role_raw = Some(value.to_owned()),
            // 预留 `pw_enc` 等后续参数，当前忽略。
            _ => {}
        }
    }
    let ticket_ref = ticket_ref.ok_or(InviteError::InvalidLink)?;
    let code6 = code6.ok_or(InviteError::InvalidLink)?;
    let role = parse_role_short_code(role_raw.as_deref().ok_or(InviteError::InvalidLink)?)
        .ok_or(InviteError::InvalidLink)?;
    if !validate_code(&code6) {
        return Err(InviteError::InvalidCode);
    }
    let ticket = decode_signed_token(&ticket_ref).map_err(|_| InviteError::InvalidLink)?;
    if ticket.payload.role != role {
        return Err(InviteError::RoleMismatch);
    }
    if ticket.payload.code6 != code6 {
        return Err(InviteError::CodeMismatch);
    }
    Ok(ParsedInviteLink {
        role,
        code6,
        ticket_ref,
    })
}

fn derive_ticket_id(entropy: &[u8], salt: u32) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"snake-invite-id-v1");
    hasher.update(entropy);
    hasher.update(salt.to_le_bytes());
    let digest = hasher.finalize();
    encode_hex(&digest[..16])
}

fn derive_short_ticket(entropy: &[u8], salt: u32) -> String {
    let alphabet = CODE_ALPHABET.as_bytes();
    let limit = 256 - (256 % alphabet.len());
    let mut out = String::with_capacity(SHORT_TICKET_LEN);
    let mut counter = 0u32;
    'outer: loop {
        let mut hasher = Sha256::new();
        hasher.update(b"snake-invite-short-v1");
        hasher.update(entropy);
        hasher.update(salt.to_le_bytes());
        hasher.update(counter.to_le_bytes());
        let block = hasher.finalize();
        for &b in block.iter() {
            if (b as usize) < limit {
                out.push(alphabet[b as usize % alphabet.len()] as char);
                if out.len() == SHORT_TICKET_LEN {
                    break 'outer;
                }
            }
        }
        counter = counter.wrapping_add(1);
    }
    out
}

fn valid_hex(s: &str) -> bool {
    !s.is_empty() && s.len() % 2 == 0 && s.bytes().all(|b| b.is_ascii_hexdigit())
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
    for [hi, lo] in bytes.as_chunks::<2>().0 {
        out.push((hex_val(*hi)? << 4) | hex_val(*lo)?);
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

    const NOW: u64 = 1_000_000;
    const CODE: &str = "ABCDEF";
    const SPECTATOR_CODE: &str = "GHJKLM";
    const PSK: &str = "AB12CD";

    fn host_keys(identity: &DeviceIdentity, algo: SigAlgo) -> String {
        let keys = identity.public_keys();
        match algo {
            SigAlgo::Ed25519 => encode_hex(&keys.ed25519),
            SigAlgo::Sm2 => encode_hex(&keys.sm2),
        }
    }

    #[test]
    fn payload_signature_verifies_and_rejects_tamper() {
        let identity = DeviceIdentity::generate().unwrap();
        for algo in [SigAlgo::Ed25519, SigAlgo::Sm2] {
            let payload = InvitePayload {
                schema: INVITE_SCHEMA.to_owned(),
                ticket_id: "0123456789abcdef0123456789abcdef".to_owned(),
                role: Role::Player,
                code6: CODE.to_owned(),
                expires_at_ms: NOW + 600_000,
            };
            let signed = sign_invite_ticket(&identity, algo, &payload).unwrap();
            let host_pk = host_keys(&identity, algo);
            assert!(verify_signed_ticket(&signed, algo, &host_pk).is_ok());

            // 错误公钥 / 错误套件被拒
            let other = DeviceIdentity::generate().unwrap();
            assert_eq!(
                verify_signed_ticket(&signed, algo, &host_keys(&other, algo)),
                Err(InviteError::InvalidSignature)
            );
            let other_algo = match algo {
                SigAlgo::Ed25519 => SigAlgo::Sm2,
                SigAlgo::Sm2 => SigAlgo::Ed25519,
            };
            assert_eq!(
                verify_signed_ticket(&signed, other_algo, &host_pk),
                Err(InviteError::InvalidSignature)
            );

            // 篡改载荷字段被拒
            let mut tampered = signed.clone();
            tampered.payload.code6 = SPECTATOR_CODE.to_owned();
            assert_eq!(
                verify_signed_ticket(&tampered, algo, &host_pk),
                Err(InviteError::InvalidSignature)
            );
            let mut tampered = signed.clone();
            tampered.payload.expires_at_ms += 1;
            assert_eq!(
                verify_signed_ticket(&tampered, algo, &host_pk),
                Err(InviteError::InvalidSignature)
            );
            let mut tampered = signed.clone();
            tampered.payload.role = Role::Spectator;
            assert_eq!(
                verify_signed_ticket(&tampered, algo, &host_pk),
                Err(InviteError::InvalidSignature)
            );
            let mut tampered = signed;
            tampered.payload.schema = "snake-invite/2".to_owned();
            assert_eq!(
                verify_signed_ticket(&tampered, algo, &host_pk),
                Err(InviteError::SchemaMismatch)
            );
        }
    }

    #[test]
    fn issue_short_string_and_link_roundtrip() {
        let identity = DeviceIdentity::generate().unwrap();
        let mut book = InviteBook::new();
        let issued = book
            .issue_with_entropy(
                &identity,
                SigAlgo::Ed25519,
                Role::Player,
                CODE,
                PSK,
                NOW,
                600,
                b"invite-entropy-1",
            )
            .unwrap();

        assert_eq!(issued.role(), Role::Player);
        assert_eq!(issued.code6(), CODE);
        assert_eq!(issued.expires_at_ms(), NOW + 600_000);
        assert!(!issued.reusable());
        assert_eq!(issued.short_ticket.len(), SHORT_TICKET_LEN);
        assert!(
            issued
                .short_ticket
                .bytes()
                .all(|b| CODE_ALPHABET.as_bytes().contains(&b))
        );
        assert_eq!(
            issued.short_string,
            format!("SNK-S P {CODE} {} {PSK}", issued.short_ticket)
        );

        let parsed = ShortInvite::parse(&issued.short_string).unwrap();
        assert_eq!(parsed.role, Role::Player);
        assert_eq!(parsed.code6, CODE);
        assert_eq!(parsed.short_ticket, issued.short_ticket);
        assert_eq!(parsed.psk, PSK);
        assert!(!format!("{parsed:?}").contains(PSK));
        assert!(!format!("{issued:?}").contains(PSK));

        let parsed_link = parse_invite_link(&issued.link).unwrap();
        assert_eq!(parsed_link.role, Role::Player);
        assert_eq!(parsed_link.code6, CODE);
        assert_eq!(parsed_link.ticket_ref, issued.token());

        let host_pk = host_keys(&identity, SigAlgo::Ed25519);
        // 短票据与签名令牌都能通过检查
        let c1 = book
            .check(
                &issued.short_ticket,
                Role::Player,
                CODE,
                NOW + 1,
                SigAlgo::Ed25519,
                &host_pk,
            )
            .unwrap();
        assert!(!c1.via_signed_token());
        assert_eq!(c1.short_ticket(), issued.short_ticket);
        let c2 = book
            .check(
                &issued.token(),
                Role::Player,
                CODE,
                NOW + 1,
                SigAlgo::Ed25519,
                &host_pk,
            )
            .unwrap();
        assert!(c2.via_signed_token());
        assert_eq!(c1.ticket_id(), c2.ticket_id());

        // 同熵同账本再次签发得到相同票据；不同熵不同
        let mut book2 = InviteBook::new();
        let again = book2
            .issue_with_entropy(
                &identity,
                SigAlgo::Ed25519,
                Role::Player,
                CODE,
                PSK,
                NOW,
                600,
                b"invite-entropy-1",
            )
            .unwrap();
        assert_eq!(again, issued);
        let other = book2
            .issue_with_entropy(
                &identity,
                SigAlgo::Ed25519,
                Role::Player,
                CODE,
                PSK,
                NOW,
                600,
                b"invite-entropy-2",
            )
            .unwrap();
        assert_ne!(other.short_ticket, issued.short_ticket);
        assert_eq!(book2.len(), 2);
    }

    #[test]
    fn player_ticket_is_one_time_and_spectator_ticket_is_reusable() {
        let identity = DeviceIdentity::generate().unwrap();
        let mut book = InviteBook::new();
        let algo = SigAlgo::Ed25519;
        let host_pk = host_keys(&identity, algo);

        let player = book
            .issue_with_entropy(&identity, algo, Role::Player, CODE, PSK, NOW, 600, b"p")
            .unwrap();
        let claim = book
            .check(
                &player.short_ticket,
                Role::Player,
                CODE,
                NOW + 10,
                algo,
                &host_pk,
            )
            .unwrap();
        book.consume(&claim, NOW + 10).unwrap();
        assert_eq!(book.is_used(&player.short_ticket), Some(true));
        assert_eq!(
            book.check(
                &player.short_ticket,
                Role::Player,
                CODE,
                NOW + 11,
                algo,
                &host_pk
            ),
            Err(InviteError::Used)
        );
        // 签名令牌形态同样被拦
        assert_eq!(
            book.check(
                &player.token(),
                Role::Player,
                CODE,
                NOW + 11,
                algo,
                &host_pk
            ),
            Err(InviteError::Used)
        );
        assert_eq!(book.consume(&claim, NOW + 11), Err(InviteError::Used));

        // 观战票据有效期内可重复检查/消耗
        let spec = book
            .issue_with_entropy(
                &identity,
                algo,
                Role::Spectator,
                SPECTATOR_CODE,
                PSK,
                NOW,
                60,
                b"s",
            )
            .unwrap();
        assert!(spec.reusable());
        for offset in [0u64, 10, 59_999] {
            let c = book
                .check(
                    &spec.short_ticket,
                    Role::Spectator,
                    SPECTATOR_CODE,
                    NOW + offset,
                    algo,
                    &host_pk,
                )
                .unwrap();
            assert!(c.reusable());
            book.consume(&c, NOW + offset).unwrap();
        }
        assert_eq!(book.is_used(&spec.short_ticket), Some(false));
        // 过期边界 now == expires_at_ms 即过期
        assert_eq!(
            book.check(
                &spec.short_ticket,
                Role::Spectator,
                SPECTATOR_CODE,
                NOW + 60_000,
                algo,
                &host_pk
            ),
            Err(InviteError::Expired)
        );
    }

    #[test]
    fn check_rejects_wrong_role_code_expiry_and_foreign_key() {
        let identity = DeviceIdentity::generate().unwrap();
        let other = DeviceIdentity::generate().unwrap();
        let mut book = InviteBook::new();
        let algo = SigAlgo::Sm2;
        let host_pk = host_keys(&identity, algo);
        let issued = book
            .issue_with_entropy(&identity, algo, Role::Player, CODE, PSK, NOW, 600, b"r")
            .unwrap();

        assert_eq!(
            book.check(
                &issued.short_ticket,
                Role::Spectator,
                CODE,
                NOW + 1,
                algo,
                &host_pk
            ),
            Err(InviteError::RoleMismatch)
        );
        assert_eq!(
            book.check(
                &issued.short_ticket,
                Role::Player,
                SPECTATOR_CODE,
                NOW + 1,
                algo,
                &host_pk
            ),
            Err(InviteError::CodeMismatch)
        );
        assert_eq!(
            book.check(
                &issued.short_ticket,
                Role::Player,
                CODE,
                NOW + 600_000,
                algo,
                &host_pk
            ),
            Err(InviteError::Expired)
        );
        assert_eq!(
            book.check(
                &issued.short_ticket,
                Role::Player,
                CODE,
                NOW + 1,
                algo,
                &host_keys(&other, algo)
            ),
            Err(InviteError::InvalidSignature)
        );
        assert_eq!(
            book.check(
                &issued.short_ticket,
                Role::Player,
                CODE,
                NOW + 1,
                SigAlgo::Ed25519,
                &host_pk
            ),
            Err(InviteError::InvalidSignature)
        );

        // 篡改签名令牌载荷后签名失效
        let mut ticket = issued.signed.clone();
        ticket.payload.expires_at_ms += 1;
        let forged_token = encode_signed_token(&ticket);
        assert_eq!(
            book.check(&forged_token, Role::Player, CODE, NOW + 1, algo, &host_pk),
            Err(InviteError::InvalidSignature)
        );

        // 过期后 consume 也被拒
        let claim = book
            .check(
                &issued.short_ticket,
                Role::Player,
                CODE,
                NOW + 1,
                algo,
                &host_pk,
            )
            .unwrap();
        assert_eq!(
            book.consume(&claim, NOW + 600_000),
            Err(InviteError::Expired)
        );
        assert_eq!(book.is_used(&issued.short_ticket), Some(false));
    }

    #[test]
    fn ttl_bounds_code_and_psk_are_validated() {
        let identity = DeviceIdentity::generate().unwrap();
        let mut book = InviteBook::new();
        let algo = SigAlgo::Ed25519;
        for bad_ttl in [0, 59, 3601, u64::MAX] {
            assert_eq!(
                book.issue_with_entropy(
                    &identity,
                    algo,
                    Role::Player,
                    CODE,
                    PSK,
                    NOW,
                    bad_ttl,
                    b"x"
                ),
                Err(InviteError::InvalidTtl)
            );
        }
        assert_eq!(
            book.issue_with_entropy(&identity, algo, Role::Player, "ABCDE0", PSK, NOW, 600, b"x"),
            Err(InviteError::InvalidCode)
        );
        assert_eq!(
            book.issue_with_entropy(
                &identity,
                algo,
                Role::Player,
                CODE,
                "12 456",
                NOW,
                600,
                b"x"
            ),
            Err(InviteError::InvalidPsk)
        );
        assert_eq!(
            book.issue_with_entropy(&identity, algo, Role::Player, CODE, PSK, u64::MAX, 60, b"x"),
            Err(InviteError::TimeOverflow)
        );
        // 边界 60 / 3600 均合法
        let min = book
            .issue_with_entropy(&identity, algo, Role::Player, CODE, PSK, NOW, 60, b"min")
            .unwrap();
        assert_eq!(min.expires_at_ms(), NOW + 60_000);
        let max = book
            .issue_with_entropy(
                &identity,
                algo,
                Role::Spectator,
                SPECTATOR_CODE,
                PSK,
                NOW,
                3600,
                b"max",
            )
            .unwrap();
        assert_eq!(max.expires_at_ms(), NOW + 3_600_000);
    }

    #[test]
    fn short_string_and_link_reject_malformed_input() {
        assert_eq!(
            ShortInvite::parse("BAD P ABCDEF ABCDEFGH AB12CD"),
            Err(InviteError::InvalidShortString)
        );
        assert_eq!(
            ShortInvite::parse("SNK-S p ABCDEF ABCDEFGH AB12CD"),
            Err(InviteError::InvalidShortString)
        );
        assert_eq!(
            ShortInvite::parse("SNK-S P ABCDE0 ABCDEFGH AB12CD"),
            Err(InviteError::InvalidCode)
        );
        assert_eq!(
            ShortInvite::parse("SNK-S P ABCDEF ABCDE AB12CD"),
            Err(InviteError::InvalidShortTicket)
        );
        assert_eq!(
            ShortInvite::parse("SNK-S P ABCDEF ABCDEFGH 12345"),
            Err(InviteError::InvalidPsk)
        );
        assert_eq!(
            ShortInvite::parse("SNK-S P ABCDEF ABCDEFGH AB12CD extra"),
            Err(InviteError::InvalidShortString)
        );
        let ok = ShortInvite::parse("  SNK-S   P   ABCDEF   ABCDEFGH   AB12CD  ").unwrap();
        assert_eq!(ok.short_ticket, "ABCDEFGH");

        assert!(!valid_short_ticket_format("ABCDE"));
        assert!(!valid_short_ticket_format("ABCDEFGHI"));
        assert!(!valid_short_ticket_format("ABCD_EFG"));
        assert!(valid_short_ticket_format("ABC123"));

        let identity = DeviceIdentity::generate().unwrap();
        let mut book = InviteBook::new();
        let issued = book
            .issue_with_entropy(
                &identity,
                SigAlgo::Ed25519,
                Role::Spectator,
                SPECTATOR_CODE,
                PSK,
                NOW,
                600,
                b"link",
            )
            .unwrap();
        let host_pk = host_keys(&identity, SigAlgo::Ed25519);
        assert_eq!(
            book.check(
                "ABC",
                Role::Spectator,
                SPECTATOR_CODE,
                NOW + 1,
                SigAlgo::Ed25519,
                &host_pk
            ),
            Err(InviteError::InvalidShortTicket)
        );
        assert_eq!(
            book.check(
                "ZZZZZZZZ",
                Role::Spectator,
                SPECTATOR_CODE,
                NOW + 1,
                SigAlgo::Ed25519,
                &host_pk
            ),
            Err(InviteError::NotIssued)
        );
        assert_eq!(
            book.check(
                "snkt1:zz",
                Role::Spectator,
                SPECTATOR_CODE,
                NOW + 1,
                SigAlgo::Ed25519,
                &host_pk
            ),
            Err(InviteError::InvalidToken)
        );

        assert_eq!(
            parse_invite_link("https://example.com"),
            Err(InviteError::InvalidLink)
        );
        assert_eq!(
            parse_invite_link("snake-ss://invite?ticket=badtoken"),
            Err(InviteError::InvalidLink)
        );
        // 角色或码与票据载荷不一致被拒
        let mut wrong_role = issued.link.clone();
        let pos = wrong_role.rfind("role=S").unwrap();
        wrong_role.replace_range(pos.., "role=P");
        assert_eq!(
            parse_invite_link(&wrong_role),
            Err(InviteError::RoleMismatch)
        );
        let wrong_code = issued.link.replace("code=GHJKLM", "code=ABCDEF");
        assert_eq!(
            parse_invite_link(&wrong_code),
            Err(InviteError::CodeMismatch)
        );

        // 未知参数（如未来 pw_enc）忽略，其余字段仍可解析
        let with_extra = format!("{}&pw_enc=dummy", issued.link);
        let parsed = parse_invite_link(&with_extra).unwrap();
        assert_eq!(parsed.role, Role::Spectator);
        assert_eq!(parsed.code6, SPECTATOR_CODE);
    }
}
