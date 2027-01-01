//! 房间准入与邀请权限（纯离线规则层，时间/熵由调用方注入）。
//!
//! 对应方案 §5.4 / §6.2 / §6.3 / §11：
//! - 可见性三态 `Public` / `Private` / `Hidden`；热点混合房不得设为公开；
//! - 隐藏房只能凭房主签发的有效签名票据进入（直接输入 6 位房间号/观战码返回 `invite_required`）；
//! - 公开房从大厅卡片进入可省略 6 位码（仅需口令，口令校验在本模块之外）；私人/公开远程加入仍须
//!   6 位房间号/观战码 + 口令，或持有效邀请票据；
//! - 邀请权限：隐藏房仅房主可邀请；私人/公开房默认在房成员均可邀请，`allow_member_invite=false`
//!   时仅房主；对局中玩家邀请一律不签发，仅房主可发观战邀请；每名非房主成员 5 秒最多 1 次邀请
//!   （房主 `requester.is_host` 豁免频控：不检查也不写入 5 秒窗口，方案 §10.1 Q10 C）；
//! - 隐藏房观众转玩家须房主另签发一次性玩家票据；普通房凭口令即可（若携带票据也会校验并消耗）；
//! - 票据校验通过后不立即消耗，调用方在成功发出 `welcome` / 成功转职后再调用
//!   [`RoomAdmission::commit_join`] / [`RoomAdmission::consume_claim`]，确保口令错误等失败不消耗票据。

use crate::crypto::DeviceIdentity;
use crate::handshake::JoinRejectReason;
use crate::invite::{
    INVITE_TTL_DEFAULT_SEC, INVITE_TTL_MAX_SEC, INVITE_TTL_MIN_SEC, InviteBook, InviteClaim,
    InviteError, IssuedInvite,
};
use crate::rules::validate_code;
use crate::{Role, SigAlgo};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

/// 每个成员邀请请求的最小间隔（毫秒）。
pub const INVITE_RATE_WINDOW_MS: u64 = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    Public,
    Private,
    Hidden,
}

impl Visibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Visibility::Public => "public",
            Visibility::Private => "private",
            Visibility::Hidden => "hidden",
        }
    }
}

/// 房间创建时确定并锁定的准入配置（创建后不可修改/重置）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomAdmissionConfig {
    pub visibility: Visibility,
    pub room_code: String,
    pub spectator_code: String,
    pub allow_member_invite: bool,
    pub allow_hotspot_mixed: bool,
    pub invite_ticket_ttl_sec: u64,
}

impl RoomAdmissionConfig {
    pub fn new(visibility: Visibility, room_code: &str, spectator_code: &str) -> Self {
        Self {
            visibility,
            room_code: room_code.to_owned(),
            spectator_code: spectator_code.to_owned(),
            allow_member_invite: true,
            allow_hotspot_mixed: false,
            invite_ticket_ttl_sec: INVITE_TTL_DEFAULT_SEC,
        }
    }

    pub fn validate(&self) -> Result<(), AdmissionError> {
        if !validate_code(&self.room_code) || !validate_code(&self.spectator_code) {
            return Err(AdmissionError::InvalidConfig("房间号/观战码格式无效"));
        }
        if self.room_code == self.spectator_code {
            return Err(AdmissionError::InvalidConfig("房间号与观战码不能相同"));
        }
        if !(INVITE_TTL_MIN_SEC..=INVITE_TTL_MAX_SEC).contains(&self.invite_ticket_ttl_sec) {
            return Err(AdmissionError::InvalidConfig("邀请有效期必须在 60~3600 秒"));
        }
        if self.allow_hotspot_mixed && self.visibility == Visibility::Public {
            return Err(AdmissionError::MixedRoomCannotBePublic);
        }
        Ok(())
    }

