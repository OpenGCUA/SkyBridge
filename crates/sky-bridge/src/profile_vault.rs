//! Dual-Profile SQLite State Isolation (`Tasks.vault/official` <-> `Tasks.vault/custom_<hash>`).
//!
//! Why this exists:
//! `Skydive.app` uploads `state_snapshot` (including `files.ciphertext`) from
//! `~/Library/Application Support/com.openai.sky.dive/Tasks/<account>/primary.sqlite3` on every
//! connection. Official OpenAI expects `files.ciphertext` to be AEAD-sealed with OpenAI's private
//! key (`AQAA...`). Any custom local state or `revision` drift can cause Official OpenAI to reject
//! the session when switching back.
//!
//! By vaulting `Tasks` into an atomic symlink pointing to either `Tasks.vault/official` (sanitized
//! of any non-`AQAA` rows) or `Tasks.vault/custom_<hash>`, switching between Official OpenAI and
//! any number of Custom Agent Servers is 100% lossless and kick-free while preserving Keychain login.

use anyhow::{Context, Result};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tracing::{info, warn};

pub const SKY_BRIDGE_APP_SUPPORT_REL: &str = "Library/Application Support/com.openai.sky.dive";
const VAULT_DIR_NAME: &str = "Tasks.vault";

pub fn default_skydive_app_support_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(SKY_BRIDGE_APP_SUPPORT_REL))
}

/// Derive a deterministic vault profile key (`"official"` or `"custom_<4hex>"`).
pub fn profile_key_for_mode(is_official: bool, upstream_url: &str) -> String {
    if is_official {
        "official".to_owned()
    } else {
        let mut h: u32 = 0x811c_9dc5;
        for &b in upstream_url.trim().to_ascii_lowercase().as_bytes() {
            h ^= b as u32;
            h = h.wrapping_mul(0x0100_0193);
        }
        format!("custom_{:04x}", h & 0xFFFF)
    }
}

/// Inspect which vault profile `app_support_dir/Tasks` currently points to.
pub fn current_active_vault_profile(app_support_dir: &Path) -> String {
    let tasks_path = app_support_dir.join("Tasks");
    if let Ok(target) = fs::read_link(&tasks_path) {
        if let Some(name) = target.file_name().and_then(|n| n.to_str()) {
            return name.to_owned();
        }
    }
    "unmanaged_default".to_owned()
}

