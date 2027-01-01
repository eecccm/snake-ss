//! 设备长期身份文件落盘与自检（`identity-ed25519.key` / `identity-sm2.key` / `device_identity.json`）。
//!
//! 文件口径（方案 §11 / §12.1）：
//! - `identity-ed25519.key`：Ed25519 私钥种子（32 字节小写十六进制，一行，仅本机可读）；
//! - `identity-sm2.key`：SM2 私钥标量（32 字节大端小写十六进制，一行，仅本机可读）；
//! - `device_identity.json`：公开自检记录（schema、`device_id`、双公钥 hex 与公钥指纹），不含任何私钥。
//!
//! 安全行为：
//! - 两个私钥文件都不存在且没有 `device_identity.json` 时，生成新的双密钥身份并落盘；
//! - 只存在其中一个私钥文件、或只有记录没有私钥时，**拒绝自动重建**（避免 `device_id` 悄悄变化导致
//!   拉黑名单 / `rejoin_token` 绑定失效），返回错误由上层提示用户；
//! - `device_identity.json` 缺失或内容损坏时，可由两个有效私钥重新生成记录；
//! - 记录存在且可解析但与私钥不一致时，返回 `RecordMismatch`，不覆盖现场；
//! - 写入采用同目录临时文件 + `rename` 原子替换；Unix 下密钥文件权限设为 `0600`，新建目录设为 `0700`。
//!   Windows 依赖用户目录 ACL；Android 后续应改用系统密钥库（Keystore）保护，不直接存明文文件。

use crate::SigAlgo;
use crate::crypto::DeviceIdentity;
use crate::device::pubkey_fingerprint;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const IDENTITY_ED25519_FILE: &str = "identity-ed25519.key";
pub const IDENTITY_SM2_FILE: &str = "identity-sm2.key";
pub const DEVICE_IDENTITY_FILE: &str = "device_identity.json";
pub const DEVICE_IDENTITY_SCHEMA: &str = "snake-device-identity/1";

/// `device_identity.json` 的结构（仅公开信息，绝不写入私钥）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceIdentityRecord {
    pub schema: String,
    pub device_id: String,
    pub ed25519_pub: String,
    pub sm2_pub: String,
    pub ed25519_fp: String,
    pub sm2_fp: String,
}

impl DeviceIdentityRecord {
    pub fn from_identity(identity: &DeviceIdentity) -> Self {
        let keys = identity.public_keys();
        let pubkeys = identity.device_pubkeys_hex();
        Self {
            schema: DEVICE_IDENTITY_SCHEMA.to_owned(),
            device_id: identity.device_id(),
            ed25519_pub: pubkeys.ed25519,
            sm2_pub: pubkeys.sm2,
            ed25519_fp: pubkey_fingerprint(SigAlgo::Ed25519, &keys.ed25519),
            sm2_fp: pubkey_fingerprint(SigAlgo::Sm2, &keys.sm2),
        }
    }

    /// 返回第一个不一致的字段名；完全匹配返回 `Ok(())`。
    pub fn check_matches(&self, identity: &DeviceIdentity) -> Result<(), &'static str> {
        let expected = Self::from_identity(identity);
        if self.schema != expected.schema {
            return Err("schema");
        }
        if self.device_id != expected.device_id {
            return Err("device_id");
        }
        if self.ed25519_pub != expected.ed25519_pub {
            return Err("ed25519_pub");
        }
        if self.sm2_pub != expected.sm2_pub {
            return Err("sm2_pub");
        }
        if self.ed25519_fp != expected.ed25519_fp {
            return Err("ed25519_fp");
        }
        if self.sm2_fp != expected.sm2_fp {
            return Err("sm2_fp");
        }
        Ok(())
    }
}

/// 加载/创建结果。
#[derive(Debug, Clone)]
pub struct LoadedIdentity {
    pub identity: DeviceIdentity,
    /// 本次调用新生成了双密钥身份。
    pub created: bool,
    /// 本次调用重建了缺失或损坏的 `device_identity.json`（私钥未变）。
    pub record_rebuilt: bool,
}

/// 身份文件读写错误。
#[derive(Debug)]
pub enum IdentityStoreError {
    Io(io::Error),
    /// 私钥文件不是 64 位有效十六进制或不是合法标量。
    InvalidKeyFile {
        file: &'static str,
    },
    /// 两个私钥文件只存在一个，拒绝自动重建。
    PartialIdentity {
        missing: &'static str,
    },
    /// 只有 `device_identity.json` 但没有任何私钥，拒绝自动生成身份覆盖记录。
    RecordWithoutKeys,
    /// `device_identity.json` 与私钥派生结果不一致。
    RecordMismatch {
        field: &'static str,
    },
}

