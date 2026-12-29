//! Legacy-compatible config, GUI state, account files and migration.
//!
//! The Python version stored JSON next to the script. An installed client
//! cannot write into Program Files, so the Rust side keeps the same file
//! formats but stores them under a caller-provided app-data root and can copy
//! an old next-to-script directory on first run.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use serde_json::{json, Map, Value};

pub const RENAME_RETRIES: usize = 6;
pub const RENAME_BACKOFF_MS: u64 = 10;
pub const AUTH_COPY_RETRIES: usize = 3;
pub const AUTH_COPY_BACKOFF_MS: u64 = 50;
pub const PER_DAY_MIN: i64 = 1;
pub const PER_DAY_MAX: i64 = 20;

/// Defaults must stay in step with `DEFAULT_CONFIG` in `fanqie_upload.py`.
pub fn default_config() -> Map<String, Value> {
    json!({
        "delay_between_chapters": 3,
        "headless": false,
        "max_retries": 2,
        "default_mode": "schedule",
        "default_per_day": 2,
        "default_time": "08:00",
        "browser_timeout": 15000,
        "auto_unique": true,
        "skip_existing": false,
        "use_ai": false,
        "resched_filter_on": false,
        "resched_filter_op": "≥",
        "resched_filter_num": "1",
        "auto_volume": false,
        "timer_daily_loop": false,
        "timer_batch_size": 2
    })
    .as_object()
    .expect("default config is an object")
    .clone()
}

fn numeric_value(value: &Value, minimum: f64) -> Option<i64> {
    let number = value.as_f64()?;
    if number.is_finite() && number >= minimum {
        Some(number as i64)
    } else {
        None
    }
}

/// Load and validate config while preserving unknown keys.
///
/// Invalid JSON/non-object files fall back to defaults. Numeric fields with
/// invalid values are replaced individually; warnings are returned for the
/// caller's log instead of being printed from the library.
pub fn load_config_file(path: &Path) -> (Map<String, Value>, Vec<String>) {
    let mut cfg = default_config();
    let mut warnings = Vec::new();

    if path.exists() {
        match fs::read_to_string(path) {
            Ok(raw) => match serde_json::from_str::<Value>(&raw) {
                Ok(Value::Object(map)) => {
                    for (key, value) in map {
                        cfg.insert(key, value);
                    }
                }
                Ok(_) => warnings.push("config.json 顶层不是对象，使用默认配置".to_string()),
                Err(_) => warnings.push("config.json 格式错误，使用默认配置".to_string()),
            },
            Err(_) => warnings.push("config.json 格式错误，使用默认配置".to_string()),
        }
    }

    let timeout_raw = cfg
        .get("browser_timeout")
        .cloned()
        .unwrap_or_else(|| json!(15000));
    match timeout_raw.as_f64() {
        Some(value) if value >= 1000.0 => {
            cfg.insert("browser_timeout".to_string(), json!(value as i64));
        }
        _ => {
            warnings.push(format!(
                "browser_timeout 无效({}，单位应为毫秒且 ≥1000)，使用默认值 15000",
                display_value(&timeout_raw)
            ));
            cfg.insert("browser_timeout".to_string(), json!(15000));
        }
    }
    let defaults = default_config();
    for (key, minimum) in [
        ("delay_between_chapters", 0.0),
        ("max_retries", 0.0),
        ("default_per_day", 1.0),
    ] {
        let fallback = defaults.get(key).cloned().unwrap_or_else(|| json!(0));
        let raw = cfg.get(key).cloned().unwrap_or_else(|| fallback.clone());
        match numeric_value(&raw, minimum) {
            Some(value) => {
                cfg.insert(key.to_string(), json!(value));
            }
            None => {
                warnings.push(format!(
                    "{key} 无效({})，使用默认值 {}",
                    display_value(&raw),
                    display_value(&fallback)
                ));
                cfg.insert(key.to_string(), fallback);
            }
        }
    }

    (cfg, warnings)
}

fn display_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Null => "None".to_string(),
        other => other.to_string(),
    }
}

/// Names of account auth files: `.auth_<name>.json`, excluding the active
/// `.auth_state.json`. Existing files have permissions tightened to 0600.
pub fn sanitize_account_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|ch| !matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.eq_ignore_ascii_case("state") {
        String::new()
    } else {
        cleaned.to_string()
    }
}

#[derive(Debug, Clone)]
pub struct ConfigStore {
    pub root: PathBuf,
}

