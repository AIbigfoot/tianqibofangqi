//! 隐私与安全护盾（Step 1C）：
//! 1. **敏感凭据加密存储**：通过 Windows Credential Manager（`keyring`）保存 LLM API Key 与站点 Cookie，
//!    启动时自动迁移并抹除 `cinema.db` 中遗留的明文凭据。
//! 2. **PIN 应用锁**：加盐 SHA-256 哈希落库（永不存明文 PIN），支持启动锁定与空闲自动锁定。
//! 3. **全局老板键状态**：支持快捷键自定义（默认 `Alt+X`）与隐身/恢复状态追踪。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use cinema_infra::db::Database;
use cinema_infra::subtitle_repo::SettingRepo;
use sha2::{Digest, Sha256};

const KEYRING_SERVICE: &str = "com.cinema.desktop";
/// 写入 `setting` 表的哨兵值：表示真实密钥已安全迁移到系统凭据管理器。
pub const KEYRING_SENTINEL: &str = "__keyring__";

pub const KEY_PIN_HASH: &str = "privacy.pin_hash";
pub const KEY_PIN_SALT: &str = "privacy.pin_salt";
pub const KEY_IDLE_LOCK_MINUTES: &str = "privacy.idle_lock_minutes";
pub const KEY_BOSS_KEY: &str = "privacy.boss_key";
pub const DEFAULT_BOSS_KEY: &str = "Alt+X";

/// 运行期隐私锁状态。
pub struct PrivacyRuntime {
    /// 当前是否处于应用锁锁定态（要求输入 PIN 解锁）。
    pub locked: AtomicBool,
    /// 当前是否处于老板键隐身态。
    pub boss_hidden: AtomicBool,
}

impl PrivacyRuntime {
    pub fn new(start_locked: bool) -> Self {
        Self {
            locked: AtomicBool::new(start_locked),
            boss_hidden: AtomicBool::new(false),
        }
    }

    pub fn is_locked(&self) -> bool {
        self.locked.load(Ordering::SeqCst)
    }

    pub fn set_locked(&self, locked: bool) {
        self.locked.store(locked, Ordering::SeqCst);
    }

    pub fn is_boss_hidden(&self) -> bool {
        self.boss_hidden.load(Ordering::SeqCst)
    }

    pub fn set_boss_hidden(&self, hidden: bool) {
        self.boss_hidden.store(hidden, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------
// 系统凭据管理器（keyring / Windows Credential Manager）
// ---------------------------------------------------------------------------

/// 读取敏感凭据：优先从系统凭据管理器取；若尚未迁移且 DB 仍有明文则兜底读取。
pub fn read_secret(db: &Database, setting_key: &str) -> String {
    if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, setting_key) {
        if let Ok(secret) = entry.get_password() {
            if !secret.is_empty() {
                return secret;
            }
        }
    }
    let stored = SettingRepo::get(db.conn(), setting_key)
        .ok()
        .flatten()
        .unwrap_or_default();
    if stored == KEYRING_SENTINEL {
        String::new()
    } else {
        stored
    }
}

/// 写入敏感凭据：写入 Windows Credential Manager 并在 DB 仅留哨兵值（或清空）。
/// 若当前环境系统凭据不可用（例如极少数精简/无桌面会话环境），降级回 DB 写入并返回警告日志。
pub fn write_secret(db: &Database, setting_key: &str, value: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, setting_key) {
            let _ = entry.delete_credential();
        }
        SettingRepo::set(db.conn(), setting_key, "").map_err(|e| e.to_string())?;
        return Ok(());
    }
    match keyring::Entry::new(KEYRING_SERVICE, setting_key)
        .and_then(|entry| entry.set_password(trimmed))
    {
        Ok(()) => {
            SettingRepo::set(db.conn(), setting_key, KEYRING_SENTINEL)
                .map_err(|e| e.to_string())?;
            Ok(())
        }
        Err(err) => {
            eprintln!("[安全] 系统凭据写入失败（{setting_key}）：{err}，暂回退本地设置表");
            SettingRepo::set(db.conn(), setting_key, trimmed).map_err(|e| e.to_string())?;
            Ok(())
        }
    }
}

/// 启动迁移：将 `setting` 表中遗留的明文敏感键迁入系统凭据管理器，并覆盖为哨兵值。
pub fn migrate_plaintext_secrets(db: &Database, keys: &[&str]) -> usize {
    let mut migrated = 0usize;
    for &key in keys {
        let Ok(Some(raw)) = SettingRepo::get(db.conn(), key) else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == KEYRING_SENTINEL {
            continue;
        }
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, key) {
            if entry.set_password(trimmed).is_ok()
                && SettingRepo::set(db.conn(), key, KEYRING_SENTINEL).is_ok()
            {
                migrated += 1;
            }
        }
    }
    migrated
}