    pub fn expected_code(&self, role: Role) -> &str {
        match role {
            Role::Player => &self.room_code,
            Role::Spectator => &self.spectator_code,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionError {
    InvalidConfig(&'static str),
    InvalidCode,
    InviteRequired,
    InviteUsed,
    InviteNotPermitted,
    InviteRateLimited { retry_after_ms: u64 },
    MixedRoomCannotBePublic,
    Invite(InviteError),
}

impl From<InviteError> for AdmissionError {
    fn from(value: InviteError) -> Self {
        AdmissionError::Invite(value)
    }
}

impl AdmissionError {
    /// 转为线协议 `join_rejected.reason`（未知/无效/过期票据统一按 `invite_required` 处理）。
    pub fn to_join_reject_reason(&self) -> JoinRejectReason {
        match self {
            AdmissionError::InvalidCode => JoinRejectReason::BadCode,
            AdmissionError::InviteUsed | AdmissionError::Invite(InviteError::Used) => {
                JoinRejectReason::InviteUsed
            }
            AdmissionError::MixedRoomCannotBePublic => JoinRejectReason::HiddenRootOnly,
            AdmissionError::InvalidConfig(_)
            | AdmissionError::InviteRequired
            | AdmissionError::InviteNotPermitted
            | AdmissionError::InviteRateLimited { .. }
            | AdmissionError::Invite(_) => JoinRejectReason::InviteRequired,
        }
    }
}

impl fmt::Display for AdmissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AdmissionError::InvalidConfig(msg) => write!(f, "房间准入配置无效：{msg}"),
            AdmissionError::InvalidCode => f.write_str("房间号/观战码不匹配或缺失"),
            AdmissionError::InviteRequired => f.write_str("需要有效的房主邀请票据"),
            AdmissionError::InviteUsed => f.write_str("该玩家邀请票据已被使用"),
            AdmissionError::InviteNotPermitted => f.write_str("当前成员无权签发该邀请"),
            AdmissionError::InviteRateLimited { retry_after_ms } => {
                write!(f, "邀请过于频繁，请在 {retry_after_ms} 毫秒后重试")
            }
            AdmissionError::MixedRoomCannotBePublic => {
                f.write_str("热点混合房不能设为公开，只能私人或隐藏")
            }
            AdmissionError::Invite(e) => write!(f, "邀请票据无效：{e}"),
        }
    }
}

impl std::error::Error for AdmissionError {}

/// 邀请申请者身份（只读视图；成员标识用稳定 `device_id` 或房间内 pid/sid 字符串）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteRequester {
    pub member_key: String,
    pub is_host: bool,
    pub is_member: bool,
}

/// 校验邀请签发权限（不涉及频控）。
pub fn authorize_invite_request(
    config: &RoomAdmissionConfig,
    requester: &InviteRequester,
    target_role: Role,
    playing: bool,
) -> Result<(), AdmissionError> {
    if !requester.is_member {
        return Err(AdmissionError::InviteNotPermitted);
    }
    if playing {
        return match target_role {
            // 对局中玩家邀请一律不签发。
            Role::Player => Err(AdmissionError::InviteNotPermitted),
            // 对局中仅房主可发观战邀请。
            Role::Spectator if requester.is_host => Ok(()),
            Role::Spectator => Err(AdmissionError::InviteNotPermitted),
        };
    }
    if config.visibility == Visibility::Hidden {
        return if requester.is_host {
            Ok(())
        } else {
            Err(AdmissionError::InviteNotPermitted)
        };
    }
    if requester.is_host || config.allow_member_invite {
        Ok(())
    } else {
        Err(AdmissionError::InviteNotPermitted)
    }
}

/// 一次加入尝试的校验结果（`invite` 为 `Some` 时需在成功入房后 `consume`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinAdmission {
    pub role: Role,
    /// 实际应使用的 6 位码（玩家=房间号，观众=观战码；从大厅卡片进入或链接省略时由此补全）。
    pub code6: String,
    pub invite: Option<InviteClaim>,
    pub from_lobby_card: bool,
}

/// 房间准入控制器：持有创建时锁定的配置、邀请账本与邀请频控表。
#[derive(Debug)]
pub struct RoomAdmission {
    config: RoomAdmissionConfig,
    invites: InviteBook,
    invite_last_request_ms: HashMap<String, u64>,
}