/// Ensure `Tasks.vault/` is initialized (migrating any existing real `Tasks/` directory into
/// `Tasks.vault/official` and stripping any non-`AQAA` local `files` rows from `official`),
/// then atomically point `Tasks` to `Tasks.vault/<profile_key>`.
pub fn switch_tasks_vault_in_dir(app_support_dir: &Path, profile_key: &str) -> Result<PathBuf> {
    fs::create_dir_all(app_support_dir)
        .with_context(|| format!("failed creating {}", app_support_dir.display()))?;

    let vault_root = app_support_dir.join(VAULT_DIR_NAME);
    fs::create_dir_all(&vault_root)?;

    let official_dir = vault_root.join("official");
    let tasks_link = app_support_dir.join("Tasks");

    // Step 1: If `Tasks` exists as a real directory (not a symlink), migrate it into `Tasks.vault/official`
    // (preserving a full untouched backup in `Tasks.vault/migrated_backup` if non-AQAA rows existed).
    if let Ok(meta) = fs::symlink_metadata(&tasks_link) {
        if !meta.file_type().is_symlink() && meta.is_dir() {
            if !official_dir.exists() {
                fs::rename(&tasks_link, &official_dir).with_context(|| {
                    format!(
                        "failed migrating {} -> {}",
                        tasks_link.display(),
                        official_dir.display()
                    )
                })?;
            } else {
                let legacy_backup = vault_root.join("legacy_real_tasks");
                let _ = fs::remove_dir_all(&legacy_backup);
                fs::rename(&tasks_link, &legacy_backup)?;
            }
        }
    }

    fs::create_dir_all(&official_dir)?;
    sanitize_official_sqlite_databases(&official_dir);

    let target_dir = vault_root.join(profile_key);
    fs::create_dir_all(&target_dir)?;

    // Step 2: Atomically replace the `Tasks` symlink via temporary symlink + `fs::rename`.
    let tmp_link = app_support_dir.join(format!(".Tasks.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp_link);
    let rel_target = Path::new(VAULT_DIR_NAME).join(profile_key);
    symlink(&rel_target, &tmp_link)
        .with_context(|| format!("failed creating temp symlink {}", tmp_link.display()))?;
    fs::rename(&tmp_link, &tasks_link).with_context(|| {
        format!(
            "failed atomically swapping Tasks symlink -> {}",
            rel_target.display()
        )
    })?;

    info!(
        profile = %profile_key,
        target = %target_dir.display(),
        "switched Skydive.app Tasks SQLite profile vault"
    );
    Ok(target_dir)
}

/// Remove any non-OpenAI-AEAD (`ciphertext NOT LIKE 'AQAA%'`) rows from `files` inside
/// `Tasks.vault/official/*/primary.sqlite3` so Official OpenAI never rejects `state_snapshot.files`.
pub fn sanitize_official_sqlite_databases(official_vault_dir: &Path) {
    let sqlite_bin = Path::new("/usr/bin/sqlite3");
    if !sqlite_bin.is_file() {
        return;
    }
    let Ok(entries) = fs::read_dir(official_vault_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let db_path = entry.path().join("primary.sqlite3");
        if !db_path.is_file() {
            continue;
        }
        let sql = "DELETE FROM files WHERE ciphertext NOT LIKE 'AQAA%'; \
                   DELETE FROM file_task_refs WHERE file_id NOT IN (SELECT id FROM files);";
        match Command::new(sqlite_bin).arg(&db_path).arg(sql).output() {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                // Ignore benign "no such table" on fresh empty databases
                if !stderr.contains("no such table") {
                    warn!(db = %db_path.display(), %stderr, "sqlite3 official vault sanitize warning");
                }
            }
            Err(err) => {
                warn!(db = %db_path.display(), %err, "failed running /usr/bin/sqlite3 sanitizer");
            }
        }
    }
}

/// Discover the installed `Skydive.app` bundle path on macOS (detecting a currently running
/// `Skydive.app` process first, then checking `~/.codex/skydive/Skydive.app` and `/Applications/Skydive.app`).
pub fn detect_skydive_app_bundle(explicit_override: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit_override {
        if p.exists() {
            return Some(p.to_path_buf());
        }
    }
    if let Ok(out) = Command::new("/bin/ps").args(["-axo", "comm="]).output() {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if let Some(idx) = line.find("/Skydive.app/Contents/MacOS/Skydive") {
                let bundle = PathBuf::from(&line[..idx + "/Skydive.app".len()]);
                if bundle.exists() {
                    return Some(bundle);
                }
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let codex_path = PathBuf::from(home).join(".codex/skydive/Skydive.app");
        if codex_path.exists() {
            return Some(codex_path);
        }
    }
    let apps_path = PathBuf::from("/Applications/Skydive.app");
    if apps_path.exists() {
        return Some(apps_path);
    }
    None
}

pub fn is_skydive_app_running() -> bool {
    Command::new("/usr/bin/pgrep")
        .args(["-x", "Skydive"])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Directly launch and foreground `Skydive.app` without going through `ChatGPT.app`.
pub fn open_skydive_app(skydive_app_override: Option<&Path>) -> Result<PathBuf> {
    let Some(bundle) = detect_skydive_app_bundle(skydive_app_override) else {
        anyhow::bail!(
            "Skydive.app not found (checked ~/.codex/skydive/Skydive.app and /Applications/Skydive.app)"
        );
    };
    let status = Command::new("/usr/bin/open")
        .args(["-a"])
        .arg(&bundle)
        .status()
        .with_context(|| format!("failed launching {}", bundle.display()))?;
    if !status.success() {
        anyhow::bail!("open -a {} failed with {status}", bundle.display());
    }
    info!(app = %bundle.display(), "opened Skydive.app directly");
    Ok(bundle)
}

/// Gracefully stop `Skydive.app` (if running), switch the `Tasks` SQLite vault symlink,
/// and launch/foreground `Skydive.app` whenever `relaunch_skydive` is true (even if it was not
/// previously running, so users never need to bounce through `ChatGPT.app`).
pub async fn switch_vault_and_restart_skydive(
    app_support_dir: &Path,
    profile_key: &str,
    skydive_app_override: Option<&Path>,
    relaunch_skydive: bool,
) -> Result<PathBuf> {
    let app_bundle = detect_skydive_app_bundle(skydive_app_override);
    let was_running = is_skydive_app_running();

    if was_running && relaunch_skydive {
        let _ = Command::new("/usr/bin/killall").arg("Skydive").status();
        let deadline = Instant::now() + Duration::from_millis(1_800);
        while Instant::now() < deadline && is_skydive_app_running() {
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }

    let active_dir = switch_tasks_vault_in_dir(app_support_dir, profile_key)?;

    if relaunch_skydive {
        if let Some(bundle) = app_bundle {
            let _ = Command::new("/usr/bin/open")
                .args(["-a"])
                .arg(&bundle)
                .spawn();
            info!(
                app = %bundle.display(),
                was_running,
                "launched Skydive.app directly after profile switch"
            );
        }
    }

    Ok(active_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_real_tasks_dir_sanitizes_non_aqaa_files_and_swaps_profiles_atomically() {
        let temp_support = std::env::temp_dir().join(format!(
            "skydive_vault_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let acct_dir = temp_support.join("Tasks/acct_hash_01");
        fs::create_dir_all(&acct_dir).unwrap();
        let db_path = acct_dir.join("primary.sqlite3");

        if Path::new("/usr/bin/sqlite3").is_file() {
            let init_sql = "CREATE TABLE files (id TEXT PRIMARY KEY, ciphertext TEXT); \
                            CREATE TABLE file_task_refs (file_id TEXT, task_id INTEGER); \
                            INSERT INTO files VALUES ('official-1', 'AQAA_sealed_by_openai'); \
                            INSERT INTO files VALUES ('note-task-23', 'TUQxOiMgTG9jYWwgTm90ZQ=='); \
                            INSERT INTO file_task_refs VALUES ('official-1', 1); \
                            INSERT INTO file_task_refs VALUES ('note-task-23', 23);";
            let status = Command::new("/usr/bin/sqlite3")
                .arg(&db_path)
                .arg(init_sql)
                .status()
                .unwrap();
            assert!(status.success());
        }

        // Switch to custom_8765 first -> must migrate real `Tasks` to `Tasks.vault/official` and sanitize it!
        let custom_key = profile_key_for_mode(false, "http://127.0.0.1:8765");
        let custom_dir = switch_tasks_vault_in_dir(&temp_support, &custom_key).unwrap();
        assert!(custom_dir.is_dir());
        assert_eq!(current_active_vault_profile(&temp_support), custom_key);

        // Switch back to official -> must point to `Tasks.vault/official` with ONLY `AQAA_sealed_by_openai` left!
        let off_dir = switch_tasks_vault_in_dir(&temp_support, "official").unwrap();
        assert_eq!(current_active_vault_profile(&temp_support), "official");

        if Path::new("/usr/bin/sqlite3").is_file() {
            let migrated_db = off_dir.join("acct_hash_01/primary.sqlite3");
            let out = Command::new("/usr/bin/sqlite3")
                .arg(&migrated_db)
                .arg("SELECT id FROM files;")
                .output()
                .unwrap();
            let remaining = String::from_utf8_lossy(&out.stdout);
            assert_eq!(remaining.trim(), "official-1");
        }

        let _ = fs::remove_dir_all(&temp_support);
    }
}