impl std::fmt::Display for IdentityStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IdentityStoreError::Io(e) => write!(f, "身份文件读写失败：{e}"),
            IdentityStoreError::InvalidKeyFile { file } => {
                write!(f, "身份私钥文件 {file} 格式无效（应为 64 位十六进制）")
            }
            IdentityStoreError::PartialIdentity { missing } => write!(
                f,
                "身份密钥不完整：缺少 {missing}；为避免设备标识变化，已拒绝自动重新生成"
            ),
            IdentityStoreError::RecordWithoutKeys => {
                write!(
                    f,
                    "存在 {DEVICE_IDENTITY_FILE} 但缺少身份私钥文件；已拒绝自动生成新身份"
                )
            }
            IdentityStoreError::RecordMismatch { field } => {
                write!(f, "{DEVICE_IDENTITY_FILE} 与身份私钥不一致（字段 {field}）")
            }
        }
    }
}

impl std::error::Error for IdentityStoreError {}

impl From<io::Error> for IdentityStoreError {
    fn from(value: io::Error) -> Self {
        IdentityStoreError::Io(value)
    }
}

/// 加载或首次生成设备身份（目录不存在时自动创建）。
///
/// 首次启动：生成 Ed25519 + SM2 双长期密钥并写入两个私钥文件与 `device_identity.json`。
/// 后续启动：读取两把私钥派生 `device_id`，校验自检记录；记录缺失/损坏时重建记录。
pub fn load_or_create_identity(dir: &Path) -> Result<LoadedIdentity, IdentityStoreError> {
    let dir_existed = dir.exists();
    if !dir_existed {
        fs::create_dir_all(dir)?;
        restrict_new_dir(dir);
    }

    let ed_path = dir.join(IDENTITY_ED25519_FILE);
    let sm2_path = dir.join(IDENTITY_SM2_FILE);
    let record_path = dir.join(DEVICE_IDENTITY_FILE);

    let ed_exists = ed_path.exists();
    let sm2_exists = sm2_path.exists();
    let record_exists = record_path.exists();

    match (ed_exists, sm2_exists) {
        (false, false) => {
            if record_exists {
                return Err(IdentityStoreError::RecordWithoutKeys);
            }
            let identity = DeviceIdentity::generate()
                .map_err(|_| IdentityStoreError::Io(io::Error::other("生成设备身份密钥失败")))?;
            if let Err(err) = persist_new_identity(&ed_path, &sm2_path, &record_path, &identity) {
                // 首次落盘失败时清理本次已写入的文件，避免留下半套身份。
                let _ = fs::remove_file(&ed_path);
                let _ = fs::remove_file(&sm2_path);
                let _ = fs::remove_file(&record_path);
                return Err(err);
            }
            Ok(LoadedIdentity {
                identity,
                created: true,
                record_rebuilt: false,
            })
        }
        (false, true) => Err(IdentityStoreError::PartialIdentity {
            missing: IDENTITY_ED25519_FILE,
        }),
        (true, false) => Err(IdentityStoreError::PartialIdentity {
            missing: IDENTITY_SM2_FILE,
        }),
        (true, true) => {
            let ed_hex = read_key_hex(&ed_path, IDENTITY_ED25519_FILE)?;
            let sm2_hex = read_key_hex(&sm2_path, IDENTITY_SM2_FILE)?;
            let identity = DeviceIdentity::from_secret_hex(&ed_hex, &sm2_hex).map_err(|_| {
                IdentityStoreError::InvalidKeyFile {
                    file: IDENTITY_SM2_FILE,
                }
            })?;

            let record_rebuilt = match fs::read_to_string(&record_path) {
                Ok(raw) => match serde_json::from_str::<DeviceIdentityRecord>(&raw) {
                    Ok(record) => {
                        record
                            .check_matches(&identity)
                            .map_err(|field| IdentityStoreError::RecordMismatch { field })?;
                        false
                    }
                    Err(_) => {
                        write_record(&record_path, &identity)?;
                        true
                    }
                },
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    write_record(&record_path, &identity)?;
                    true
                }
                Err(e) => return Err(IdentityStoreError::Io(e)),
            };

            Ok(LoadedIdentity {
                identity,
                created: false,
                record_rebuilt,
            })
        }
    }
}

fn persist_new_identity(
    ed_path: &Path,
    sm2_path: &Path,
    record_path: &Path,
    identity: &DeviceIdentity,
) -> Result<(), IdentityStoreError> {
    write_atomic(
        ed_path,
        format!("{}\n", identity.ed25519_secret_hex()).as_bytes(),
        true,
    )?;
    write_atomic(
        sm2_path,
        format!("{}\n", identity.sm2_secret_hex()).as_bytes(),
        true,
    )?;
    write_record(record_path, identity)?;
    Ok(())
}