impl ConfigStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn config_path(&self) -> PathBuf {
        self.root.join("config.json")
    }

    pub fn gui_state_path(&self) -> PathBuf {
        self.root.join(".gui_state.json")
    }

    pub fn auth_state_path(&self) -> PathBuf {
        self.root.join(".auth_state.json")
    }

    pub fn account_path(&self, name: &str) -> PathBuf {
        self.root.join(format!(".auth_{name}.json"))
    }

    pub fn load_config(&self) -> (Map<String, Value>, Vec<String>) {
        load_config_file(&self.config_path())
    }

    pub fn save_config(&self, cfg: &Map<String, Value>) -> io::Result<()> {
        atomic_write_json(&self.config_path(), &Value::Object(cfg.clone()))
    }

    pub fn load_gui_state(&self) -> Map<String, Value> {
        let Ok(raw) = fs::read_to_string(self.gui_state_path()) else {
            return Map::new();
        };
        match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }

    pub fn save_gui_state(&self, state: &Map<String, Value>) -> io::Result<()> {
        atomic_write_json(&self.gui_state_path(), &Value::Object(state.clone()))
    }

    pub fn scan_accounts(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut candidates: Vec<(String, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if !path.is_file() {
                    return None;
                }
                let name = path.file_name()?.to_string_lossy().into_owned();
                if name.starts_with(".auth_") && name.ends_with(".json") && name.len() > 11 {
                    Some((name, path))
                } else {
                    None
                }
            })
            .collect();
        candidates.sort_by(|a, b| a.0.cmp(&b.0));

        let mut names = Vec::new();
        for (file_name, path) in candidates {
            set_private_permissions(&path);
            if file_name == ".auth_state.json" {
                continue;
            }
            let name = &file_name[6..file_name.len() - 5];
            if !name.is_empty() {
                names.push(name.to_string());
            }
        }
        names
    }
}

/// Candidate app-data root for a packaged client.
pub fn default_data_root(app_name: &str) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join(app_name);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join(app_name);
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(config) = std::env::var_os("XDG_CONFIG_HOME") {
            return PathBuf::from(config).join(app_name);
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(".config").join(app_name);
        }
    }
    PathBuf::from(".fanqie-publisher")
}

#[cfg(unix)]
fn set_private_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_private_permissions(_path: &Path) {}

fn write_and_rename(
    tmp: &Path,
    target: &Path,
    bytes: &[u8],
    private: bool,
    retries: usize,
    backoff_ms: u64,
) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    if tmp.exists() {
        let _ = fs::remove_file(tmp);
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(tmp)?;
    file.write_all(bytes)?;
    file.flush()?;
    drop(file);
    if private {
        set_private_permissions(tmp);
    }

    for attempt in 0..retries {
        match fs::rename(tmp, target) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied && attempt + 1 < retries => {
                thread::sleep(Duration::from_millis(backoff_ms * (attempt as u64 + 1)));
            }
            Err(err) => {
                let _ = fs::remove_file(tmp);
                return Err(err);
            }
        }
    }
    let _ = fs::remove_file(tmp);
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "atomic rename exhausted retries",
    ))
}

/// Pretty JSON with a trailing newline; same shape as the GUI's atomic writer.
pub fn atomic_write_json(path: &Path, value: &Value) -> io::Result<()> {
    let mut text = serde_json::to_string_pretty(value)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    text.push('\n');
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config.json".to_string());
    let tmp = path.with_file_name(format!("{file_name}.tmp"));
    write_and_rename(
        &tmp,
        path,
        text.as_bytes(),
        false,
        RENAME_RETRIES,
        RENAME_BACKOFF_MS,
    )
}

/// Copy arbitrary bytes atomically; auth files get mode 0600 on Unix.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8], private: bool) -> io::Result<()> {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state.bin".to_string());
    let tmp = path.with_file_name(format!("{file_name}.tmp"));
    write_and_rename(
        &tmp,
        path,
        bytes,
        private,
        AUTH_COPY_RETRIES,
        AUTH_COPY_BACKOFF_MS,
    )
}

/// Copy a named account auth file into the active `.auth_state.json`.
pub fn copy_auth_to_state(store: &ConfigStore, account: &str) -> io::Result<()> {
    let name = sanitize_account_name(account);
    if name.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "账号名称为空或非法",
        ));
    }
    let bytes = fs::read(store.account_path(&name))?;
    atomic_write_bytes(&store.auth_state_path(), &bytes, true)
}

#[derive(Debug, Clone, Default)]
pub struct MigrationReport {
    pub copied: Vec<String>,
    pub skipped_existing: Vec<String>,
    pub missing: Vec<String>,
    pub errors: Vec<(String, String)>,
}