impl RoomAdmission {
    pub fn new(config: RoomAdmissionConfig) -> Result<Self, AdmissionError> {
        config.validate()?;
        Ok(Self {
            config,
            invites: InviteBook::new(),
            invite_last_request_ms: HashMap::new(),
        })
    }

    pub fn config(&self) -> &RoomAdmissionConfig {
        &self.config
    }

    pub fn invites(&self) -> &InviteBook {
        &self.invites
    }

    /// 签发邀请（内部校验权限、频控与签名；失败不占用频控名额）。
    ///
    /// 频控只约束非房主成员：`requester.is_host=true` 时既不检查也不记录 5 秒窗口（房主豁免，Q10 C）。
    #[allow(clippy::too_many_arguments)]
    pub fn issue_invite(
        &mut self,
        identity: &DeviceIdentity,
        algo: SigAlgo,
        requester: &InviteRequester,
        target_role: Role,
        psk: &str,
        playing: bool,
        now_ms: u64,
    ) -> Result<IssuedInvite, AdmissionError> {
        authorize_invite_request(&self.config, requester, target_role, playing)?;
        if !requester.is_host {
            self.check_invite_rate(&requester.member_key, now_ms)?;
        }
        let code6 = self.config.expected_code(target_role).to_owned();
        let issued = self.invites.issue(
            identity,
            algo,
            target_role,
            &code6,
            psk,
            now_ms,
            self.config.invite_ticket_ttl_sec,
        )?;
        if !requester.is_host {
            self.record_invite_rate(&requester.member_key, now_ms);
        }
        Ok(issued)
    }

    /// 用指定熵签发邀请（测试用；同样校验权限与频控，房主豁免频控）。
    #[allow(clippy::too_many_arguments)]
    pub fn issue_invite_with_entropy(
        &mut self,
        identity: &DeviceIdentity,
        algo: SigAlgo,
        requester: &InviteRequester,
        target_role: Role,
        psk: &str,
        playing: bool,
        now_ms: u64,
        entropy: &[u8],
    ) -> Result<IssuedInvite, AdmissionError> {
        authorize_invite_request(&self.config, requester, target_role, playing)?;
        if !requester.is_host {
            self.check_invite_rate(&requester.member_key, now_ms)?;
        }
        let code6 = self.config.expected_code(target_role).to_owned();
        let issued = self.invites.issue_with_entropy(
            identity,
            algo,
            target_role,
            &code6,
            psk,
            now_ms,
            self.config.invite_ticket_ttl_sec,
            entropy,
        )?;
        if !requester.is_host {
            self.record_invite_rate(&requester.member_key, now_ms);
        }
        Ok(issued)
    }

    /// 校验一次加入请求（不消耗玩家票据；成功发出 `welcome` 后调用 [`Self::commit_join`]）。
    ///
    /// 口令（PSK）校验在本模块之外：应先完成握手/PSK 确认，再调用本方法；票据消耗留到最后。
    #[allow(clippy::too_many_arguments)]
    pub fn verify_join(
        &self,
        role: Role,
        code6: Option<&str>,
        invite_ref: Option<&str>,
        from_lobby_card: bool,
        now_ms: u64,
        expected_algo: SigAlgo,
        host_pubkey_hex: &str,
    ) -> Result<JoinAdmission, AdmissionError> {
        let expected_code = self.config.expected_code(role);
        if from_lobby_card {
            if self.config.visibility != Visibility::Public || self.config.allow_hotspot_mixed {
                return Err(AdmissionError::InviteRequired);
            }
            return Ok(JoinAdmission {
                role,
                code6: expected_code.to_owned(),
                invite: None,
                from_lobby_card: true,
            });
        }

        if self.config.visibility == Visibility::Hidden && invite_ref.is_none() {
            return Err(AdmissionError::InviteRequired);
        }

        if let Some(invite) = invite_ref {
            if code6.is_some_and(|input_code| input_code != expected_code) {
                return Err(AdmissionError::InvalidCode);
            }
            let claim = self
                .invites
                .check(
                    invite,
                    role,
                    expected_code,
                    now_ms,
                    expected_algo,
                    host_pubkey_hex,
                )
                .map_err(map_invite_error)?;
            return Ok(JoinAdmission {
                role,
                code6: expected_code.to_owned(),
                invite: Some(claim),
                from_lobby_card: false,
            });
        }

        match code6 {
            Some(input) if input == expected_code => Ok(JoinAdmission {
                role,
                code6: expected_code.to_owned(),
                invite: None,
                from_lobby_card: false,
            }),
            _ => Err(AdmissionError::InvalidCode),
        }
    }