// ---------------------------------------------------------------------------
// PIN 应用锁（加盐 SHA-256，不落明文）
// ---------------------------------------------------------------------------

pub fn pin_enabled(db: &Database) -> bool {
    SettingRepo::get(db.conn(), KEY_PIN_HASH)
        .ok()
        .flatten()
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}

pub fn verify_pin(db: &Database, candidate: &str) -> bool {
    let Ok(Some(expected)) = SettingRepo::get(db.conn(), KEY_PIN_HASH) else {
        return true; // 未启用 PIN
    };
    if expected.trim().is_empty() {
        return true;
    }
    let salt = SettingRepo::get(db.conn(), KEY_PIN_SALT)
        .ok()
        .flatten()
        .unwrap_or_default();
    hash_pin(candidate.trim(), &salt) == expected.trim()
}

pub fn set_pin(db: &Database, current_pin: Option<&str>, new_pin: &str) -> Result<bool, String> {
    if pin_enabled(db) {
        let provided = current_pin.unwrap_or("");
        if !verify_pin(db, provided) {
            return Err("当前 PIN 码不正确".to_string());
        }
    }
    let next = new_pin.trim();
    if next.is_empty() {
        SettingRepo::set(db.conn(), KEY_PIN_HASH, "").map_err(|e| e.to_string())?;
        SettingRepo::set(db.conn(), KEY_PIN_SALT, "").map_err(|e| e.to_string())?;
        return Ok(false);
    }
    if next.len() < 4 || next.len() > 8 || !next.chars().all(|c| c.is_ascii_digit()) {
        return Err("PIN 码需为 4 至 8 位数字".to_string());
    }
    let salt = make_salt();
    let digest = hash_pin(next, &salt);
    SettingRepo::set(db.conn(), KEY_PIN_SALT, &salt).map_err(|e| e.to_string())?;
    SettingRepo::set(db.conn(), KEY_PIN_HASH, &digest).map_err(|e| e.to_string())?;
    Ok(true)
}

pub fn idle_lock_minutes(db: &Database) -> u32 {
    SettingRepo::get(db.conn(), KEY_IDLE_LOCK_MINUTES)
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

pub fn set_idle_lock_minutes(db: &Database, minutes: u32) -> Result<u32, String> {
    let clamped = minutes.min(240);
    SettingRepo::set(db.conn(), KEY_IDLE_LOCK_MINUTES, &clamped.to_string())
        .map_err(|e| e.to_string())?;
    Ok(clamped)
}

pub fn boss_key_shortcut(db: &Database) -> String {
    SettingRepo::get(db.conn(), KEY_BOSS_KEY)
        .ok()
        .flatten()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_BOSS_KEY.to_owned())
}

pub fn hash_pin(pin: &str, salt: &str) -> String {
    // 迭代拉伸 4096 轮，防离线暴力枚举 4–8 位数字 PIN
    let mut acc = format!("cinema-pin-v1:{salt}:{pin}").into_bytes();
    for _ in 0..4096 {
        let mut hasher = Sha256::new();
        hasher.update(&acc);
        hasher.update(salt.as_bytes());
        acc = hasher.finalize().to_vec();
    }
    acc.iter().map(|b| format!("{b:02x}")).collect()
}

fn make_salt() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let mut hasher = Sha256::new();
    hasher.update(nanos.to_le_bytes());
    hasher.update(pid.to_le_bytes());
    hasher
        .finalize()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_set_verify_and_clear_roundtrip() {
        let db = Database::open_in_memory().unwrap();
        db.migrate().unwrap();

        assert!(!pin_enabled(&db));
        assert!(set_pin(&db, None, "12").is_err());
        assert!(set_pin(&db, None, "abcd").is_err());

        assert!(set_pin(&db, None, "2468").unwrap());
        assert!(pin_enabled(&db));
        assert!(verify_pin(&db, "2468"));
        assert!(!verify_pin(&db, "1357"));

        // 校验旧 PIN 失败不得改密
        assert!(set_pin(&db, Some("0000"), "9999").is_err());
        assert!(verify_pin(&db, "2468"));

        // 正确旧 PIN 可清空关闭
        assert!(!set_pin(&db, Some("2468"), "").unwrap());
        assert!(!pin_enabled(&db));
    }
}
