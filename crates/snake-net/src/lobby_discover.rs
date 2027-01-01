//! 局域网大厅发现：`lobby_query` / `lobby_announce` 与公开房间摘要签名（纯离线，无网络 IO、无时钟）。
//!
//! 对应方案 §6.3 / §6.4（B7） / §10.1：
//! - 只有**公开且非热点混合**的普通房间才会出现在大厅：私人/隐藏房不广播、也不应答 `lobby_query`；
//!   热点混合房永不广播、永不出现在大厅，也不接受任何 `lobby_query` 摘要请求（v5.0 Q4 B）；
//! - 公开房每 2 秒（[`LOBBY_ANNOUNCE_INTERVAL_MS`]）向局域网 UDP 8767（[`LOBBY_DISCOVERY_PORT`]）
//!   广播一次房间摘要；摘要只含房间名、房主、网络模式、人数/上限、棋盘与 tick、是否需要口令等
//!   公开信息，**不含口令、不含 6 位房间号/观战码、不含身份私钥**；
//! - 摘要由主机按房间加密套件对应的设备私钥签名（标准套件 Ed25519、国密套件 SM2），
//!   `LobbyAnnounce` 携带 `sig_algo`、`signer_pubkey` 与 `signature`；
//! - 监听端 `LobbyDirectory` 以 `room_id` 为键缓存卡片，首次见到即固定该房主公钥（TOFU），
//!   之后公钥变化视为伪造 `HostKeyChanged`；超过 [`LOBBY_ANNOUNCE_TTL_MS`] 未刷新自动过期移除；
//! - `LobbyAnnouncer` 只负责 2 秒广播节拍判断（首次立即到期）；实际 UDP 收发、端口绑定与多播
//!   由传输层负责。

use crate::SigAlgo;
use crate::admission::{RoomAdmission, Visibility};
use crate::crypto::{CryptoError, DeviceIdentity, verify_signature};
use crate::lobby::Lobby;
use crate::rules::{validate_nickname, validate_room_name};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

/// 局域网大厅发现 UDP 端口（方案 §6.4）。
pub const LOBBY_DISCOVERY_PORT: u16 = 8767;
/// 公开房间摘要广播间隔（毫秒，方案 §6.4：每 2 秒一次）。
pub const LOBBY_ANNOUNCE_INTERVAL_MS: u64 = 2_000;
/// 监听端卡片有效期（毫秒）：连续 3 个广播周期未刷新即从大厅列表移除。
pub const LOBBY_ANNOUNCE_TTL_MS: u64 = 6_000;
/// 房间摘要 JSON 版本标识。
pub const LOBBY_SUMMARY_SCHEMA: &str = "snake-lobby-summary/1";
/// 大厅摘要签名原文的域分隔前缀。
pub const LOBBY_ANNOUNCE_SIGN_DOMAIN: &[u8] = b"snake-lobby-announce-v1";

/// 房间网络模式（方案 §7.1“网络模式”行）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkMode {
    Auto,
    Lan,
    Hotspot,
    HotspotMixed,
    RelayOnly,
}

impl NetworkMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            NetworkMode::Auto => "auto",
            NetworkMode::Lan => "lan",
            NetworkMode::Hotspot => "hotspot",
            NetworkMode::HotspotMixed => "hotspot_mixed",
            NetworkMode::RelayOnly => "relay_only",
        }
    }
}

/// `lobby_query`：客户端在局域网内请求房间摘要（广播，无字段）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LobbyQuery {}

/// 大厅卡片展示的房间摘要（公开房间专用；不含口令、6 位码与私钥）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LobbySummary {
    pub schema: String,
    pub room_id: String,
    pub room_name: String,
    pub host_name: String,
    pub network_mode: NetworkMode,
    pub visibility: Visibility,
    pub allow_hotspot_mixed: bool,
    pub players: u8,
    pub max_players: u8,
    pub spectators: u8,
    pub max_spectators: u8,
    pub board_w: u16,
    pub board_h: u16,
    pub tick_ms: u32,
    pub requires_psk: bool,
}