    /// 成功入房（`welcome` 已发出）后提交：消耗玩家票据；观战票据仅复核有效期。
    pub fn commit_join(
        &mut self,
        admission: &JoinAdmission,
        now_ms: u64,
    ) -> Result<(), AdmissionError> {
        if let Some(claim) = &admission.invite {
            self.consume_claim(claim, now_ms)?;
        }
        Ok(())
    }

    /// 校验隐藏房观众转玩家所需的一次性玩家票据（普通房无票据时返回 `Ok(None)`）。
    pub fn verify_switch_to_player(
        &self,
        invite_ref: Option<&str>,
        now_ms: u64,
        expected_algo: SigAlgo,
        host_pubkey_hex: &str,
    ) -> Result<Option<InviteClaim>, AdmissionError> {
        if self.config.visibility == Visibility::Hidden && invite_ref.is_none() {
            return Err(AdmissionError::InviteRequired);
        }
        let Some(invite) = invite_ref else {
            return Ok(None);
        };
        let claim = self
            .invites
            .check(
                invite,
                Role::Player,
                &self.config.room_code,
                now_ms,
                expected_algo,
                host_pubkey_hex,
            )
            .map_err(map_invite_error)?;
        Ok(Some(claim))
    }

    /// 转职成功后消耗票据（隐藏房一次性玩家票据）。
    pub fn consume_claim(
        &mut self,
        claim: &InviteClaim,
        now_ms: u64,
    ) -> Result<(), AdmissionError> {
        self.invites
            .consume(claim, now_ms)
            .map_err(map_invite_error)
    }

    fn check_invite_rate(&self, member_key: &str, now_ms: u64) -> Result<(), AdmissionError> {
        if let Some(last) = self.invite_last_request_ms.get(member_key) {
            let elapsed = now_ms.saturating_sub(*last);
            if elapsed < INVITE_RATE_WINDOW_MS {
                return Err(AdmissionError::InviteRateLimited {
                    retry_after_ms: INVITE_RATE_WINDOW_MS - elapsed,
                });
            }
        }
        Ok(())
    }

    fn record_invite_rate(&mut self, member_key: &str, now_ms: u64) {
        self.invite_last_request_ms
            .insert(member_key.to_owned(), now_ms);
    }
}