/// First-run migration: copy legacy `config.json`, `.gui_state.json` and all
/// `.auth_*.json` files into the app-data store. Existing target files are
/// never overwritten; auth files are copied with private permissions.
pub fn migrate_legacy_store(legacy_root: &Path, target_root: &Path) -> MigrationReport {
    let mut report = MigrationReport::default();
    let _ = fs::create_dir_all(target_root);

    let mut names: Vec<String> = vec!["config.json".to_string(), ".gui_state.json".to_string()];
    if let Ok(entries) = fs::read_dir(legacy_root) {
        let mut auth_names: Vec<String> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if !path.is_file() {
                    return None;
                }
                let name = path.file_name()?.to_string_lossy().into_owned();
                (name.starts_with(".auth_") && name.ends_with(".json")).then_some(name)
            })
            .collect();
        auth_names.sort();
        names.extend(auth_names);
    }

    for name in names {
        let source = legacy_root.join(&name);
        let target = target_root.join(&name);
        if !source.is_file() {
            report.missing.push(name);
            continue;
        }
        if target.exists() {
            report.skipped_existing.push(name);
            continue;
        }
        match fs::read(&source).and_then(|bytes| {
            let private = name.starts_with(".auth_");
            atomic_write_bytes(&target, &bytes, private)
        }) {
            Ok(()) => report.copied.push(name),
            Err(err) => report.errors.push((name, err.to_string())),
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_invalid_values_are_normalized() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.json");
        fs::write(
            &path,
            r#"{"browser_timeout": 15, "delay_between_chapters": -1, "max_retries": "2", "default_per_day": 2.9, "unknown": "keep"}"#,
        )
        .expect("write config");

        let (cfg, warnings) = load_config_file(&path);
        assert_eq!(cfg.get("browser_timeout"), Some(&json!(15000)));
        assert_eq!(cfg.get("delay_between_chapters"), Some(&json!(3)));
        assert_eq!(cfg.get("max_retries"), Some(&json!(2)));
        assert_eq!(cfg.get("default_per_day"), Some(&json!(2)));
        assert_eq!(cfg.get("unknown"), Some(&json!("keep")));
        assert_eq!(cfg.get("default_mode"), Some(&json!("schedule")));
        assert_eq!(warnings.len(), 3, "{warnings:?}");
    }

    #[test]
    fn malformed_or_non_object_config_falls_back_to_defaults() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.json");
        fs::write(&path, "[]").expect("write array");
        let (cfg, warnings) = load_config_file(&path);
        assert_eq!(cfg, default_config());
        assert!(warnings.iter().any(|w| w.contains("顶层不是对象")));

        fs::write(&path, "{broken").expect("write broken");
        let (cfg, warnings) = load_config_file(&path);
        assert_eq!(cfg, default_config());
        assert!(warnings.iter().any(|w| w.contains("格式错误")));
    }

    #[test]
    fn atomic_json_and_gui_state_round_trip() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ConfigStore::new(dir.path());
        let mut state = Map::new();
        state.insert("current_account".to_string(), json!("作家A"));
        state.insert("last_book_id".to_string(), json!("123456"));
        store.save_gui_state(&state).expect("save state");
        let loaded = store.load_gui_state();
        assert_eq!(loaded.get("current_account"), Some(&json!("作家A")));
        assert_eq!(loaded.get("last_book_id"), Some(&json!("123456")));

        fs::write(store.gui_state_path(), "[]").expect("write invalid state");
        assert!(store.load_gui_state().is_empty());
    }

    #[test]
    fn account_names_are_sanitized_and_scanned_without_active_state() {
        assert_eq!(sanitize_account_name(" 作家:A/1 "), "作家A1");
        assert_eq!(sanitize_account_name("state"), "");
        assert_eq!(sanitize_account_name("STATE"), "");
        assert_eq!(sanitize_account_name("作家A"), "作家A");

        let dir = tempfile::tempdir().expect("temp dir");
        let store = ConfigStore::new(dir.path());
        fs::write(store.account_path("作家B"), "{}").expect("write b");
        fs::write(store.account_path("作家A"), "{}").expect("write a");
        fs::write(store.auth_state_path(), "{}").expect("write state");
        fs::write(dir.path().join("other.json"), "{}").expect("write other");
        let accounts = store.scan_accounts();
        assert_eq!(accounts, vec!["作家A".to_string(), "作家B".to_string()]);
    }

    #[test]
    fn legacy_migration_copies_missing_files_and_never_overwrites() {
        let legacy = tempfile::tempdir().expect("legacy dir");
        let target = tempfile::tempdir().expect("target dir");
        fs::write(legacy.path().join("config.json"), r#"{"max_retries": 4}"#)
            .expect("write config");
        fs::write(
            legacy.path().join(".gui_state.json"),
            r#"{"current_account":"作家A"}"#,
        )
        .expect("write state");
        fs::write(legacy.path().join(".auth_作家A.json"), r#"{"cookies":[]}"#).expect("write auth");
        fs::write(legacy.path().join(".auth_state.json"), r#"{"cookies":[]}"#)
            .expect("write active auth");
        fs::write(target.path().join("config.json"), r#"{"max_retries": 9}"#)
            .expect("write existing target");

        let report = migrate_legacy_store(legacy.path(), target.path());
        assert!(report.copied.contains(&".gui_state.json".to_string()));
        assert!(report.copied.contains(&".auth_作家A.json".to_string()));
        assert!(report.copied.contains(&".auth_state.json".to_string()));
        assert_eq!(report.skipped_existing, vec!["config.json".to_string()]);
        assert_eq!(
            fs::read_to_string(target.path().join("config.json")).expect("read target"),
            r#"{"max_retries": 9}"#
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }
}