impl LobbySummary {
    /// 校验摘要自身合法：必须为公开且非热点混合的普通房间，名称/人数/棋盘/tick 均合法。
    pub fn validate(&self) -> Result<(), DiscoverError> {
        if self.schema != LOBBY_SUMMARY_SCHEMA {
            return Err(DiscoverError::SchemaMismatch);
        }
        if self.visibility != Visibility::Public {
            return Err(DiscoverError::NotPublic);
        }
        if self.allow_hotspot_mixed || self.network_mode == NetworkMode::HotspotMixed {
            return Err(DiscoverError::HotspotMixedExcluded);
        }
        if self.room_id.is_empty() {
            return Err(DiscoverError::InvalidField("room_id"));
        }
        if validate_room_name(&self.room_name).ok().as_deref() != Some(self.room_name.as_str()) {
            return Err(DiscoverError::InvalidRoomName);
        }
        if validate_nickname(&self.host_name).ok().as_deref() != Some(self.host_name.as_str()) {
            return Err(DiscoverError::InvalidHostName);
        }
        if !(2..=8).contains(&self.max_players) || self.players > self.max_players {
            return Err(DiscoverError::InvalidField("players"));
        }
        if self.max_spectators > 8 || self.spectators > self.max_spectators {
            return Err(DiscoverError::InvalidField("spectators"));
        }
        if self.board_w == 0 || self.board_h == 0 {
            return Err(DiscoverError::InvalidField("board"));
        }
        if self.tick_ms == 0 {
            return Err(DiscoverError::InvalidField("tick_ms"));
        }
        Ok(())
    }
}

/// `lobby_announce`：公开房主向局域网广播的房间摘要与主机签名（H→广播/UDP）。
///
/// `summary` 为房间摘要；`sig_algo` 为房间套件对应算法；`signer_pubkey` 为主机在该算法下的
/// 长期公钥（十六进制）；`signature` 为对 [`lobby_summary_signing_bytes`] 的签名（十六进制）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LobbyAnnounce {
    pub summary: LobbySummary,
    pub sig_algo: SigAlgo,
    pub signer_pubkey: String,
    pub signature: String,
}

/// 构建公开房间摘要所需、但尚未进入 `Lobby`/`RoomAdmission` 的展示参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LobbySummaryParams<'a> {
    pub room_name: &'a str,
    pub network_mode: NetworkMode,
    pub board_w: u16,
    pub board_h: u16,
    pub tick_ms: u32,
    pub requires_psk: bool,
}

/// 大厅发现的错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoverError {
    /// 仅公开房可出现在大厅（私人/隐藏不广播、不应答查询）。
    NotPublic,
    /// 热点混合房永不广播、永不出现在大厅（v5.0 Q4 B）。
    HotspotMixedExcluded,
    InvalidRoomName,
    InvalidHostName,
    InvalidField(&'static str),
    SchemaMismatch,
    InvalidSignature,
    /// 同一 `room_id` 的房主公钥或签名算法与首次登记不一致（疑似伪造）。
    HostKeyChanged,
    Crypto(CryptoError),
}

impl From<CryptoError> for DiscoverError {
    fn from(value: CryptoError) -> Self {
        DiscoverError::Crypto(value)
    }
}

impl fmt::Display for DiscoverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            DiscoverError::NotPublic => "只有公开房间才会出现在大厅",
            DiscoverError::HotspotMixedExcluded => "热点混合房不会出现在大厅",
            DiscoverError::InvalidRoomName => "房间名不符合大厅摘要规则",
            DiscoverError::InvalidHostName => "房主昵称不符合大厅摘要规则",
            DiscoverError::InvalidField(field) => return write!(f, "大厅摘要字段无效：{field}"),
            DiscoverError::SchemaMismatch => "大厅摘要版本不匹配",
            DiscoverError::InvalidSignature => "大厅摘要签名验证失败",
            DiscoverError::HostKeyChanged => "同一房间的房主公钥发生变化，已拒绝该摘要",
            DiscoverError::Crypto(_) => "大厅摘要签名失败",
        };
        f.write_str(msg)
    }
}