fn map_invite_error(err: InviteError) -> AdmissionError {
    match err {
        InviteError::Used => AdmissionError::InviteUsed,
        InviteError::RoleMismatch
        | InviteError::CodeMismatch
        | InviteError::InvalidCode
        | InviteError::Expired
        | InviteError::InvalidSignature
        | InviteError::InvalidToken
        | InviteError::InvalidLink
        | InviteError::InvalidShortTicket
        | InviteError::InvalidShortString
        | InviteError::NotIssued
        | InviteError::SchemaMismatch
        | InviteError::InvalidTtl
        | InviteError::InvalidPsk
        | InviteError::TimeOverflow
        | InviteError::Crypto(_) => AdmissionError::InviteRequired,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::DeviceIdentity;
    use crate::invite::ShortInvite;

    const NOW: u64 = 2_000_000;
    const ROOM: &str = "ABCDEF";
    const SPEC: &str = "GHJKLM";
    const PSK: &str = "AB12CD";

    fn host_pubkey(identity: &DeviceIdentity, algo: SigAlgo) -> String {
        let keys = identity.public_keys();
        let bytes = match algo {
            SigAlgo::Ed25519 => keys.ed25519.to_vec(),
            SigAlgo::Sm2 => keys.sm2,
        };
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn setup(visibility: Visibility) -> (DeviceIdentity, RoomAdmission, SigAlgo, String) {
        let identity = DeviceIdentity::generate().unwrap();
        let algo = SigAlgo::Ed25519;
        let mut cfg = RoomAdmissionConfig::new(visibility, ROOM, SPEC);
        cfg.invite_ticket_ttl_sec = 600;
        let room = RoomAdmission::new(cfg).unwrap();
        let pk = host_pubkey(&identity, algo);
        (identity, room, algo, pk)
    }

    fn host_requester() -> InviteRequester {
        InviteRequester {
            member_key: "host-device".to_owned(),
            is_host: true,
            is_member: true,
        }
    }

    fn member_requester(key: &str) -> InviteRequester {
        InviteRequester {
            member_key: key.to_owned(),
            is_host: false,
            is_member: true,
        }
    }

    #[test]
    fn config_validation_codes_ttl_and_mixed_visibility() {
        assert!(
            RoomAdmissionConfig::new(Visibility::Private, "ABCDE0", SPEC)
                .validate()
                .is_err()
        );
        assert!(
            RoomAdmissionConfig::new(Visibility::Private, ROOM, ROOM)
                .validate()
                .is_err()
        );
        assert!(
            RoomAdmissionConfig::new(Visibility::Private, ROOM, SPEC)
                .validate()
                .is_ok()
        );

        let mut cfg = RoomAdmissionConfig::new(Visibility::Private, ROOM, SPEC);
        cfg.invite_ticket_ttl_sec = 59;
        assert!(cfg.validate().is_err());
        cfg.invite_ticket_ttl_sec = 3601;
        assert!(cfg.validate().is_err());
        cfg.invite_ticket_ttl_sec = 3600;
        assert!(cfg.validate().is_ok());

        let mut mixed_public = RoomAdmissionConfig::new(Visibility::Public, ROOM, SPEC);
        mixed_public.allow_hotspot_mixed = true;
        assert_eq!(
            RoomAdmission::new(mixed_public).unwrap_err(),
            AdmissionError::MixedRoomCannotBePublic
        );
        let mut mixed_private = RoomAdmissionConfig::new(Visibility::Private, ROOM, SPEC);
        mixed_private.allow_hotspot_mixed = true;
        assert!(RoomAdmission::new(mixed_private).is_ok());
    }

    #[test]
    fn hidden_room_requires_invite_and_player_ticket_is_one_time() {
        let (identity, mut room, algo, pk) = setup(Visibility::Hidden);
        // 直接输入房间号被拒
        assert_eq!(
            room.verify_join(Role::Player, Some(ROOM), None, false, NOW, algo, &pk),
            Err(AdmissionError::InviteRequired)
        );
        let issued = room
            .issue_invite_with_entropy(
                &identity,
                algo,
                &host_requester(),
                Role::Player,
                PSK,
                false,
                NOW,
                b"hidden-player",
            )
            .unwrap();
        assert_eq!(issued.code6(), ROOM);

        // 短串票据（链接省略 6 位码时由票据补全）
        let short = ShortInvite::parse(&issued.short_string).unwrap();
        let adm = room
            .verify_join(
                Role::Player,
                None,
                Some(&short.short_ticket),
                false,
                NOW + 10,
                algo,
                &pk,
            )
            .unwrap();
        assert_eq!(adm.code6, ROOM);
        assert!(adm.invite.is_some());
        assert!(!adm.from_lobby_card);

        // 未 commit 前可重复 verify（失败尝试不消耗）
        let adm_again = room
            .verify_join(
                Role::Player,
                Some(ROOM),
                Some(&issued.token()),
                false,
                NOW + 10,
                algo,
                &pk,
            )
            .unwrap();
        assert_eq!(
            adm.invite.as_ref().map(|c| c.ticket_id()),
            adm_again.invite.as_ref().map(|c| c.ticket_id())
        );
        assert!(!adm.invite.as_ref().unwrap().via_signed_token());
        assert!(adm_again.invite.as_ref().unwrap().via_signed_token());

        room.commit_join(&adm, NOW + 10).unwrap();
        assert_eq!(
            room.verify_join(
                Role::Player,
                Some(ROOM),
                Some(&short.short_ticket),
                false,
                NOW + 11,
                algo,
                &pk
            ),
            Err(AdmissionError::InviteUsed)
        );
        // 码不匹配直接拒绝
        assert_eq!(
            room.verify_join(
                Role::Player,
                Some(SPEC),
                Some(&short.short_ticket),
                false,
                NOW + 11,
                algo,
                &pk
            ),
            Err(AdmissionError::InvalidCode)
        );
        assert_eq!(
            AdmissionError::InviteUsed.to_join_reject_reason(),
            JoinRejectReason::InviteUsed
        );
        assert_eq!(
            AdmissionError::InviteRequired.to_join_reject_reason(),
            JoinRejectReason::InviteRequired
        );
    }

    #[test]
    fn hidden_spectator_ticket_is_reusable_until_expiry() {
        let (identity, mut room, algo, pk) = setup(Visibility::Hidden);
        let issued = room
            .issue_invite_with_entropy(
                &identity,
                algo,
                &host_requester(),
                Role::Spectator,
                PSK,
                false,
                NOW,
                b"hidden-spec",
            )
            .unwrap();
        assert_eq!(issued.code6(), SPEC);
        for offset in [0u64, 10, 599_999] {
            let adm = room
                .verify_join(
                    Role::Spectator,
                    Some(SPEC),
                    Some(&issued.short_ticket),
                    false,
                    NOW + offset,
                    algo,
                    &pk,
                )
                .unwrap();
            assert_eq!(adm.code6, SPEC);
            assert!(adm.invite.as_ref().unwrap().reusable());
            room.commit_join(&adm, NOW + offset).unwrap();
        }
        // 过期边界
        let err = room
            .verify_join(
                Role::Spectator,
                Some(SPEC),
                Some(&issued.token()),
                false,
                NOW + 600_000,
                algo,
                &pk,
            )
            .unwrap_err();
        assert_eq!(err, AdmissionError::InviteRequired);
        assert_eq!(
            err.to_join_reject_reason(),
            JoinRejectReason::InviteRequired
        );
    }

    #[test]
    fn private_and_public_lobby_card_and_code_rules() {
        for vis in [Visibility::Private, Visibility::Public] {
            let (identity, mut room, algo, pk) = setup(vis);
            // 正常码 + 口令（口令在别处校验）返回无票据准入
            let adm = room
                .verify_join(Role::Player, Some(ROOM), None, false, NOW, algo, &pk)
                .unwrap();
            assert!(adm.invite.is_none());
            assert_eq!(adm.code6, ROOM);
            let spec_adm = room
                .verify_join(Role::Spectator, Some(SPEC), None, false, NOW, algo, &pk)
                .unwrap();
            assert_eq!(spec_adm.code6, SPEC);
            // 错码/缺码被拒
            assert_eq!(
                room.verify_join(Role::Player, Some(SPEC), None, false, NOW, algo, &pk),
                Err(AdmissionError::InvalidCode)
            );
            assert_eq!(
                room.verify_join(Role::Player, None, None, false, NOW, algo, &pk),
                Err(AdmissionError::InvalidCode)
            );
            assert_eq!(
                AdmissionError::InvalidCode.to_join_reject_reason(),
                JoinRejectReason::BadCode
            );

            // 大厅卡片：只有公开房允许，省略 6 位码
            let card = room.verify_join(Role::Player, None, None, true, NOW, algo, &pk);
            match vis {
                Visibility::Public => {
                    let adm = card.unwrap();
                    assert!(adm.from_lobby_card);
                    assert_eq!(adm.code6, ROOM);
                }
                Visibility::Private => assert_eq!(card, Err(AdmissionError::InviteRequired)),
                Visibility::Hidden => unreachable!(),
            }

            // 私人/公开邀请票据同样可用
            let issued = room
                .issue_invite_with_entropy(
                    &identity,
                    algo,
                    &host_requester(),
                    Role::Player,
                    PSK,
                    false,
                    NOW,
                    b"ordinary-invite",
                )
                .unwrap();
            let invited = room
                .verify_join(
                    Role::Player,
                    None,
                    Some(&issued.short_ticket),
                    false,
                    NOW + 1,
                    algo,
                    &pk,
                )
                .unwrap();
            assert_eq!(invited.code6, ROOM);
            room.commit_join(&invited, NOW + 1).unwrap();
            assert_eq!(
                room.verify_join(
                    Role::Player,
                    Some(ROOM),
                    Some(&issued.short_ticket),
                    false,
                    NOW + 2,
                    algo,
                    &pk
                ),
                Err(AdmissionError::InviteUsed)
            );
        }
    }

    #[test]
    fn invite_permissions_by_visibility_and_game_phase() {
        // 隐藏房：只有房主可邀请
        let cfg = RoomAdmissionConfig::new(Visibility::Hidden, ROOM, SPEC);
        assert!(authorize_invite_request(&cfg, &host_requester(), Role::Player, false).is_ok());
        assert_eq!(
            authorize_invite_request(&cfg, &member_requester("m1"), Role::Player, false),
            Err(AdmissionError::InviteNotPermitted)
        );
        // 非成员不可邀请
        let outsider = InviteRequester {
            member_key: "x".to_owned(),
            is_host: false,
            is_member: false,
        };
        assert_eq!(
            authorize_invite_request(&cfg, &outsider, Role::Spectator, false),
            Err(AdmissionError::InviteNotPermitted)
        );

        // 私人房：allow_member_invite 开关
        let mut cfg = RoomAdmissionConfig::new(Visibility::Private, ROOM, SPEC);
        cfg.allow_member_invite = true;
        assert!(
            authorize_invite_request(&cfg, &member_requester("m1"), Role::Player, false).is_ok()
        );
        assert!(
            authorize_invite_request(&cfg, &member_requester("m1"), Role::Spectator, false).is_ok()
        );
        cfg.allow_member_invite = false;
        assert_eq!(
            authorize_invite_request(&cfg, &member_requester("m1"), Role::Player, false),
            Err(AdmissionError::InviteNotPermitted)
        );
        assert!(authorize_invite_request(&cfg, &host_requester(), Role::Spectator, false).is_ok());

        // 公开房：成员默认可邀请
        let cfg = RoomAdmissionConfig::new(Visibility::Public, ROOM, SPEC);
        assert!(
            authorize_invite_request(&cfg, &member_requester("m1"), Role::Spectator, false).is_ok()
        );

        // 对局中：玩家邀请不签发（连房主也不行）；观战邀请仅房主
        let cfg = RoomAdmissionConfig::new(Visibility::Private, ROOM, SPEC);
        assert_eq!(
            authorize_invite_request(&cfg, &host_requester(), Role::Player, true),
            Err(AdmissionError::InviteNotPermitted)
        );
        assert!(authorize_invite_request(&cfg, &host_requester(), Role::Spectator, true).is_ok());
        assert_eq!(
            authorize_invite_request(&cfg, &member_requester("m1"), Role::Spectator, true),
            Err(AdmissionError::InviteNotPermitted)
        );
    }

    #[test]
    fn invite_rate_limit_five_seconds_per_member_and_failed_attempt_not_counted() {
        let (identity, mut room, algo, _pk) = setup(Visibility::Private);
        let member = member_requester("member-1");
        // 权限失败（非成员）不占频控
        let outsider = InviteRequester {
            member_key: "member-1".to_owned(),
            is_host: false,
            is_member: false,
        };
        assert_eq!(
            room.issue_invite_with_entropy(
                &identity,
                algo,
                &outsider,
                Role::Player,
                PSK,
                false,
                NOW,
                b"x"
            ),
            Err(AdmissionError::InviteNotPermitted)
        );

        room.issue_invite_with_entropy(
            &identity,
            algo,
            &member,
            Role::Player,
            PSK,
            false,
            NOW,
            b"one",
        )
        .unwrap();
        assert_eq!(
            room.issue_invite_with_entropy(
                &identity,
                algo,
                &member,
                Role::Player,
                PSK,
                false,
                NOW + 4999,
                b"two"
            ),
            Err(AdmissionError::InviteRateLimited { retry_after_ms: 1 })
        );
        // 其他成员不受影响（不同 member_key）
        room.issue_invite_with_entropy(
            &identity,
            algo,
            &member_requester("member-2"),
            Role::Player,
            PSK,
            false,
            NOW + 4999,
            b"three",
        )
        .unwrap();
        // 到 5 秒可再次签发
        room.issue_invite_with_entropy(
            &identity,
            algo,
            &member,
            Role::Player,
            PSK,
            false,
            NOW + 5000,
            b"four",
        )
        .unwrap();
        assert_eq!(room.invites().len(), 3);

        // 房主豁免频控：同一时刻连续签发（玩家/观战合并）均成功，不检查也不写入 5 秒窗口。
        let host_player = room
            .issue_invite_with_entropy(
                &identity,
                algo,
                &host_requester(),
                Role::Player,
                PSK,
                false,
                NOW + 5_000,
                b"host-one",
            )
            .unwrap();
        let host_spectator = room
            .issue_invite_with_entropy(
                &identity,
                algo,
                &host_requester(),
                Role::Spectator,
                PSK,
                false,
                NOW + 5_000,
                b"host-two",
            )
            .unwrap();
        assert_ne!(host_player.token(), host_spectator.token());
        assert_eq!(room.invites().len(), 5);
        // 房主豁免不影响其他成员：member_key 为 "host-device" 的普通成员仍受窗口约束。
        let same_key_member = member_requester("host-device");
        room.issue_invite_with_entropy(
            &identity,
            algo,
            &same_key_member,
            Role::Player,
            PSK,
            false,
            NOW + 5_000,
            b"member-host-key-1",
        )
        .unwrap();
        assert_eq!(
            room.issue_invite_with_entropy(
                &identity,
                algo,
                &same_key_member,
                Role::Player,
                PSK,
                false,
                NOW + 5_001,
                b"member-host-key-2"
            ),
            Err(AdmissionError::InviteRateLimited {
                retry_after_ms: 4_999
            })
        );
        assert_eq!(room.invites().len(), 6);
    }

    #[test]
    fn hidden_switch_role_requires_one_time_player_ticket_while_normal_room_needs_none() {
        // 隐藏房：必须房主签发一次性玩家票据；被加入消耗后转职返回 invite_used
        let (identity, mut room, algo, pk) = setup(Visibility::Hidden);
        assert_eq!(
            room.verify_switch_to_player(None, NOW, algo, &pk),
            Err(AdmissionError::InviteRequired)
        );
        let player_ticket = room
            .issue_invite_with_entropy(
                &identity,
                algo,
                &host_requester(),
                Role::Player,
                PSK,
                false,
                NOW,
                b"switch-hidden",
            )
            .unwrap();
        let claim = room
            .verify_switch_to_player(Some(&player_ticket.short_ticket), NOW + 1, algo, &pk)
            .unwrap()
            .unwrap();
        room.consume_claim(&claim, NOW + 1).unwrap();
        // 已使用票据不能再次用于转职
        let err = room
            .verify_switch_to_player(Some(&player_ticket.short_ticket), NOW + 2, algo, &pk)
            .unwrap_err();
        assert_eq!(err, AdmissionError::InviteUsed);

        // 普通房：可无票据，也可携带未使用票据
        let (identity, mut room, algo, pk) = setup(Visibility::Private);
        assert_eq!(room.verify_switch_to_player(None, NOW, algo, &pk), Ok(None));
        let normal_ticket = room
            .issue_invite_with_entropy(
                &identity,
                algo,
                &host_requester(),
                Role::Player,
                PSK,
                false,
                NOW,
                b"switch-normal",
            )
            .unwrap();
        let claim = room
            .verify_switch_to_player(Some(&normal_ticket.token()), NOW + 1, algo, &pk)
            .unwrap()
            .unwrap();
        room.consume_claim(&claim, NOW + 1).unwrap();
        assert_eq!(
            room.verify_switch_to_player(Some(&normal_ticket.short_ticket), NOW + 2, algo, &pk),
            Err(AdmissionError::InviteUsed)
        );
    }
}