fn write_record(path: &Path, identity: &DeviceIdentity) -> Result<(), IdentityStoreError> {
    let record = DeviceIdentityRecord::from_identity(identity);
    let mut json = serde_json::to_string_pretty(&record)
        .map_err(|e| IdentityStoreError::Io(io::Error::other(e)))?;
    json.push('\n');
    write_atomic(path, json.as_bytes(), false)?;
    Ok(())
}

fn read_key_hex(path: &Path, file: &'static str) -> Result<String, IdentityStoreError> {
    let raw = fs::read_to_string(path)?;
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(IdentityStoreError::InvalidKeyFile { file });
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn write_atomic(path: &Path, bytes: &[u8], private: bool) -> io::Result<()> {
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("identity");
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp: PathBuf = parent.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));

    let result = (|| -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            if private {
                options.mode(0o600);
            }
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        }
        let _ = private;
        fs::rename(&tmp, path)
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn restrict_new_dir(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "snake-ss-identity-{tag}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn fresh_directory_generates_persists_and_reloads() {
        let temp = TempDir::new("fresh");
        let loaded = load_or_create_identity(temp.path()).unwrap();
        assert!(loaded.created);
        assert!(!loaded.record_rebuilt);
        let ed_path = temp.path().join(IDENTITY_ED25519_FILE);
        let sm2_path = temp.path().join(IDENTITY_SM2_FILE);
        let record_path = temp.path().join(DEVICE_IDENTITY_FILE);
        assert!(ed_path.exists() && sm2_path.exists() && record_path.exists());

        let ed_raw = fs::read_to_string(&ed_path).unwrap();
        let sm2_raw = fs::read_to_string(&sm2_path).unwrap();
        assert_eq!(ed_raw.trim().len(), 64);
        assert_eq!(sm2_raw.trim().len(), 64);
        assert!(ed_raw.ends_with('\n') && sm2_raw.ends_with('\n'));

        let record_raw = fs::read_to_string(&record_path).unwrap();
        let record: DeviceIdentityRecord = serde_json::from_str(&record_raw).unwrap();
        assert_eq!(record.schema, DEVICE_IDENTITY_SCHEMA);
        assert_eq!(record.device_id, loaded.identity.device_id());
        let keys = loaded.identity.public_keys();
        assert_eq!(
            record.ed25519_fp,
            pubkey_fingerprint(SigAlgo::Ed25519, &keys.ed25519)
        );
        assert_eq!(record.sm2_fp, pubkey_fingerprint(SigAlgo::Sm2, &keys.sm2));
        // 自检记录不包含任何私钥。
        assert!(!record_raw.contains(loaded.identity.ed25519_secret_hex().as_str()));
        assert!(!record_raw.contains(loaded.identity.sm2_secret_hex().as_str()));

        let again = load_or_create_identity(temp.path()).unwrap();
        assert!(!again.created);
        assert!(!again.record_rebuilt);
        assert_eq!(again.identity.device_id(), loaded.identity.device_id());
        assert_eq!(
            again.identity.ed25519_secret_hex(),
            loaded.identity.ed25519_secret_hex()
        );
        assert_eq!(
            again.identity.sm2_secret_hex(),
            loaded.identity.sm2_secret_hex()
        );
    }

    #[test]
    fn partial_identity_refuses_regeneration() {
        // 缺少 SM2 私钥：不重建、不覆盖 Ed25519 私钥与记录。
        let temp = TempDir::new("partial_sm2");
        load_or_create_identity(temp.path()).unwrap();
        let ed_path = temp.path().join(IDENTITY_ED25519_FILE);
        let sm2_path = temp.path().join(IDENTITY_SM2_FILE);
        let record_path = temp.path().join(DEVICE_IDENTITY_FILE);
        let ed_before = fs::read(&ed_path).unwrap();
        let record_before = fs::read(&record_path).unwrap();

        fs::remove_file(&sm2_path).unwrap();
        let err = load_or_create_identity(temp.path()).unwrap_err();
        match err {
            IdentityStoreError::PartialIdentity { missing } => {
                assert_eq!(missing, IDENTITY_SM2_FILE);
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert_eq!(fs::read(&ed_path).unwrap(), ed_before);
        assert_eq!(fs::read(&record_path).unwrap(), record_before);
        assert!(!sm2_path.exists());

        // 缺少 Ed25519 私钥：同样拒绝，不创建新身份。
        let temp2 = TempDir::new("partial_ed");
        load_or_create_identity(temp2.path()).unwrap();
        let ed_path2 = temp2.path().join(IDENTITY_ED25519_FILE);
        let sm2_path2 = temp2.path().join(IDENTITY_SM2_FILE);
        let record_path2 = temp2.path().join(DEVICE_IDENTITY_FILE);
        let sm2_before = fs::read(&sm2_path2).unwrap();
        let record_before2 = fs::read(&record_path2).unwrap();

        fs::remove_file(&ed_path2).unwrap();
        let err2 = load_or_create_identity(temp2.path()).unwrap_err();
        match err2 {
            IdentityStoreError::PartialIdentity { missing } => {
                assert_eq!(missing, IDENTITY_ED25519_FILE);
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert_eq!(fs::read(&sm2_path2).unwrap(), sm2_before);
        assert_eq!(fs::read(&record_path2).unwrap(), record_before2);
        assert!(!ed_path2.exists());
    }

    #[test]
    fn missing_or_corrupt_record_is_rebuilt_from_keys() {
        let temp = TempDir::new("rebuild");
        let loaded = load_or_create_identity(temp.path()).unwrap();
        let record_path = temp.path().join(DEVICE_IDENTITY_FILE);

        fs::remove_file(&record_path).unwrap();
        let rebuilt = load_or_create_identity(temp.path()).unwrap();
        assert!(!rebuilt.created);
        assert!(rebuilt.record_rebuilt);
        assert_eq!(rebuilt.identity.device_id(), loaded.identity.device_id());
        let parsed: DeviceIdentityRecord =
            serde_json::from_str(&fs::read_to_string(&record_path).unwrap()).unwrap();
        assert_eq!(parsed.device_id, loaded.identity.device_id());

        fs::write(&record_path, b"{not valid json").unwrap();
        let rebuilt2 = load_or_create_identity(temp.path()).unwrap();
        assert!(!rebuilt2.created);
        assert!(rebuilt2.record_rebuilt);
        assert_eq!(rebuilt2.identity.device_id(), loaded.identity.device_id());
        let parsed2: DeviceIdentityRecord =
            serde_json::from_str(&fs::read_to_string(&record_path).unwrap()).unwrap();
        assert_eq!(parsed2.device_id, loaded.identity.device_id());
    }

    #[test]
    fn record_without_keys_refuses_regeneration() {
        let temp = TempDir::new("record_only");
        fs::create_dir_all(temp.path()).unwrap();
        let record_path = temp.path().join(DEVICE_IDENTITY_FILE);
        fs::write(&record_path, b"{}").unwrap();
        let err = load_or_create_identity(temp.path()).unwrap_err();
        assert!(matches!(err, IdentityStoreError::RecordWithoutKeys));
        assert!(!temp.path().join(IDENTITY_ED25519_FILE).exists());
        assert!(!temp.path().join(IDENTITY_SM2_FILE).exists());
        assert_eq!(fs::read(&record_path).unwrap(), b"{}");
    }

    #[test]
    fn invalid_key_file_is_rejected_without_overwrite() {
        let temp = TempDir::new("invalid_key");
        load_or_create_identity(temp.path()).unwrap();
        let ed_path = temp.path().join(IDENTITY_ED25519_FILE);
        fs::write(&ed_path, b"zz\n").unwrap();
        let err = load_or_create_identity(temp.path()).unwrap_err();
        match err {
            IdentityStoreError::InvalidKeyFile { file } => {
                assert_eq!(file, IDENTITY_ED25519_FILE);
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert_eq!(fs::read(&ed_path).unwrap(), b"zz\n");
    }

    #[test]
    fn record_mismatch_is_rejected() {
        let temp = TempDir::new("mismatch");
        load_or_create_identity(temp.path()).unwrap();
        let record_path = temp.path().join(DEVICE_IDENTITY_FILE);
        let mut record: DeviceIdentityRecord =
            serde_json::from_str(&fs::read_to_string(&record_path).unwrap()).unwrap();
        let original = fs::read_to_string(&record_path).unwrap();
        record.device_id = "0".repeat(64);
        fs::write(&record_path, serde_json::to_string_pretty(&record).unwrap()).unwrap();
        let err = load_or_create_identity(temp.path()).unwrap_err();
        match err {
            IdentityStoreError::RecordMismatch { field } => assert_eq!(field, "device_id"),
            other => panic!("unexpected error: {other:?}"),
        }
        // 不覆盖现场记录。
        assert_ne!(fs::read_to_string(&record_path).unwrap(), original);
    }

    #[cfg(unix)]
    #[test]
    fn unix_permissions_are_restricted_for_new_identity() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new("perms");
        let loaded = load_or_create_identity(temp.path()).unwrap();
        assert!(loaded.created);
        for name in [IDENTITY_ED25519_FILE, IDENTITY_SM2_FILE] {
            let mode = fs::metadata(temp.path().join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{name} mode = {mode:o}");
        }
        let dir_mode = fs::metadata(temp.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
    }
}