/// 由 `Lobby` 与 `RoomAdmission` 组装公开房间摘要。
///
/// 私人/隐藏房返回 [`DiscoverError::NotPublic`]；热点混合房返回 [`DiscoverError::HotspotMixedExcluded`]。
pub fn build_lobby_summary(
    lobby: &Lobby,
    admission: &RoomAdmission,
    params: &LobbySummaryParams<'_>,
) -> Result<LobbySummary, DiscoverError> {
    let config = admission.config();
    if config.allow_hotspot_mixed {
        return Err(DiscoverError::HotspotMixedExcluded);
    }
    if config.visibility != Visibility::Public {
        return Err(DiscoverError::NotPublic);
    }
    let room_name =
        validate_room_name(params.room_name).map_err(|_| DiscoverError::InvalidRoomName)?;
    let summary = LobbySummary {
        schema: LOBBY_SUMMARY_SCHEMA.to_owned(),
        room_id: lobby.room_id.clone(),
        room_name,
        host_name: lobby.host().name.clone(),
        network_mode: params.network_mode,
        visibility: config.visibility,
        allow_hotspot_mixed: config.allow_hotspot_mixed,
        players: lobby.players.len() as u8,
        max_players: lobby.config.max_players,
        spectators: lobby.spectators.len() as u8,
        max_spectators: lobby.config.max_spectators,
        board_w: params.board_w,
        board_h: params.board_h,
        tick_ms: params.tick_ms,
        requires_psk: params.requires_psk,
    };
    summary.validate()?;
    Ok(summary)
}

/// 大厅摘要签名原文：域前缀后依次为各字符串字段（`\0` 分隔）与定长整数（大端）。
pub fn lobby_summary_signing_bytes(summary: &LobbySummary) -> Vec<u8> {
    let mut out = Vec::with_capacity(128 + summary.room_name.len() + summary.host_name.len());
    out.extend_from_slice(LOBBY_ANNOUNCE_SIGN_DOMAIN);
    for part in [
        summary.schema.as_str(),
        summary.room_id.as_str(),
        summary.room_name.as_str(),
        summary.host_name.as_str(),
        summary.network_mode.as_str(),
        summary.visibility.as_str(),
    ] {
        out.push(0);
        out.extend_from_slice(part.as_bytes());
    }
    out.push(0);
    out.push(u8::from(summary.allow_hotspot_mixed));
    out.push(summary.players);
    out.push(summary.max_players);
    out.push(summary.spectators);
    out.push(summary.max_spectators);
    out.extend_from_slice(&summary.board_w.to_be_bytes());
    out.extend_from_slice(&summary.board_h.to_be_bytes());
    out.extend_from_slice(&summary.tick_ms.to_be_bytes());
    out.push(u8::from(summary.requires_psk));
    out
}

/// 主机签发 `lobby_announce`：先校验摘要合法，再用房间套件对应私钥签名。
pub fn sign_lobby_announce(
    identity: &DeviceIdentity,
    algo: SigAlgo,
    summary: &LobbySummary,
) -> Result<LobbyAnnounce, DiscoverError> {
    summary.validate()?;
    let keys = identity.public_keys();
    let pubkey = match algo {
        SigAlgo::Ed25519 => keys.ed25519.to_vec(),
        SigAlgo::Sm2 => keys.sm2,
    };
    let message = lobby_summary_signing_bytes(summary);
    let signature = identity.sign(algo, &message)?;
    Ok(LobbyAnnounce {
        summary: summary.clone(),
        sig_algo: algo,
        signer_pubkey: encode_hex(&pubkey),
        signature: encode_hex(&signature),
    })
}

/// 校验 `lobby_announce`：摘要字段合法、签名者公钥格式正确且签名匹配。
pub fn verify_lobby_announce(announce: &LobbyAnnounce) -> Result<(), DiscoverError> {
    announce.summary.validate()?;
    let Some(pubkey) = decode_hex(&announce.signer_pubkey) else {
        return Err(DiscoverError::InvalidSignature);
    };
    let Some(signature) = decode_hex(&announce.signature) else {
        return Err(DiscoverError::InvalidSignature);
    };
    let message = lobby_summary_signing_bytes(&announce.summary);
    if verify_signature(announce.sig_algo, &pubkey, &message, &signature) {
        Ok(())
    } else {
        Err(DiscoverError::InvalidSignature)
    }
}

/// 主机应答 `lobby_query`：仅公开且非热点混合的普通房间返回 `Some(lobby_announce)`；
/// 私人/隐藏房与热点混合房一律返回 `Ok(None)`（不广播、不暴露房间存在）。
pub fn answer_lobby_query(
    lobby: &Lobby,
    admission: &RoomAdmission,
    params: &LobbySummaryParams<'_>,
    identity: &DeviceIdentity,
    algo: SigAlgo,
) -> Result<Option<LobbyAnnounce>, DiscoverError> {
    let config = admission.config();
    if config.visibility != Visibility::Public || config.allow_hotspot_mixed {
        return Ok(None);
    }
    let summary = build_lobby_summary(lobby, admission, params)?;
    let announce = sign_lobby_announce(identity, algo, &summary)?;
    Ok(Some(announce))
}

/// 公开房广播节拍器：首次立即到期，此后每 [`LOBBY_ANNOUNCE_INTERVAL_MS`] 到期一次。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LobbyAnnouncer {
    last_sent_ms: Option<u64>,
}

impl LobbyAnnouncer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_sent_ms(&self) -> Option<u64> {
        self.last_sent_ms
    }

    /// 当前时刻是否应广播（尚未广播过，或距上次广播满 2 秒）。
    pub fn is_due(&self, now_ms: u64) -> bool {
        match self.last_sent_ms {
            None => true,
            Some(last) => now_ms.saturating_sub(last) >= LOBBY_ANNOUNCE_INTERVAL_MS,
        }
    }

    /// 记录一次已广播的时刻。
    pub fn mark_sent(&mut self, now_ms: u64) {
        self.last_sent_ms = Some(now_ms);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DirectoryEntry {
    summary: LobbySummary,
    signer_pubkey: String,
    sig_algo: SigAlgo,
    last_seen_ms: u64,
}

/// 监听端大厅列表：按 `room_id` 缓存已校验的公开房间摘要，TOFU 固定房主公钥并按 TTL 过期。
#[derive(Debug, Default)]
pub struct LobbyDirectory {
    entries: HashMap<String, DirectoryEntry>,
}

impl LobbyDirectory {
    pub fn new() -> Self {
        Self::default()
    }

    /// 收到一条 `lobby_announce`：校验签名并刷新卡片；同一 `room_id` 的房主公钥或算法改变时拒绝。
    pub fn observe(
        &mut self,
        announce: &LobbyAnnounce,
        now_ms: u64,
    ) -> Result<LobbySummary, DiscoverError> {
        verify_lobby_announce(announce)?;
        let room_id = announce.summary.room_id.clone();
        if let Some(existing) = self.entries.get(&room_id)
            && (existing.signer_pubkey != announce.signer_pubkey
                || existing.sig_algo != announce.sig_algo)
        {
            return Err(DiscoverError::HostKeyChanged);
        }
        let summary = announce.summary.clone();
        self.entries.insert(
            room_id,
            DirectoryEntry {
                summary: summary.clone(),
                signer_pubkey: announce.signer_pubkey.clone(),
                sig_algo: announce.sig_algo,
                last_seen_ms: now_ms,
            },
        );
        Ok(summary)
    }

    /// 清理超过 [`LOBBY_ANNOUNCE_TTL_MS`] 未刷新的卡片，返回移除数量。
    pub fn prune(&mut self, now_ms: u64) -> usize {
        let before = self.entries.len();
        self.entries
            .retain(|_, entry| now_ms.saturating_sub(entry.last_seen_ms) < LOBBY_ANNOUNCE_TTL_MS);
        before - self.entries.len()
    }

    /// 清理过期卡片后返回当前大厅卡片（按房间名、`room_id` 排序，保证展示顺序稳定）。
    pub fn list(&mut self, now_ms: u64) -> Vec<LobbySummary> {
        self.prune(now_ms);
        let mut cards: Vec<LobbySummary> = self
            .entries
            .values()
            .map(|entry| entry.summary.clone())
            .collect();
        cards.sort_by(|a, b| {
            a.room_name
                .cmp(&b.room_name)
                .then(a.room_id.cmp(&b.room_id))
        });
        cards
    }

    pub fn room(&self, room_id: &str) -> Option<&LobbySummary> {
        self.entries.get(room_id).map(|entry| &entry.summary)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 房间关闭时移除对应卡片（本地主动清理；不依赖广播）。
    pub fn remove(&mut self, room_id: &str) -> Option<LobbySummary> {
        self.entries.remove(room_id).map(|entry| entry.summary)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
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
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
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
    use crate::admission::RoomAdmissionConfig;
    use crate::lobby::RoomConfig;
    use crate::messages::ProtocolMessage;
    use crate::{Role, SigAlgo};

    const ROOM: &str = "ABCDEF";
    const SPEC: &str = "GHJKLM";

    fn admission(visibility: Visibility, mixed: bool) -> RoomAdmission {
        let mut config = RoomAdmissionConfig::new(visibility, ROOM, SPEC);
        config.allow_hotspot_mixed = mixed;
        RoomAdmission::new(config).unwrap()
    }

    fn lobby() -> Lobby {
        Lobby::new(
            RoomConfig::default(),
            "room-0001",
            "房主甲",
            Some("host-device".to_owned()),
        )
        .unwrap()
    }

    fn params() -> LobbySummaryParams<'static> {
        LobbySummaryParams {
            room_name: "周末房间",
            network_mode: NetworkMode::Lan,
            board_w: 32,
            board_h: 24,
            tick_ms: 120,
            requires_psk: true,
        }
    }

    fn public_admission() -> RoomAdmission {
        admission(Visibility::Public, false)
    }

    #[test]
    fn public_room_summary_fields_and_wire_roundtrip() {
        let lobby = lobby();
        let adm = public_admission();
        let summary = build_lobby_summary(&lobby, &adm, &params()).unwrap();
        assert_eq!(summary.schema, LOBBY_SUMMARY_SCHEMA);
        assert_eq!(summary.room_id, "room-0001");
        assert_eq!(summary.room_name, "周末房间");
        assert_eq!(summary.host_name, "房主甲");
        assert_eq!(summary.network_mode, NetworkMode::Lan);
        assert_eq!(summary.visibility, Visibility::Public);
        assert!(!summary.allow_hotspot_mixed);
        assert_eq!(summary.players, 1);
        assert_eq!(summary.max_players, 4);
        assert_eq!(summary.spectators, 0);
        assert_eq!(summary.max_spectators, 6);
        assert_eq!(
            (summary.board_w, summary.board_h, summary.tick_ms),
            (32, 24, 120)
        );
        assert!(summary.requires_psk);
        assert_eq!(LOBBY_DISCOVERY_PORT, 8767);
        assert_eq!(LOBBY_ANNOUNCE_INTERVAL_MS, 2_000);

        // lobby_query 空消息形状与往返。
        let query = ProtocolMessage::LobbyQuery(LobbyQuery {});
        let query_json = serde_json::to_value(&query).unwrap();
        assert_eq!(query_json, serde_json::json!({ "type": "lobby_query" }));
        let decoded: ProtocolMessage = serde_json::from_value(query_json).unwrap();
        assert_eq!(decoded, query);

        // lobby_announce 摘要字段都是公开展示信息，不含口令/6 位码/私钥字段。
        let identity = DeviceIdentity::generate().unwrap();
        let announce = sign_lobby_announce(&identity, SigAlgo::Ed25519, &summary).unwrap();
        let message = ProtocolMessage::LobbyAnnounce(announce);
        let value = serde_json::to_value(&message).unwrap();
        assert_eq!(value["type"], "lobby_announce");
        assert_eq!(value["summary"]["room_name"], "周末房间");
        assert_eq!(value["summary"]["players"], 1);
        assert_eq!(value["sig_algo"], "ed25519");
        assert!(value["signer_pubkey"].is_string());
        assert!(value["signature"].is_string());
        let summary_obj = value["summary"].as_object().unwrap();
        for forbidden in ["psk", "code6", "room_code", "spectator_code", "private_key"] {
            assert!(!summary_obj.contains_key(forbidden));
        }
        let decoded: ProtocolMessage = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, message);
    }

    #[test]
    fn private_hidden_and_hotspot_mixed_rooms_never_announce() {
        let lobby = lobby();
        let identity = DeviceIdentity::generate().unwrap();
        for visibility in [Visibility::Private, Visibility::Hidden] {
            let adm = admission(visibility, false);
            assert_eq!(
                build_lobby_summary(&lobby, &adm, &params()),
                Err(DiscoverError::NotPublic)
            );
            assert_eq!(
                answer_lobby_query(&lobby, &adm, &params(), &identity, SigAlgo::Ed25519).unwrap(),
                None
            );
        }

        // 热点混合房只能私人/隐藏，但无论如何都不应答 lobby_query。
        for visibility in [Visibility::Private, Visibility::Hidden] {
            let adm = admission(visibility, true);
            assert_eq!(
                build_lobby_summary(&lobby, &adm, &params()),
                Err(DiscoverError::HotspotMixedExcluded)
            );
            assert_eq!(
                answer_lobby_query(&lobby, &adm, &params(), &identity, SigAlgo::Ed25519).unwrap(),
                None
            );
        }

        // 防御性：即使绕过准入配置直接构造出 public + hotspot_mixed 的摘要，也拒绝签发与验签。
        let adm = public_admission();
        let mut summary = build_lobby_summary(&lobby, &adm, &params()).unwrap();
        summary.allow_hotspot_mixed = true;
        assert_eq!(summary.validate(), Err(DiscoverError::HotspotMixedExcluded));
        assert_eq!(
            sign_lobby_announce(&identity, SigAlgo::Ed25519, &summary),
            Err(DiscoverError::HotspotMixedExcluded)
        );
        let mut mixed_mode = build_lobby_summary(&lobby, &adm, &params()).unwrap();
        mixed_mode.network_mode = NetworkMode::HotspotMixed;
        assert_eq!(
            mixed_mode.validate(),
            Err(DiscoverError::HotspotMixedExcluded)
        );

        // 公开房正常应答并产出可验证摘要。
        let public = public_admission();
        let announce = answer_lobby_query(&lobby, &public, &params(), &identity, SigAlgo::Ed25519)
            .unwrap()
            .unwrap();
        verify_lobby_announce(&announce).unwrap();
    }

    #[test]
    fn announce_signature_supports_both_suites_and_rejects_tampering() {
        let lobby = lobby();
        let adm = public_admission();
        let summary = build_lobby_summary(&lobby, &adm, &params()).unwrap();
        let identity = DeviceIdentity::generate().unwrap();
        let other = DeviceIdentity::generate().unwrap();

        for algo in [SigAlgo::Ed25519, SigAlgo::Sm2] {
            let announce = sign_lobby_announce(&identity, algo, &summary).unwrap();
            assert_eq!(announce.sig_algo, algo);
            verify_lobby_announce(&announce).unwrap();

            // 篡改任一会影响摘要或签名的字段 → 验签失败。
            let mut altered = announce.clone();
            altered.summary.room_name = "另一个房间".to_owned();
            assert_eq!(
                verify_lobby_announce(&altered),
                Err(DiscoverError::InvalidSignature)
            );
            let mut altered = announce.clone();
            altered.summary.players = 2;
            assert_eq!(
                verify_lobby_announce(&altered),
                Err(DiscoverError::InvalidSignature)
            );
            let mut altered = announce.clone();
            altered.summary.tick_ms = 240;
            assert_eq!(
                verify_lobby_announce(&altered),
                Err(DiscoverError::InvalidSignature)
            );
            let mut altered = announce.clone();
            altered.summary.requires_psk = false;
            assert_eq!(
                verify_lobby_announce(&altered),
                Err(DiscoverError::InvalidSignature)
            );
            let mut altered = announce.clone();
            altered.signature = encode_hex(&[0u8; 8]);
            assert_eq!(
                verify_lobby_announce(&altered),
                Err(DiscoverError::InvalidSignature)
            );
            let mut altered = announce.clone();
            altered.signature = "zz".to_owned();
            assert_eq!(
                verify_lobby_announce(&altered),
                Err(DiscoverError::InvalidSignature)
            );

            // 冒用其它设备公钥/算法不匹配均被拒绝。
            let mut forged = announce.clone();
            let other_keys = other.public_keys();
            forged.signer_pubkey = match algo {
                SigAlgo::Ed25519 => encode_hex(&other_keys.ed25519),
                SigAlgo::Sm2 => encode_hex(&other_keys.sm2),
            };
            assert_eq!(
                verify_lobby_announce(&forged),
                Err(DiscoverError::InvalidSignature)
            );
            let mut wrong_algo = sign_lobby_announce(&identity, algo, &summary).unwrap();
            wrong_algo.sig_algo = match algo {
                SigAlgo::Ed25519 => SigAlgo::Sm2,
                SigAlgo::Sm2 => SigAlgo::Ed25519,
            };
            assert_eq!(
                verify_lobby_announce(&wrong_algo),
                Err(DiscoverError::InvalidSignature)
            );
        }
    }

    #[test]
    fn invalid_summary_fields_are_rejected() {
        let lobby = lobby();
        let adm = public_admission();
        let base = build_lobby_summary(&lobby, &adm, &params()).unwrap();

        let mut bad = base.clone();
        bad.schema = "snake-lobby-summary/2".to_owned();
        assert_eq!(bad.validate(), Err(DiscoverError::SchemaMismatch));

        let mut bad = base.clone();
        bad.visibility = Visibility::Private;
        assert_eq!(bad.validate(), Err(DiscoverError::NotPublic));

        let mut bad = base.clone();
        bad.room_name = "含 空格".to_owned();
        assert_eq!(bad.validate(), Err(DiscoverError::InvalidRoomName));

        let mut bad = base.clone();
        bad.host_name = "房主#2".to_owned();
        assert_eq!(bad.validate(), Err(DiscoverError::InvalidHostName));

        let mut bad = base.clone();
        bad.players = 5;
        assert_eq!(bad.validate(), Err(DiscoverError::InvalidField("players")));

        let mut bad = base.clone();
        bad.spectators = 7;
        assert_eq!(
            bad.validate(),
            Err(DiscoverError::InvalidField("spectators"))
        );

        let mut bad = base.clone();
        bad.board_w = 0;
        assert_eq!(bad.validate(), Err(DiscoverError::InvalidField("board")));

        let mut bad = base.clone();
        bad.tick_ms = 0;
        assert_eq!(bad.validate(), Err(DiscoverError::InvalidField("tick_ms")));

        // 超长房间名在构建摘要时即拒绝。
        let long_name = "房".repeat(25);
        let mut p = params();
        p.room_name = &long_name;
        assert_eq!(
            build_lobby_summary(&lobby, &adm, &p),
            Err(DiscoverError::InvalidRoomName)
        );
    }

    #[test]
    fn directory_pins_host_key_and_expires_stale_cards() {
        let lobby = lobby();
        let adm = public_admission();
        let summary = build_lobby_summary(&lobby, &adm, &params()).unwrap();
        let host = DeviceIdentity::generate().unwrap();
        let impostor = DeviceIdentity::generate().unwrap();
        let announce = sign_lobby_announce(&host, SigAlgo::Ed25519, &summary).unwrap();

        let mut directory = LobbyDirectory::new();
        directory.observe(&announce, 1_000).unwrap();
        assert_eq!(directory.len(), 1);
        assert_eq!(directory.list(1_000).len(), 1);
        assert_eq!(directory.room("room-0001"), Some(&summary));

        // 同一房间公钥变化 → 视作伪造，保留原卡片不被覆盖。
        let fake = sign_lobby_announce(&impostor, SigAlgo::Ed25519, &summary).unwrap();
        assert_eq!(
            directory.observe(&fake, 1_500),
            Err(DiscoverError::HostKeyChanged)
        );
        assert_eq!(directory.room("room-0001"), Some(&summary));

        // 同密钥刷新后延长有效期：1_000 + 6_000 时已过期，但在 5_000 刷新后到 10_999 仍在。
        directory.observe(&announce, 5_000).unwrap();
        assert_eq!(directory.list(5_000).len(), 1);
        assert_eq!(directory.list(10_999).len(), 1);
        assert_eq!(directory.list(11_000).len(), 0);
        assert!(directory.is_empty());

        // 再次广播可重新出现；remove 用于房间销毁时本地移除。
        directory.observe(&announce, 20_000).unwrap();
        assert_eq!(directory.len(), 1);
        assert_eq!(directory.remove("room-0001"), Some(summary));
        assert!(directory.is_empty());
    }

    #[test]
    fn directory_rejects_non_public_or_forged_announces() {
        let lobby = lobby();
        let adm = public_admission();
        let host = DeviceIdentity::generate().unwrap();
        let summary = build_lobby_summary(&lobby, &adm, &params()).unwrap();

        // 内容不是公开房（伪造广播）→ 摘要校验即拒绝；没有有效签名也会被拒绝。
        let mut private_summary = summary.clone();
        private_summary.visibility = Visibility::Private;
        let mut forged = sign_lobby_announce(&host, SigAlgo::Ed25519, &summary).unwrap();
        forged.summary = private_summary;
        let mut directory = LobbyDirectory::new();
        assert_eq!(directory.observe(&forged, 0), Err(DiscoverError::NotPublic));
        let mut unsigned = forged;
        unsigned.summary.visibility = Visibility::Public;
        unsigned.signature = "00".repeat(64);
        assert_eq!(
            directory.observe(&unsigned, 0),
            Err(DiscoverError::InvalidSignature)
        );

        // 未授权设备冒充同一房间 → 首次被目录接受（TOFU 无法预先知道主机公钥），
        // 但真正主机的摘要随后到达时公钥不一致必须拒绝。
        let announce = sign_lobby_announce(&host, SigAlgo::Ed25519, &summary).unwrap();
        let impostor = DeviceIdentity::generate().unwrap();
        let fake = sign_lobby_announce(&impostor, SigAlgo::Ed25519, &summary).unwrap();
        directory.observe(&fake, 0).unwrap();
        assert_eq!(
            directory.observe(&announce, 500),
            Err(DiscoverError::HostKeyChanged)
        );
        assert!(directory.room("room-0001").is_some());

        // 非法摘要字段的广播不会进入列表。
        let mut bad = announce.clone();
        bad.summary.board_w = 0;
        assert_eq!(
            bad.summary.validate(),
            Err(DiscoverError::InvalidField("board"))
        );
        assert_eq!(
            directory.observe(&bad, 600),
            Err(DiscoverError::InvalidField("board"))
        );
    }

    #[test]
    fn announcer_fires_immediately_then_every_two_seconds() {
        let mut announcer = LobbyAnnouncer::new();
        assert_eq!(announcer.last_sent_ms(), None);
        assert!(announcer.is_due(0));
        assert!(announcer.is_due(123_456));
        announcer.mark_sent(10_000);
        assert_eq!(announcer.last_sent_ms(), Some(10_000));
        assert!(!announcer.is_due(10_000));
        assert!(!announcer.is_due(11_999));
        assert!(announcer.is_due(12_000));
        assert!(announcer.is_due(12_001));
        announcer.mark_sent(12_000);
        assert!(!announcer.is_due(13_999));
        assert!(announcer.is_due(14_000));
    }

    #[test]
    fn summary_counts_reflect_lobby_members_and_host_name_is_used() {
        // 房间内加入一名观众与一名玩家后，摘要人数随之变化。
        let mut lobby = lobby();
        let (pid, _) = lobby
            .join_human("玩家乙", Some("guest-device".to_owned()), 0)
            .unwrap();
        assert_eq!(pid, 2);
        let (sid, _) = lobby
            .join_spectator("观众丙", Some("watch-device".to_owned()), 0)
            .unwrap();
        assert_eq!(sid, 1);
        let adm = public_admission();
        let mut summary = build_lobby_summary(&lobby, &adm, &params()).unwrap();
        assert_eq!(summary.players, 2);
        assert_eq!(summary.spectators, 1);
        assert_eq!(summary.host_name, "房主甲");
        // 角色无直接关系，仅确认 Role 在本模块测试中可用（协议层玩家/观众区分保持原样）。
        assert_eq!(Role::Player.as_str(), "player");

        // 房间名裁剪首尾空白后写入摘要，且 requires_psk 如实反映配置。
        let mut p = params();
        p.room_name = "  周末房间  ";
        p.requires_psk = false;
        summary = build_lobby_summary(&lobby, &adm, &p).unwrap();
        assert_eq!(summary.room_name, "周末房间");
        assert!(!summary.requires_psk);
    }
}
