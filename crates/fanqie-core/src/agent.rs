//! Agent-facing publish intent/plan logic.
//!
//! The browser executor is deliberately out of scope here. This module owns
//! the rules that must hold before any write: upload-file integrity, intent
//! hashes, append-only plan construction, plan tamper detection, local
//! re-verification and the per-plan exclusive lock.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, FixedOffset, Local, NaiveDateTime, SecondsFormat};
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::catalog::volume_target;
use crate::chapter::chapter_title_num;
use crate::chapter::strip_chapter_prefix;
use crate::schedule::is_unpublished;
use crate::schedule::schedule_after;
use crate::titles::title_key;

pub const INTENT_SCHEMA: &str = "ani-fanqie-publish-intent/v1";
pub const PLAN_SCHEMA: &str = "fanqie-agent-plan/v1";
pub const RESULT_SCHEMA: &str = "fanqie-agent-result/v1";
pub const PLAN_TOOL_VERSION: &str = "1";

pub const MODES: [&str; 3] = ["draft", "schedule", "publish"];

pub const EXIT_OK: i32 = 0;
pub const EXIT_INTERNAL: i32 = 1;
pub const EXIT_INPUT: i32 = 2;
pub const EXIT_NEEDS_AUTHOR: i32 = 3;
pub const EXIT_UNVERIFIED: i32 = 4;

static VOLUME_DIR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^第(\d+)卷(?:\s+(.+))?$").expect("valid volume-dir regex"));
static UPLOAD_FILE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^第(\d{3})章_(.+)\.txt$").expect("valid upload-file regex"));
static FIRST_LINE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^第(\d+)章\s+(.+)$").expect("valid first-line regex"));
static NOT_ATTEMPTED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"未处理|用户取消|前方中止|流程异常中止|页面已失效")
        .expect("valid not-attempted regex")
});

#[derive(Debug, Clone)]
pub struct AgentError {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub details: Value,
}

impl AgentError {
    pub fn new(code: &str, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            exit_code,
            details: json!({}),
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = details;
        self
    }
}

impl fmt::Display for AgentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AgentError {}

pub fn sha256_bytes(raw: &[u8]) -> String {
    hex::encode(Sha256::digest(raw))
}

pub fn sha256_text(text: &str) -> String {
    sha256_bytes(text.as_bytes())
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    fs::read(path).map(|raw| sha256_bytes(&raw))
}

pub fn canonical_json(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

pub fn now_iso() -> String {
    Local::now()
        .fixed_offset()
        .to_rfc3339_opts(SecondsFormat::Secs, false)
}

pub fn mode_label(mode: &str) -> &str {
    match mode {
        "draft" => "存草稿",
        "schedule" => "定时发布",
        "publish" => "立即发布",
        other => other,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlainUpload {
    pub number: i64,
    pub title: String,
    #[serde(rename = "firstLine")]
    pub first_line: String,
    pub body: String,
    #[serde(rename = "bodySha256")]
    pub body_sha256: String,
    pub chars: usize,
    #[serde(
        default,
        rename = "fileSha256",
        skip_serializing_if = "Option::is_none"
    )]
    pub file_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<usize>,
}

/// The upload-ready TXT body: normalize newlines and drop blank lines only.
/// Markdown characters are intentionally kept untouched.
pub fn strip_plain_body(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    normalized
        .split('\n')
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn parse_plain_upload_text(
    text: &str,
    filename: Option<&str>,
) -> Result<PlainUpload, AgentError> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let first = lines.first().map(|line| line.trim()).unwrap_or("");
    if first.is_empty() {
        return Err(AgentError::new(
            "INVALID_UPLOAD_FIRST_LINE",
            "上传版 TXT 首行为空。",
            EXIT_INPUT,
        ));
    }
    let Some(caps) = FIRST_LINE_RE.captures(first) else {
        return Err(AgentError::new(
            "INVALID_UPLOAD_FIRST_LINE",
            format!(
                "上传版 TXT 首行必须是「第N章 短标题」：实际为「{}」",
                truncate_chars(first, 40)
            ),
            EXIT_INPUT,
        ));
    };
    let number = caps[1].parse::<i64>().unwrap_or(0);
    let title = caps[2].trim().to_string();
    if number < 1 || title.is_empty() {
        return Err(AgentError::new(
            "INVALID_UPLOAD_FIRST_LINE",
            format!("上传版首行章号/标题非法：{first}"),
            EXIT_INPUT,
        ));
    }

    if let Some(filename) = filename.filter(|name| !name.is_empty()) {
        let Some(file_caps) = UPLOAD_FILE_RE.captures(filename) else {
            return Err(AgentError::new(
                "INVALID_UPLOAD_FILENAME",
                format!("上传版文件名必须是「第NNN章_短标题.txt」：实际为 {filename}"),
                EXIT_INPUT,
            ));
        };
        let file_number = file_caps[1].parse::<i64>().unwrap_or(0);
        let file_title = &file_caps[2];
        if file_number != number {
            return Err(AgentError::new(
                "UPLOAD_CHAPTER_MISMATCH",
                format!(
                    "文件名章号（第{file_number}章）与首行章号（第{number}章）不一致：{filename}"
                ),
                EXIT_INPUT,
            ));
        }
        if file_title != title {
            return Err(AgentError::new(
                "UPLOAD_TITLE_MISMATCH",
                format!("文件名短标题「{file_title}」与首行短标题「{title}」不一致：{filename}"),
                EXIT_INPUT,
            ));
        }
    }

    let raw_body = lines.iter().skip(1).copied().collect::<Vec<_>>().join("\n");
    let raw_body = raw_body.trim();
    let body = strip_plain_body(raw_body);
    if body.is_empty() {
        return Err(AgentError::new(
            "UPLOAD_BODY_EMPTY",
            format!("第{number}章上传版正文为空。"),
            EXIT_INPUT,
        ));
    }
    let chars = body.chars().filter(|ch| !ch.is_whitespace()).count();
    Ok(PlainUpload {
        number,
        title: title.clone(),
        first_line: format!("第{number}章 {title}"),
        body_sha256: sha256_text(&body),
        body,
        chars,
        file_sha256: None,
        bytes: None,
    })
}

pub fn read_plain_upload_file(path: &Path) -> Result<PlainUpload, AgentError> {
    let raw = fs::read(path).map_err(|err| {
        AgentError::new(
            "UPLOAD_FILE_UNREADABLE",
            format!("读取上传版失败：{}：{err}", path.display()),
            EXIT_INPUT,
        )
    })?;
    let text = String::from_utf8(raw.clone()).map_err(|_| {
        AgentError::new(
            "UPLOAD_NOT_UTF8",
            format!("上传版不是 UTF-8：{}", path.display()),
            EXIT_INPUT,
        )
    })?;
    let filename = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut parsed = parse_plain_upload_text(&text, Some(&filename))?;
    parsed.file_sha256 = Some(sha256_bytes(&raw));
    parsed.bytes = Some(raw.len());
    Ok(parsed)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    } else if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(path)
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            if let Some(unc) = rest.strip_prefix(r"UNC\") {
                return PathBuf::from(format!(r"\\{unc}"));
            }
            return PathBuf::from(rest);
        }
    }
    path
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::RootDir | Component::Prefix(_) | Component::Normal(_) => {
                out.push(component.as_os_str());
            }
        }
    }
    out
}

fn absolute_normalized(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut current = lexical_normalize(&absolute);
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    while !current.exists() {
        let Some(name) = current.file_name().map(|name| name.to_os_string()) else {
            break;
        };
        missing.push(name);
        if !current.pop() {
            break;
        }
    }
    let mut resolved = fs::canonicalize(&current).unwrap_or_else(|_| lexical_normalize(&current));
    for part in missing.into_iter().rev() {
        resolved.push(part);
    }
    strip_windows_verbatim(resolved)
}

fn is_within(child: &Path, parent: &Path) -> bool {
    absolute_normalized(child).starts_with(absolute_normalized(parent))
}

/// Canonicalize an existing prefix and resolve the rest lexically, matching
/// Python `Path.resolve()` closely enough for legacy intent/plan paths.
pub fn normalize_path(path: &Path) -> PathBuf {
    absolute_normalized(path)
}

fn require_object<'a>(value: &'a Value, label: &str) -> Result<&'a Map<String, Value>, AgentError> {
    value.as_object().ok_or_else(|| {
        AgentError::new(
            "INVALID_INTENT",
            format!("{label} 必须是 JSON 对象。"),
            EXIT_INPUT,
        )
    })
}

fn require_str_from_object(
    object: &Map<String, Value>,
    key: &str,
    label: &str,
    pattern: Option<&Regex>,
) -> Result<String, AgentError> {
    let value = object.get(key);
    let text = value.and_then(Value::as_str).unwrap_or("");
    if text.trim().is_empty() {
        return Err(AgentError::new(
            "INVALID_INTENT",
            format!("{label} 必须是非空字符串。"),
            EXIT_INPUT,
        ));
    }
    let trimmed = text.trim().to_string();
    if let Some(pattern) = pattern {
        if !pattern.is_match(&trimmed) {
            return Err(AgentError::new(
                "INVALID_INTENT",
                format!("{label} 格式非法：{trimmed}"),
                EXIT_INPUT,
            ));
        }
    }
    Ok(trimmed)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntentChapter {
    pub number: i64,
    pub title: String,
    #[serde(rename = "titleKey")]
    pub title_key: String,
    #[serde(rename = "volumeDir")]
    pub volume_dir: String,
    #[serde(rename = "targetVolume")]
    pub target_volume: String,
    pub path: String,
    #[serde(rename = "absPath")]
    pub abs_path: String,
    #[serde(rename = "fileSha256")]
    pub file_sha256: String,
    pub bytes: usize,
    pub body: String,
    #[serde(rename = "bodySha256")]
    pub body_sha256: String,
    pub chars: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditInfo {
    #[serde(rename = "platformRulesVersion")]
    pub platform_rules_version: String,
    #[serde(rename = "checkedAt")]
    pub checked_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleInfo {
    pub time: String,
    #[serde(rename = "perDay")]
    pub per_day: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Intent {
    pub schema: String,
    #[serde(rename = "rawSha256")]
    pub raw_sha256: String,
    #[serde(rename = "novelDir")]
    pub novel_dir: String,
    #[serde(rename = "uploadDir")]
    pub upload_dir: String,
    #[serde(rename = "bookId")]
    pub book_id: String,
    #[serde(rename = "bookName")]
    pub book_name: Option<String>,
    pub mode: String,
    #[serde(rename = "useAi")]
    pub use_ai: bool,
    #[serde(rename = "final")]
    pub final_flag: bool,
    pub schedule: Option<ScheduleInfo>,
    pub audit: AuditInfo,
    pub chapters: Vec<IntentChapter>,
}

fn python_list_preview(numbers: &[i64], limit: usize) -> String {
    let items = numbers
        .iter()
        .take(limit)
        .map(|number| number.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{items}]")
}

pub fn load_intent(path: &Path) -> Result<Intent, AgentError> {
    let raw = fs::read(path).map_err(|err| {
        AgentError::new(
            "INTENT_NOT_FOUND",
            format!("无法读取发布 intent：{}：{err}", path.display()),
            EXIT_INPUT,
        )
    })?;
    let text = String::from_utf8(raw.clone()).map_err(|err| {
        AgentError::new(
            "INVALID_INTENT",
            format!("intent 不是合法 UTF-8 JSON：{err}"),
            EXIT_INPUT,
        )
    })?;
    let doc: Value = serde_json::from_str(&text).map_err(|err| {
        AgentError::new(
            "INVALID_INTENT",
            format!("intent 不是合法 UTF-8 JSON：{err}"),
            EXIT_INPUT,
        )
    })?;
    let doc = require_object(&doc, "intent")?;
    if doc.get("schema").and_then(Value::as_str) != Some(INTENT_SCHEMA) {
        return Err(AgentError::new(
            "INVALID_INTENT",
            format!("intent schema 必须是 {INTENT_SCHEMA}"),
            EXIT_INPUT,
        ));
    }
    let digits = Regex::new(r"^\d+$").expect("valid digits regex");
    let book_id = require_str_from_object(doc, "bookId", "bookId", Some(&digits))?;
    let mode = require_str_from_object(doc, "mode", "mode", None)?;
    if !MODES.contains(&mode.as_str()) {
        return Err(AgentError::new(
            "INVALID_INTENT",
            format!("mode 仅支持 {}，收到：{mode}", MODES.join("/")),
            EXIT_INPUT,
        ));
    }
    let use_ai = match doc.get("useAi") {
        Some(Value::Bool(flag)) => *flag,
        _ => {
            return Err(AgentError::new(
                "INVALID_INTENT",
                "useAi 必须是布尔值（必须由作者明确申报）。",
                EXIT_INPUT,
            ))
        }
    };
    let final_flag = match doc.get("final") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        _ => {
            return Err(AgentError::new(
                "INVALID_INTENT",
                "final 必须是布尔值。",
                EXIT_INPUT,
            ))
        }
    };
    let book_name = match doc.get("bookName") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.trim().to_string()),
        _ => {
            return Err(AgentError::new(
                "INVALID_INTENT",
                "bookName 若提供必须是非空字符串。",
                EXIT_INPUT,
            ))
        }
    };

    let schedule = if mode == "schedule" {
        let schedule_value = doc.get("schedule").ok_or_else(|| {
            AgentError::new("INVALID_INTENT", "schedule 必须是 JSON 对象。", EXIT_INPUT)
        })?;
        let schedule_obj = require_object(schedule_value, "schedule")?;
        let time = require_str_from_object(schedule_obj, "time", "schedule.time", None)?;
        let per_day = schedule_obj
            .get("perDay")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                AgentError::new(
                    "INVALID_INTENT",
                    "schedule.perDay 必须是 1–20 的整数。",
                    EXIT_INPUT,
                )
            })?;
        if !(1..=20).contains(&per_day) {
            return Err(AgentError::new(
                "INVALID_INTENT",
                "schedule.perDay 必须是 1–20 的整数。",
                EXIT_INPUT,
            ));
        }
        Some(ScheduleInfo { time, per_day })
    } else {
        None
    };

    let audit_value = doc
        .get("audit")
        .ok_or_else(|| AgentError::new("INVALID_INTENT", "audit 必须是 JSON 对象。", EXIT_INPUT))?;
    let audit_obj = require_object(audit_value, "audit")?;
    if audit_obj.get("passed") != Some(&Value::Bool(true)) {
        return Err(AgentError::new(
            "UPLOAD_AUDIT_NOT_PASSED",
            "未经 audit-upload 通过的上传版不能生成发布计划。",
            EXIT_NEEDS_AUTHOR,
        ));
    }
    let platform_rules_version = require_str_from_object(
        audit_obj,
        "platformRulesVersion",
        "audit.platformRulesVersion",
        None,
    )?;
    let checked_at = require_str_from_object(audit_obj, "checkedAt", "audit.checkedAt", None)?;

    let novel_raw = require_str_from_object(doc, "novelDir", "novelDir", None)?;
    let upload_raw = require_str_from_object(doc, "uploadDir", "uploadDir", None)?;
    let novel_dir = absolute_normalized(&expand_tilde(&novel_raw));
    let upload_dir = absolute_normalized(&expand_tilde(&upload_raw));
    if !upload_dir.is_dir() {
        return Err(AgentError::new(
            "UPLOAD_DIR_MISSING",
            format!("上传目录不存在：{}", upload_dir.display()),
            EXIT_INPUT,
        ));
    }
    let upload_dir_str = upload_dir.to_string_lossy().into_owned();
    let novel_dir_str = novel_dir.to_string_lossy().into_owned();

    let raw_chapters = doc
        .get("chapters")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            AgentError::new(
                "INVALID_INTENT",
                "intent.chapters 必须是非空数组。",
                EXIT_INPUT,
            )
        })?;
    if raw_chapters.is_empty() {
        return Err(AgentError::new(
            "INVALID_INTENT",
            "intent.chapters 必须是非空数组。",
            EXIT_INPUT,
        ));
    }

    let mut chapters: Vec<IntentChapter> = Vec::new();
    let mut seen_numbers: HashSet<i64> = HashSet::new();
    for (index, entry) in raw_chapters.iter().enumerate() {
        let item = require_object(entry, &format!("chapters[{index}]"))?;
        let number = item.get("number").and_then(Value::as_i64).ok_or_else(|| {
            AgentError::new(
                "INVALID_INTENT",
                format!("chapters[{index}].number 必须是正整数。"),
                EXIT_INPUT,
            )
        })?;
        if number < 1 {
            return Err(AgentError::new(
                "INVALID_INTENT",
                format!("chapters[{index}].number 必须是正整数。"),
                EXIT_INPUT,
            ));
        }
        if !seen_numbers.insert(number) {
            return Err(AgentError::new(
                "LOCAL_DUPLICATE_CHAPTER",
                format!("intent 中第{number}章重复。"),
                EXIT_INPUT,
            ));
        }
        let title =
            require_str_from_object(item, "title", &format!("chapters[{index}].title"), None)?;
        let volume_dir = require_str_from_object(
            item,
            "volumeDir",
            &format!("chapters[{index}].volumeDir"),
            None,
        )?;
        if !VOLUME_DIR_RE.is_match(&volume_dir) {
            return Err(AgentError::new(
                "INVALID_VOLUME_DIR",
                format!("卷目录名不符合「第N卷 卷名」：{volume_dir}"),
                EXIT_INPUT,
            ));
        }
        let rel = require_str_from_object(item, "path", &format!("chapters[{index}].path"), None)?;
        let rel_path = Path::new(&rel);
        if rel_path.is_absolute()
            || rel_path
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(AgentError::new(
                "INVALID_INTENT",
                format!("章节路径必须是上传目录内的相对路径：{rel}"),
                EXIT_INPUT,
            ));
        }
        let abs_path = absolute_normalized(&upload_dir.join(rel_path));
        if !is_within(&abs_path, &upload_dir) {
            return Err(AgentError::new(
                "INVALID_INTENT",
                format!("章节路径越出上传目录：{rel}"),
                EXIT_INPUT,
            ));
        }
        let parts: Vec<String> = rel_path
            .components()
            .filter_map(|component| match component {
                Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        if parts.len() != 2 || parts[0] != volume_dir {
            return Err(AgentError::new(
                "UPLOAD_VOLUME_PATH_MISMATCH",
                format!("章节路径与 volumeDir 不一致：{rel}"),
                EXIT_INPUT,
            ));
        }
        if !abs_path.is_file() {
            return Err(AgentError::new(
                "UPLOAD_FILE_MISSING",
                format!("上传版文件不存在：{}", abs_path.display()),
                EXIT_INPUT,
            ));
        }
        let parsed = read_plain_upload_file(&abs_path)?;
        let expected_hash = require_str_from_object(
            item,
            "fileSha256",
            &format!("chapters[{index}].fileSha256"),
            None,
        )?;
        if parsed.file_sha256.as_deref() != Some(expected_hash.as_str()) {
            return Err(AgentError::new(
                "UPLOAD_FILE_HASH_MISMATCH",
                format!("上传版在审计后被改动：{rel}"),
                EXIT_INPUT,
            ));
        }
        let expected_bytes = item.get("bytes").and_then(Value::as_i64);
        if expected_bytes != parsed.bytes.map(|value| value as i64) {
            return Err(AgentError::new(
                "UPLOAD_FILE_HASH_MISMATCH",
                format!("上传版字节数与 intent 不一致：{rel}"),
                EXIT_INPUT,
            ));
        }
        if parsed.number != number {
            return Err(AgentError::new(
                "UPLOAD_CHAPTER_MISMATCH",
                format!("{rel} 的章号与 intent 不一致。"),
                EXIT_INPUT,
            ));
        }
        if parsed.title != title {
            return Err(AgentError::new(
                "UPLOAD_TITLE_MISMATCH",
                format!("{rel} 的短标题与 intent 不一致。"),
                EXIT_INPUT,
            ));
        }

        let target = {
            let value = volume_target(&volume_dir);
            if value.is_empty() {
                volume_dir.clone()
            } else {
                value
            }
        };
        chapters.push(IntentChapter {
            number,
            title_key: title_key(&title, number),
            title,
            volume_dir,
            target_volume: target,
            path: rel,
            abs_path: abs_path.to_string_lossy().into_owned(),
            file_sha256: expected_hash,
            bytes: parsed.bytes.unwrap_or(0),
            body: parsed.body,
            body_sha256: parsed.body_sha256,
            chars: parsed.chars,
        });
    }

    chapters.sort_by_key(|chapter| chapter.number);
    let numbers: Vec<i64> = chapters.iter().map(|chapter| chapter.number).collect();
    let expected: Vec<i64> = (1..=numbers.len() as i64).collect();
    if numbers != expected {
        return Err(AgentError::new(
            "LOCAL_CHAPTER_GAP",
            format!(
                "上传版章号必须从 1 连续递增：实际为 {}…",
                python_list_preview(&numbers, 5)
            ),
            EXIT_INPUT,
        ));
    }

    Ok(Intent {
        schema: INTENT_SCHEMA.to_string(),
        raw_sha256: sha256_bytes(&raw),
        novel_dir: novel_dir_str,
        upload_dir: upload_dir_str,
        book_id,
        book_name,
        mode,
        use_ai,
        final_flag,
        schedule,
        audit: AuditInfo {
            platform_rules_version,
            checked_at,
        },
        chapters,
    })
}

fn title_matches(local_title_key: &str, remote_title_key: Option<&str>) -> bool {
    remote_title_key.is_some_and(|remote| !remote.is_empty() && local_title_key == remote)
}

fn issue(code: &str, message: impl Into<String>, extra: Option<Map<String, Value>>) -> Value {
    let mut map = Map::new();
    map.insert("code".to_string(), json!(code));
    map.insert("message".to_string(), json!(message.into()));
    if let Some(extra) = extra {
        for (key, value) in extra {
            map.insert(key, value);
        }
    }
    Value::Object(map)
}

#[derive(Debug, Clone, Deserialize, Default)]
struct SnapshotView {
    #[serde(default)]
    chapters: Vec<SnapshotChapter>,
    #[serde(default)]
    drafts: Vec<SnapshotDraft>,
    #[serde(default)]
    volumes: Vec<SnapshotVolume>,
    #[serde(default)]
    book: Option<SnapshotBook>,
}

fn de_opt_i64<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(value.as_i64())
}

fn de_opt_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(value.as_str().map(str::to_string))
}

#[derive(Debug, Clone, Deserialize, Default)]
struct SnapshotChapter {
    #[serde(default, deserialize_with = "de_opt_i64")]
    number: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_string")]
    title: Option<String>,
    #[serde(default, rename = "titleRaw", deserialize_with = "de_opt_string")]
    title_raw: Option<String>,
    #[serde(default, rename = "titleKey", deserialize_with = "de_opt_string")]
    title_key: Option<String>,
    #[serde(default)]
    unpublished: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct SnapshotDraft {
    #[serde(default, deserialize_with = "de_opt_i64")]
    number: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_string")]
    title: Option<String>,
    #[serde(default, rename = "titleRaw", deserialize_with = "de_opt_string")]
    title_raw: Option<String>,
    #[serde(default, rename = "titleKey", deserialize_with = "de_opt_string")]
    title_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct SnapshotVolume {
    #[serde(default, deserialize_with = "de_opt_string")]
    name: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct SnapshotBook {
    #[serde(default, deserialize_with = "de_opt_string")]
    name: Option<String>,
}

fn parse_snapshot(platform: &Value) -> SnapshotView {
    #[derive(Deserialize, Default)]
    struct RawView {
        #[serde(default)]
        chapters: Vec<serde_json::Value>,
        #[serde(default)]
        drafts: Vec<serde_json::Value>,
        #[serde(default)]
        volumes: Vec<serde_json::Value>,
        #[serde(default)]
        book: Option<serde_json::Value>,
    }
    let raw: RawView = serde_json::from_value(platform.clone()).unwrap_or_default();
    let view = SnapshotView {
        chapters: raw
            .chapters
            .into_iter()
            .filter_map(|value| serde_json::from_value(value).ok())
            .collect(),
        drafts: raw
            .drafts
            .into_iter()
            .filter_map(|value| serde_json::from_value(value).ok())
            .collect(),
        volumes: raw
            .volumes
            .into_iter()
            .filter_map(|value| serde_json::from_value(value).ok())
            .collect(),
        book: raw
            .book
            .and_then(|value| serde_json::from_value(value).ok()),
    };
    // Unknown/malformed entries in the list must count as "unparsed", not
    // silently disappear. Rebuild with defaults for values that fail typed
    // parsing would need the original; callers use normalized snapshots, so
    // keep this view for valid entries only and block if raw lengths differ.
    view
}

fn parse_snapshot_checked(platform: &Value) -> SnapshotView {
    let chapters = platform
        .get("chapters")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let drafts = platform
        .get("drafts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let volumes = platform
        .get("volumes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let book = platform.get("book").cloned();

    let mut view = parse_snapshot(platform);
    if view.chapters.len() != chapters.len() {
        view.chapters = chapters
            .into_iter()
            .map(|value| {
                serde_json::from_value(value).unwrap_or(SnapshotChapter {
                    number: None,
                    title: None,
                    title_raw: None,
                    title_key: None,
                    unpublished: None,
                })
            })
            .collect();
    }
    if view.drafts.len() != drafts.len() {
        view.drafts = drafts
            .into_iter()
            .map(|value| serde_json::from_value(value).unwrap_or_default())
            .collect();
    }
    let _ = volumes;
    view.book = book.and_then(|value| serde_json::from_value(value).ok());
    view
}

pub fn plan_volumes(existing_names: &[String], targets: &[String]) -> (Vec<Value>, Vec<Value>) {
    let mut actions = Vec::new();
    let mut blocks = Vec::new();
    let mut current: Vec<String> = existing_names
        .iter()
        .filter(|name| !name.trim().is_empty())
        .cloned()
        .collect();

    for target in targets {
        let hits: Vec<&String> = existing_names
            .iter()
            .filter(|name| crate::catalog::volume_names_match(name, target))
            .collect();
        if hits.len() > 1 {
            blocks.push(issue(
                "VOLUME_AMBIGUOUS",
                format!(
                    "目标卷「{target}」同时匹配多个平台分卷：{}",
                    hits.iter()
                        .map(|name| name.as_str())
                        .collect::<Vec<_>>()
                        .join("、")
                ),
                None,
            ));
            continue;
        }
        if let Some(hit) = hits.first() {
            actions.push(json!({
                "target": target,
                "action": "reuse",
                "existingName": hit,
            }));
            continue;
        }
        match crate::catalog::plan_volume_creation(&current, std::slice::from_ref(target)) {
            Ok(_) => {
                current.push(target.clone());
                actions.push(json!({
                    "target": target,
                    "action": "will_create",
                    "existingName": Value::Null,
                }));
            }
            Err(err) => {
                blocks.push(issue(
                    "VOLUME_AMBIGUOUS",
                    format!("目标卷「{target}」无法安全创建：{err}"),
                    None,
                ));
            }
        }
    }
    (actions, blocks)
}

fn normalize_book_name(text: &str) -> String {
    let nfkc: String = text.nfkc().collect();
    nfkc.chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
        .chars()
        .case_fold()
        .collect()
}

#[derive(Debug, Clone)]
pub enum ScheduleSlots {
    Unavailable,
    Invalid(String),
    Slots(Vec<(String, String)>),
    /// Compute slots from the platform queue tail: same `schedule_after`
    /// semantics used by `agent plan` in the Python CLI.
    AfterQueue {
        tail_dt: Option<NaiveDateTime>,
        pub_time: String,
        per_day: usize,
        now: Option<NaiveDateTime>,
    },
}

pub fn build_plan(
    intent: &Intent,
    platform: &Value,
    now: DateTime<FixedOffset>,
    schedule_slots: ScheduleSlots,
    intent_path: Option<&Path>,
) -> Result<Value, AgentError> {
    let local_by_num: BTreeMap<i64, &IntentChapter> = intent
        .chapters
        .iter()
        .map(|chapter| (chapter.number, chapter))
        .collect();
    let local_max = intent.chapters.len() as i64;
    let mode = intent.mode.as_str();
    let mut blocks: Vec<Value> = Vec::new();
    let mut warnings: Vec<Value> = Vec::new();

    let view = parse_snapshot_checked(platform);
    let raw_chapters = view.chapters;
    let raw_drafts = view.drafts;
    let volumes = view.volumes;
    let book_name = view.book.and_then(|book| book.name);

    if let (Some(platform_name), Some(local_name)) =
        (book_name.as_deref(), intent.book_name.as_deref())
    {
        if normalize_book_name(platform_name) != normalize_book_name(local_name) {
            let mut extra = Map::new();
            extra.insert("platformName".to_string(), json!(platform_name));
            extra.insert("localName".to_string(), json!(local_name));
            blocks.push(issue(
                "BOOK_MISMATCH",
                format!(
                    "平台 Book ID {} 的书名是「{platform_name}」，与本地作品名「{local_name}」不一致；疑似配错 Book ID。",
                    intent.book_id
                ),
                Some(extra),
            ));
        }
    }

    let mut by_num: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (index, chapter) in raw_chapters.iter().enumerate() {
        match chapter.number {
            Some(number) if number >= 1 => {
                by_num.entry(number).or_default().push(index);
            }
            _ => {
                let title = chapter
                    .title_raw
                    .as_deref()
                    .or(chapter.title.as_deref())
                    .unwrap_or("");
                blocks.push(issue(
                    "REMOTE_UNPARSED_CHAPTER",
                    format!("平台存在无法解析章号的章节：{}", truncate_chars(title, 30)),
                    None,
                ));
            }
        }
    }
    for (&number, rows) in &by_num {
        if rows.len() > 1 {
            let mut extra = Map::new();
            extra.insert("chapter".to_string(), json!(number));
            blocks.push(issue(
                "REMOTE_DUPLICATE",
                format!("平台第{number}章出现 {} 次，无法确定平台状态。", rows.len()),
                Some(extra),
            ));
        }
    }

    let present: Vec<i64> = by_num.keys().copied().collect();
    let platform_max = present.last().copied().unwrap_or(0);
    let missing: Vec<i64> = (1..=platform_max)
        .filter(|number| !by_num.contains_key(number))
        .collect();
    if !missing.is_empty() {
        let preview = missing
            .iter()
            .take(12)
            .map(|number| format!("第{number}章"))
            .collect::<Vec<_>>()
            .join("、");
        let more = if missing.len() > 12 {
            format!(" 等 {} 章", missing.len())
        } else {
            String::new()
        };
        let mut extra = Map::new();
        extra.insert("chapters".to_string(), json!(missing));
        blocks.push(issue(
            "REMOTE_GAP",
            format!("平台已有章号存在缺口：{preview}{more}；不能继续往后追加，请先人工处理。"),
            Some(extra),
        ));
    }
    let ahead: Vec<i64> = present
        .iter()
        .copied()
        .filter(|number| *number > local_max)
        .collect();
    if !ahead.is_empty() {
        let names = ahead
            .iter()
            .take(12)
            .map(|number| format!("第{number}章"))
            .collect::<Vec<_>>()
            .join("、");
        let mut extra = Map::new();
        extra.insert("chapters".to_string(), json!(ahead));
        blocks.push(issue(
            "REMOTE_AHEAD",
            format!("平台已存在本地上传版没有的章节（{names}），本地稿可能落后或传错书。"),
            Some(extra),
        ));
    }

    let mut title_conflicts: Vec<Value> = Vec::new();
    for &number in &present {
        let Some(local) = local_by_num.get(&number) else {
            continue;
        };
        for &index in &by_num[&number] {
            let remote = &raw_chapters[index];
            if !title_matches(&local.title_key, remote.title_key.as_deref()) {
                title_conflicts.push(json!({
                    "chapter": number,
                    "localTitle": local.title,
                    "remoteTitle": remote.title,
                }));
            }
        }
    }
    if !title_conflicts.is_empty() {
        let preview = title_conflicts
            .iter()
            .take(4)
            .map(|conflict| {
                format!(
                    "第{}章 本地「{}」≠ 平台「{}」",
                    conflict["chapter"].as_i64().unwrap_or(0),
                    conflict["localTitle"].as_str().unwrap_or(""),
                    conflict["remoteTitle"].as_str().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join("；");
        let mut extra = Map::new();
        extra.insert("conflicts".to_string(), json!(title_conflicts));
        blocks.push(issue(
            "REMOTE_TITLE_CONFLICT",
            format!("平台已有章的标题与本地不一致：{preview}"),
            Some(extra),
        ));
    }

    let mut already_on_platform: Vec<Value> = Vec::new();
    for number in 1..=platform_max.min(local_max) {
        if by_num.contains_key(&number) {
            if let Some(local) = local_by_num.get(&number) {
                already_on_platform.push(json!({
                    "number": number,
                    "title": local.title,
                    "source": "platform",
                }));
            }
        }
    }

    let mut already_in_drafts: Vec<Value> = Vec::new();
    let mut draft_blocks: BTreeMap<i64, Value> = BTreeMap::new();
    if platform_max <= local_max && blocks.is_empty() {
        let mut drafts = raw_drafts.clone();
        drafts.sort_by_key(|draft| {
            (
                draft.number.is_none(),
                draft.number.unwrap_or(0),
                draft.title.clone().unwrap_or_default(),
            )
        });
        for draft in drafts {
            let number = draft.number;
            let Some(number) = number.filter(|value| *value >= 1) else {
                let title = draft
                    .title_raw
                    .as_deref()
                    .or(draft.title.as_deref())
                    .unwrap_or("");
                warnings.push(issue(
                    "DRAFT_UNRECOGNIZED",
                    format!(
                        "草稿箱中有无法解析章号的条目：{}",
                        truncate_chars(title, 30)
                    ),
                    None,
                ));
                continue;
            };
            if number > local_max {
                let mut extra = Map::new();
                extra.insert("chapter".to_string(), json!(number));
                warnings.push(issue(
                    "DRAFT_OUT_OF_RANGE",
                    format!("草稿箱第{number}章不在本地已提交章号范围内，未处理。"),
                    Some(extra),
                ));
                continue;
            }
            let Some(local) = local_by_num.get(&number) else {
                continue;
            };
            if by_num.contains_key(&number) {
                let mut extra = Map::new();
                extra.insert("chapter".to_string(), json!(number));
                warnings.push(issue(
                    "DRAFT_FOR_CHAPTER_ON_PLATFORM",
                    format!("平台已有第{number}章，草稿箱里还留有同章号草稿；不自动处理。"),
                    Some(extra),
                ));
                continue;
            }
            if !title_matches(&local.title_key, draft.title_key.as_deref()) {
                let mut extra = Map::new();
                extra.insert("chapter".to_string(), json!(number));
                draft_blocks.insert(
                    number,
                    issue(
                        "DRAFT_CONFLICT",
                        format!(
                            "草稿箱第{number}章标题「{}」与本地「{}」不一致，无法判断是否同一章。",
                            draft.title.as_deref().unwrap_or(""),
                            local.title
                        ),
                        Some(extra),
                    ),
                );
                continue;
            }
            if mode == "draft" {
                already_in_drafts.push(json!({
                    "number": number,
                    "title": local.title,
                    "source": "draft",
                }));
            } else {
                let mut extra = Map::new();
                extra.insert("chapter".to_string(), json!(number));
                draft_blocks.insert(
                    number,
                    issue(
                        "DRAFT_CONFLICT",
                        format!(
                            "草稿箱里已有第{number}章「{}」，{}前需先人工处理该草稿。",
                            draft.title.as_deref().unwrap_or(""),
                            mode_label(mode)
                        ),
                        Some(extra),
                    ),
                );
            }
        }
        for (_, block) in draft_blocks {
            blocks.push(block);
        }
    }

    let already_numbers: HashSet<i64> = already_on_platform
        .iter()
        .chain(already_in_drafts.iter())
        .filter_map(|item| item.get("number").and_then(Value::as_i64))
        .collect();
    let todo: Vec<&IntentChapter> = (1..=local_max)
        .filter(|number| !already_numbers.contains(number))
        .filter_map(|number| local_by_num.get(&number).copied())
        .collect();

    if mode == "publish" {
        let unpublished: Vec<&SnapshotChapter> = raw_chapters
            .iter()
            .filter(|chapter| chapter.unpublished == Some(true))
            .collect();
        if !unpublished.is_empty() {
            let nums = unpublished
                .iter()
                .take(12)
                .map(|chapter| format!("第{}章", chapter.number.unwrap_or(0)))
                .collect::<Vec<_>>()
                .join("、");
            let chapter_numbers: Vec<i64> = unpublished
                .iter()
                .filter_map(|chapter| chapter.number)
                .collect();
            let mut extra = Map::new();
            extra.insert("chapters".to_string(), json!(chapter_numbers));
            blocks.push(issue(
                "PENDING_QUEUE",
                format!("平台仍有未公开/排期中的章节（{nums}）；立即发布会打乱队列顺序，请改用定时发布或处理后重试。"),
                Some(extra),
            ));
        }
    }

    let mut targets: Vec<String> = Vec::new();
    for local in &todo {
        if !targets.contains(&local.target_volume) {
            targets.push(local.target_volume.clone());
        }
    }
    let mut actions: Vec<Value> = Vec::new();
    if !targets.is_empty() && blocks.is_empty() {
        let existing_names: Vec<String> = volumes
            .iter()
            .map(|volume| volume.name.clone().unwrap_or_default())
            .collect();
        let (volume_actions, volume_blocks) = plan_volumes(&existing_names, &targets);
        actions = volume_actions;
        blocks.extend(volume_blocks);
    }

    let mut schedule_slots_vec: Vec<(String, String)> = Vec::new();
    if mode == "schedule" && !todo.is_empty() && blocks.is_empty() {
        match schedule_slots {
            ScheduleSlots::Unavailable => blocks.push(issue(
                "SCHEDULE_UNAVAILABLE",
                "缺少排期计算器，无法生成定时发布计划。",
                None,
            )),
            ScheduleSlots::Invalid(message) => blocks.push(issue(
                "SCHEDULE_INVALID",
                format!("定时发布排期无法生成：{message}"),
                None,
            )),
            ScheduleSlots::Slots(slots) => {
                if slots.len() != todo.len() {
                    blocks.push(issue(
                        "SCHEDULE_INVALID",
                        "排期数量与待发章节数不一致。",
                        None,
                    ));
                } else {
                    schedule_slots_vec = slots;
                }
            }
            ScheduleSlots::AfterQueue {
                tail_dt,
                pub_time,
                per_day,
                now,
            } => {
                let slots = schedule_after(tail_dt, todo.len(), &pub_time, per_day, now);
                if slots.len() != todo.len() {
                    blocks.push(issue(
                        "SCHEDULE_INVALID",
                        "排期数量与待发章节数不一致。",
                        None,
                    ));
                } else {
                    schedule_slots_vec = slots;
                }
            }
        }
    }

    let mut items: Vec<Value> = Vec::new();
    for (index, local) in todo.iter().enumerate() {
        let mut item = Map::new();
        item.insert("number".to_string(), json!(local.number));
        item.insert("title".to_string(), json!(local.title));
        item.insert("titleKey".to_string(), json!(local.title_key));
        item.insert("volumeDir".to_string(), json!(local.volume_dir));
        item.insert("volumeTarget".to_string(), json!(local.target_volume));
        item.insert("path".to_string(), json!(local.path));
        item.insert("fileSha256".to_string(), json!(local.file_sha256));
        item.insert("bodySha256".to_string(), json!(local.body_sha256));
        item.insert("chars".to_string(), json!(local.chars));
        if mode == "schedule" && index < schedule_slots_vec.len() {
            let (date, time) = &schedule_slots_vec[index];
            item.insert("schedule".to_string(), json!({"date": date, "time": time}));
        }
        items.push(Value::Object(item));
    }

    let status = if !blocks.is_empty() {
        "blocked"
    } else if !items.is_empty() {
        "ready"
    } else {
        "nothing_to_do"
    };
    let summary = if status == "blocked" {
        format!(
            "不能发布到 Book ID {}：{}",
            intent.book_id,
            blocks
                .iter()
                .take(3)
                .map(|block| block["message"].as_str().unwrap_or("").to_string())
                .collect::<Vec<_>>()
                .join("；")
        )
    } else if status == "nothing_to_do" {
        format!(
            "Book ID {} 已包含本地全部 {local_max} 章，无需新建。",
            intent.book_id
        )
    } else {
        let sched_text = if mode == "schedule" && !items.is_empty() {
            let first = &items[0]["schedule"];
            let last = &items[items.len() - 1]["schedule"];
            format!(
                "；排期 {} {} → {} {}",
                first["date"].as_str().unwrap_or(""),
                first["time"].as_str().unwrap_or(""),
                last["date"].as_str().unwrap_or(""),
                last["time"].as_str().unwrap_or("")
            )
        } else {
            String::new()
        };
        format!(
            "将向 Book ID {} 新建 {} 章（第{}–{}章）；模式：{}{}；AI 申报：{}。",
            intent.book_id,
            items.len(),
            items[0]["number"].as_i64().unwrap_or(0),
            items[items.len() - 1]["number"].as_i64().unwrap_or(0),
            mode_label(mode),
            sched_text,
            if intent.use_ai { "是" } else { "否" }
        )
    };

    let local_chapters: Vec<Value> = intent
        .chapters
        .iter()
        .map(|chapter| {
            json!({
                "number": chapter.number,
                "title": chapter.title,
                "titleKey": chapter.title_key,
            })
        })
        .collect();
    let schedule_value = intent
        .schedule
        .as_ref()
        .map(|schedule| json!({"time": schedule.time, "perDay": schedule.per_day}))
        .unwrap_or(Value::Null);
    let intent_path_value = intent_path
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| json!(path.to_string_lossy().into_owned()))
        .unwrap_or(Value::Null);

    let mut body = Map::new();
    body.insert("schema".to_string(), json!(PLAN_SCHEMA));
    body.insert("toolVersion".to_string(), json!(PLAN_TOOL_VERSION));
    body.insert(
        "createdAt".to_string(),
        json!(now.to_rfc3339_opts(SecondsFormat::Secs, false)),
    );
    body.insert("intentSha256".to_string(), json!(intent.raw_sha256));
    body.insert(
        "audit".to_string(),
        json!({
            "passed": true,
            "platformRulesVersion": intent.audit.platform_rules_version,
            "checkedAt": intent.audit.checked_at,
        }),
    );
    body.insert("bookId".to_string(), json!(intent.book_id));
    body.insert("bookName".to_string(), json!(intent.book_name));
    body.insert("novelDir".to_string(), json!(intent.novel_dir));
    body.insert("uploadDir".to_string(), json!(intent.upload_dir));
    body.insert("intentPath".to_string(), intent_path_value);
    body.insert("mode".to_string(), json!(mode));
    body.insert("useAi".to_string(), json!(intent.use_ai));
    body.insert("final".to_string(), json!(intent.final_flag));
    body.insert("schedule".to_string(), schedule_value);
    body.insert("status".to_string(), json!(status));
    body.insert("summary".to_string(), json!(summary));
    body.insert(
        "local".to_string(),
        json!({
            "chapterCount": local_max,
            "chapters": local_chapters,
        }),
    );
    body.insert("items".to_string(), json!(items));
    body.insert("alreadyOnPlatform".to_string(), json!(already_on_platform));
    body.insert("alreadyInDrafts".to_string(), json!(already_in_drafts));
    body.insert("volumeActions".to_string(), json!(actions));
    body.insert("platformSnapshot".to_string(), platform.clone());
    body.insert("warnings".to_string(), json!(warnings));
    body.insert("blockingIssues".to_string(), json!(blocks));

    let body_value = Value::Object(body.clone());
    let plan_id = compute_plan_id(&body_value);
    body.insert("planId".to_string(), json!(plan_id));
    Ok(Value::Object(body))
}

pub fn compute_plan_id(plan: &Value) -> String {
    let mut body = plan.as_object().cloned().unwrap_or_default();
    body.remove("planId");
    sha256_text(&canonical_json(&Value::Object(body)))
}

pub fn verify_plan(plan: &Value, confirm_plan: &str) -> Result<Value, AgentError> {
    let plan_obj = plan
        .as_object()
        .ok_or_else(|| AgentError::new("INVALID_INTENT", "plan 必须是 JSON 对象。", EXIT_INPUT))?;
    if plan_obj.get("schema").and_then(Value::as_str) != Some(PLAN_SCHEMA) {
        return Err(AgentError::new(
            "INVALID_PLAN",
            format!("plan schema 必须是 {PLAN_SCHEMA}"),
            EXIT_INPUT,
        ));
    }
    let actual = compute_plan_id(plan);
    let plan_id = plan_obj.get("planId").and_then(Value::as_str).unwrap_or("");
    if plan_id.is_empty() || plan_id != actual {
        return Err(AgentError::new(
            "PLAN_TAMPERED",
            "计划文件内容与 planId 不匹配（文件被改动或损坏）。",
            EXIT_NEEDS_AUTHOR,
        ));
    }
    if confirm_plan.is_empty() || confirm_plan != actual {
        return Err(AgentError::new(
            "CONFIRMATION_MISMATCH",
            "确认的 planId 与计划不一致；请重新查看计划后再确认。",
            EXIT_NEEDS_AUTHOR,
        ));
    }
    if plan_obj.get("status").and_then(Value::as_str) != Some("ready") {
        let status_text = plan_obj
            .get("status")
            .map(|value| value.to_string())
            .unwrap_or_else(|| "None".to_string());
        return Err(AgentError::new(
            "PLAN_NOT_READY",
            format!("该计划状态为 {status_text}，只有 ready 计划可以执行。"),
            EXIT_NEEDS_AUTHOR,
        )
        .with_details(json!({
            "blockingIssues": plan_obj.get("blockingIssues").cloned().unwrap_or_else(|| json!([])),
        })));
    }
    let has_items = plan_obj
        .get("items")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty());
    if !has_items {
        return Err(AgentError::new(
            "INVALID_PLAN",
            "ready 计划没有待发章节。",
            EXIT_INPUT,
        ));
    }
    Ok(plan.clone())
}

pub fn verify_plan_local(plan: &Value) -> Result<BTreeMap<i64, PlainUpload>, AgentError> {
    let upload_dir_raw = plan.get("uploadDir").and_then(Value::as_str).unwrap_or("");
    let upload_dir = absolute_normalized(Path::new(upload_dir_raw));
    let mut parsed_by_number = BTreeMap::new();
    let items = plan
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for item in items {
        let rel = item.get("path").and_then(Value::as_str).unwrap_or("");
        let abs_path = absolute_normalized(&upload_dir.join(rel));
        if !is_within(&abs_path, &upload_dir) {
            return Err(AgentError::new(
                "PLAN_STALE",
                format!("计划中的章节路径非法：{rel}"),
                EXIT_NEEDS_AUTHOR,
            ));
        }
        if !abs_path.is_file() {
            return Err(AgentError::new(
                "PLAN_STALE",
                format!("计划确认后上传版被删除：{rel}"),
                EXIT_NEEDS_AUTHOR,
            ));
        }
        let parsed = read_plain_upload_file(&abs_path).map_err(|err| {
            AgentError::new(
                "PLAN_STALE",
                format!("计划确认后上传版失效：{rel}：{}", err.message),
                EXIT_NEEDS_AUTHOR,
            )
        })?;
        let expected_file_hash = item.get("fileSha256").and_then(Value::as_str).unwrap_or("");
        let expected_body_hash = item.get("bodySha256").and_then(Value::as_str).unwrap_or("");
        if parsed.file_sha256.as_deref() != Some(expected_file_hash)
            || parsed.body_sha256 != expected_body_hash
        {
            return Err(AgentError::new(
                "PLAN_STALE",
                format!("计划确认后上传版内容发生变化：{rel}"),
                EXIT_NEEDS_AUTHOR,
            ));
        }
        if item.get("number").and_then(Value::as_i64) != Some(parsed.number)
            || item.get("title").and_then(Value::as_str) != Some(parsed.title.as_str())
        {
            return Err(AgentError::new(
                "PLAN_STALE",
                format!("计划确认后上传版章号/标题变化：{rel}"),
                EXIT_NEEDS_AUTHOR,
            ));
        }
        parsed_by_number.insert(parsed.number, parsed);
    }
    Ok(parsed_by_number)
}

pub fn read_plan_file(path: &Path) -> Result<Value, AgentError> {
    let raw = fs::read(path).map_err(|err| {
        AgentError::new(
            "PLAN_NOT_FOUND",
            format!("无法读取计划文件：{}：{err}", path.display()),
            EXIT_NEEDS_AUTHOR,
        )
    })?;
    let text = String::from_utf8(raw).map_err(|err| {
        AgentError::new(
            "INVALID_PLAN",
            format!("计划文件不是合法 UTF-8 JSON：{err}"),
            EXIT_INPUT,
        )
    })?;
    serde_json::from_str(&text).map_err(|err| {
        AgentError::new(
            "INVALID_PLAN",
            format!("计划文件不是合法 UTF-8 JSON：{err}"),
            EXIT_INPUT,
        )
    })
}

pub fn atomic_write_text(path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "plan.json".to_string());
    let suffix = Uuid::new_v4().simple().to_string();
    let tmp = path.with_file_name(format!("{file_name}.tmp-{}", &suffix[..8]));
    let result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.flush()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub fn write_plan(path: &Path, plan: &Value, upload_dir: Option<&Path>) -> Result<(), AgentError> {
    let target = absolute_normalized(&expand_tilde(&path.to_string_lossy()));
    if let Some(upload_dir) = upload_dir {
        let upload_norm = absolute_normalized(upload_dir);
        if is_within(&target, &upload_norm) {
            return Err(AgentError::new(
                "INVALID_PLAN_PATH",
                format!(
                    "计划文件不能写进上传扫描目录 {}；请放到 06_发布辅助/ 等非扫描目录。",
                    upload_dir.display()
                ),
                EXIT_INPUT,
            ));
        }
    }
    let mut text = serde_json::to_string_pretty(plan)
        .map_err(|err| AgentError::new("INVALID_PLAN", err.to_string(), EXIT_INPUT))?;
    text.push('\n');
    atomic_write_text(&target, &text).map_err(|err| {
        AgentError::new(
            "INVALID_PLAN",
            format!("写入计划文件失败：{}：{err}", target.display()),
            EXIT_INPUT,
        )
    })
}

/// Exclusive per-plan lock file. A stale lock is never auto-stolen.
#[derive(Debug)]
pub struct PlanLock {
    path: PathBuf,
}

impl PlanLock {
    pub fn acquire(path: &Path) -> Result<Self, AgentError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                AgentError::new(
                    "PLAN_LOCKED",
                    format!("无法创建计划锁目录：{}：{err}", path.display()),
                    EXIT_NEEDS_AUTHOR,
                )
            })?;
        }
        let mut file = match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                return Err(AgentError::new(
                    "PLAN_LOCKED",
                    format!(
                    "已有发布任务正在使用该计划（锁文件 {}）。确认没有进程运行后可人工删除陈旧锁。",
                    path.display()
                ),
                    EXIT_NEEDS_AUTHOR,
                ))
            }
            Err(err) => {
                return Err(AgentError::new(
                    "PLAN_LOCKED",
                    format!("无法创建计划锁 {}：{err}", path.display()),
                    EXIT_NEEDS_AUTHOR,
                ))
            }
        };
        let payload = json!({"pid": std::process::id(), "startedAt": now_iso()});
        let _ = write!(file, "{payload}");
        Ok(Self {
            path: path.to_path_buf(),
        })
    }
}

impl Drop for PlanLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Convert raw platform rows to the normalized snapshot consumed by
/// `build_plan`. Mirrors `_agent_normalize_platform`.
pub fn normalize_platform(
    items: &[Value],
    drafts: &[Value],
    volumes: &[Value],
    book: Option<&Value>,
) -> Value {
    fn value_text(value: Option<&Value>) -> String {
        match value {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        }
    }

    let mut chapters: Vec<Value> = Vec::new();
    for item in items {
        let raw_title = value_text(item.get("title"));
        let number = chapter_title_num(&raw_title);
        let short = if raw_title.is_empty() {
            String::new()
        } else {
            strip_chapter_prefix(&raw_title)
        };
        let title_key_value = number
            .map(|value| json!(title_key(&short, value)))
            .unwrap_or(Value::Null);
        let status = item.get("display_status").cloned().unwrap_or(Value::Null);
        let unpublished = is_unpublished(status.as_i64().map(|value| value as i32));
        let pos = item
            .get("pos")
            .and_then(Value::as_i64)
            .or_else(|| item.get("index").and_then(Value::as_i64))
            .unwrap_or(0);
        chapters.push(json!({
            "number": number,
            "title": short,
            "titleKey": title_key_value,
            "titleRaw": raw_title,
            "displayStatus": status,
            "unpublished": unpublished,
            "timerTime": item.get("timer_time").cloned().unwrap_or(Value::Null),
            "pos": pos,
            "volumeName": item.get("volume_name").cloned().unwrap_or(Value::Null),
        }));
    }
    chapters.sort_by_key(|chapter| {
        (
            chapter["pos"].as_i64().unwrap_or(10_i64.pow(12)),
            chapter["number"].as_i64().unwrap_or(10_i64.pow(12)),
            chapter["titleRaw"].as_str().unwrap_or("").to_string(),
        )
    });

    let mut norm_drafts: Vec<Value> = Vec::new();
    for draft in drafts {
        let raw_title = value_text(draft.get("title"));
        let number = chapter_title_num(&raw_title);
        let short = if raw_title.is_empty() {
            String::new()
        } else {
            strip_chapter_prefix(&raw_title)
        };
        let title_key_value = number
            .map(|value| json!(title_key(&short, value)))
            .unwrap_or(Value::Null);
        norm_drafts.push(json!({
            "number": number,
            "title": short,
            "titleKey": title_key_value,
            "titleRaw": raw_title,
        }));
    }
    norm_drafts.sort_by_key(|draft| {
        (
            draft["number"].as_i64().unwrap_or(10_i64.pow(12)),
            draft["titleRaw"].as_str().unwrap_or("").to_string(),
        )
    });

    let norm_vols: Vec<Value> = volumes
        .iter()
        .map(|volume| {
            json!({
                "id": value_text(volume.get("volume_id")),
                "name": value_text(volume.get("volume_name")),
            })
        })
        .collect();

    let mut snapshot = Map::new();
    snapshot.insert("chapters".to_string(), json!(chapters));
    snapshot.insert("drafts".to_string(), json!(norm_drafts));
    snapshot.insert("volumes".to_string(), json!(norm_vols));
    if let Some(book) = book {
        snapshot.insert(
            "book".to_string(),
            json!({
                "id": value_text(book.get("id")),
                "name": value_text(book.get("name")),
            }),
        );
    }
    Value::Object(snapshot)
}

pub fn fail_reasons(fail_list: &[(String, String)]) -> BTreeMap<i64, Vec<String>> {
    let mut out: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for (label, reason) in fail_list {
        if let Some(number) = chapter_title_num(label) {
            out.entry(number).or_default().push(reason.clone());
        }
    }
    out
}

/// Per-chapter apply status: platform verification wins, failure reasons add
/// detail. Mirrors `_agent_item_statuses`.
pub fn item_statuses(
    plan: &Value,
    verification: Option<&[Value]>,
    verify_error: Option<&str>,
    fail_list: &[(String, String)],
) -> Value {
    let reasons_by_number = fail_reasons(fail_list);
    let mode = plan.get("mode").and_then(Value::as_str).unwrap_or("");
    let present: HashSet<(i64, String)> = verification
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some((
                        row.get("number")?.as_i64()?,
                        row.get("titleKey")?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut rows: Vec<Value> = Vec::new();
    let items = plan
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for item in items {
        let number = item.get("number").and_then(Value::as_i64).unwrap_or(0);
        let title = item.get("title").and_then(Value::as_str).unwrap_or("");
        let key = item.get("titleKey").and_then(Value::as_str).unwrap_or("");
        let reasons = reasons_by_number.get(&number).cloned().unwrap_or_default();
        if verification.is_some() && present.contains(&(number, key.to_string())) {
            rows.push(json!({"number": number, "title": title, "status": "verified", "error": Value::Null}));
            continue;
        }
        if verification.is_none() {
            if !reasons.is_empty()
                && reasons
                    .iter()
                    .all(|reason| NOT_ATTEMPTED_RE.is_match(reason))
            {
                rows.push(json!({"number": number, "title": title, "status": "not_attempted", "error": reasons[0]}));
            } else if !reasons.is_empty() {
                rows.push(json!({"number": number, "title": title, "status": "unverified", "error": format!("已上报失败但无法读取平台最终状态：{}", reasons[0])}));
            } else {
                rows.push(json!({"number": number, "title": title, "status": "unverified", "error": format!("无法读取平台最终状态：{}", verify_error.unwrap_or("未知错误"))}));
            }
            continue;
        }
        if !reasons.is_empty() {
            let status = if reasons
                .iter()
                .all(|reason| NOT_ATTEMPTED_RE.is_match(reason))
            {
                "not_attempted"
            } else {
                "failed"
            };
            rows.push(
                json!({"number": number, "title": title, "status": status, "error": reasons[0]}),
            );
        } else {
            let label = if mode == "draft" {
                "草稿箱"
            } else {
                "平台章节列表"
            };
            rows.push(json!({"number": number, "title": title, "status": "failed", "error": format!("最终复核：{label}中未找到该章")}));
        }
    }

    let mut verified = 0usize;
    let mut failed = 0usize;
    let mut not_attempted = 0usize;
    let mut unverified = 0usize;
    for row in &rows {
        match row["status"].as_str().unwrap_or("") {
            "verified" => verified += 1,
            "failed" => failed += 1,
            "not_attempted" => not_attempted += 1,
            "unverified" => unverified += 1,
            _ => {}
        }
    }
    let total = rows.len();
    let status = if verified == total {
        "completed"
    } else if unverified > 0 {
        "unverified"
    } else if verified > 0 {
        "partial"
    } else {
        "failed"
    };
    json!({
        "status": status,
        "items": rows,
        "counts": {
            "verified": verified,
            "failed": failed,
            "not_attempted": not_attempted,
            "unverified": unverified,
        },
        "total": total,
    })
}

pub fn response(
    command: &str,
    ok: bool,
    code: Option<&str>,
    message: &str,
    extra: Map<String, Value>,
) -> Value {
    let mut payload = Map::new();
    payload.insert("schema".to_string(), json!("fanqie-agent-response/v1"));
    payload.insert("ok".to_string(), json!(ok));
    payload.insert("command".to_string(), json!(command));
    if let Some(code) = code.filter(|value| !value.is_empty()) {
        payload.insert("code".to_string(), json!(code));
    }
    if !message.is_empty() {
        payload.insert("message".to_string(), json!(message));
    }
    for (key, value) in extra {
        payload.insert(key, value);
    }
    Value::Object(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, TimeZone};

    fn upload_dir_fixture() -> (tempfile::TempDir, std::path::PathBuf, Intent) {
        let dir = tempfile::tempdir().expect("temp dir");
        let upload = dir.path().join("05_番茄上传版");
        let volume = upload.join("第1卷 争命");
        fs::create_dir_all(&volume).expect("mkdir");
        let file1 = volume.join("第001章_开端.txt");
        let file2 = volume.join("第002章_异变.txt");
        let raw1 = "第1章 开端\n\n正文一\n".as_bytes();
        let raw2 = "第2章 异变\n\n正文二\n".as_bytes();
        fs::write(&file1, raw1).expect("write 1");
        fs::write(&file2, raw2).expect("write 2");
        let intent_doc = json!({
            "schema": INTENT_SCHEMA,
            "novelDir": dir.path().join("novel"),
            "uploadDir": upload,
            "bookId": "123456",
            "mode": "draft",
            "useAi": true,
            "final": false,
            "audit": {"passed": true, "platformRulesVersion": "v1", "checkedAt": "2026-12-25T15:00:00+08:00"},
            "chapters": [
                {"number": 1, "title": "开端", "volumeDir": "第1卷 争命", "path": "第1卷 争命/第001章_开端.txt", "fileSha256": sha256_bytes(raw1), "bytes": raw1.len()},
                {"number": 2, "title": "异变", "volumeDir": "第1卷 争命", "path": "第1卷 争命/第002章_异变.txt", "fileSha256": sha256_bytes(raw2), "bytes": raw2.len()}
            ]
        });
        let intent_path = dir.path().join("intent.json");
        fs::write(&intent_path, intent_doc.to_string()).expect("write intent");
        let intent = load_intent(&intent_path).expect("load intent");
        (dir, intent_path, intent)
    }

    fn fixed_now() -> DateTime<FixedOffset> {
        FixedOffset::east_opt(8 * 3600)
            .expect("offset")
            .with_ymd_and_hms(2026, 12, 25, 16, 0, 0)
            .single()
            .expect("now")
    }

    fn platform_empty() -> Value {
        json!({"chapters": [], "drafts": [], "volumes": []})
    }

    #[test]
    fn plain_upload_parser_normalizes_and_validates() {
        let parsed = parse_plain_upload_text(
            "\u{FEFF}第1章 开端\r\n\r\n**他说**：“#不是标题”\r\n\r\n> 也不是引用\n- 列表保持原样\n",
            None,
        )
        .expect("parse");
        assert_eq!(parsed.number, 1);
        assert_eq!(parsed.title, "开端");
        assert_eq!(parsed.first_line, "第1章 开端");
        assert_eq!(
            parsed.body,
            "**他说**：“#不是标题”\n> 也不是引用\n- 列表保持原样"
        );
        assert_eq!(parsed.body_sha256, sha256_text(&parsed.body));
        assert_eq!(
            parse_plain_upload_text("正文第一行\n第二行", None)
                .expect_err("bad first line")
                .code,
            "INVALID_UPLOAD_FIRST_LINE"
        );
        assert_eq!(
            parse_plain_upload_text("第1章 开端\n\n   \n", None)
                .expect_err("empty body")
                .code,
            "UPLOAD_BODY_EMPTY"
        );
        assert_eq!(
            parse_plain_upload_text("第1章 开端\n正文", Some("第002章_开端.txt"))
                .expect_err("chapter mismatch")
                .code,
            "UPLOAD_CHAPTER_MISMATCH"
        );
        assert_eq!(
            parse_plain_upload_text("第1章 开端\n正文", Some("第001章_别的.txt"))
                .expect_err("title mismatch")
                .code,
            "UPLOAD_TITLE_MISMATCH"
        );
        assert_eq!(
            parse_plain_upload_text("第1章 开端\n正文", Some("1.txt"))
                .expect_err("filename")
                .code,
            "INVALID_UPLOAD_FILENAME"
        );
        assert_eq!(
            parse_plain_upload_text("第1章 开端\n正文", Some("第001章_开端.txt"))
                .expect("valid filename")
                .number,
            1
        );
    }

    #[test]
    fn load_intent_checks_hashes_paths_and_continuity() {
        let (_dir, intent_path, intent) = upload_dir_fixture();
        assert_eq!(intent.chapters.len(), 2);
        assert_eq!(intent.chapters[0].target_volume, "第1卷：争命");
        assert_eq!(intent.chapters[1].number, 2);
        assert!(intent.chapters[0].body_sha256.len() == 64);
        assert_eq!(intent.raw_sha256, sha256_file(&intent_path).expect("hash"));

        let mut doc: Value =
            serde_json::from_str(&fs::read_to_string(&intent_path).expect("read")).expect("json");
        doc["useAi"] = json!("true");
        let bad = intent_path.with_file_name("bad.json");
        fs::write(&bad, doc.to_string()).expect("write bad");
        assert_eq!(load_intent(&bad).expect_err("useAi").code, "INVALID_INTENT");

        let mut doc: Value =
            serde_json::from_str(&fs::read_to_string(&intent_path).expect("read")).expect("json");
        doc["chapters"][0]["fileSha256"] = json!("0".repeat(64));
        fs::write(&bad, doc.to_string()).expect("write bad hash");
        assert_eq!(
            load_intent(&bad).expect_err("hash").code,
            "UPLOAD_FILE_HASH_MISMATCH"
        );

        let mut doc: Value =
            serde_json::from_str(&fs::read_to_string(&intent_path).expect("read")).expect("json");
        doc["chapters"][0]["path"] = json!("../outside.txt");
        fs::write(&bad, doc.to_string()).expect("write bad path");
        assert_eq!(load_intent(&bad).expect_err("path").code, "INVALID_INTENT");

        let mut doc: Value =
            serde_json::from_str(&fs::read_to_string(&intent_path).expect("read")).expect("json");
        doc["chapters"][0]["volumeDir"] = json!("第9卷 别处");
        fs::write(&bad, doc.to_string()).expect("write bad volume");
        assert_eq!(
            load_intent(&bad).expect_err("volume").code,
            "UPLOAD_VOLUME_PATH_MISMATCH"
        );
    }

    #[test]
    fn empty_platform_builds_ready_plan_with_volumes_and_stable_id() {
        let (_dir, _intent_path, intent) = upload_dir_fixture();
        let plan = build_plan(
            &intent,
            &platform_empty(),
            fixed_now(),
            ScheduleSlots::Unavailable,
            None,
        )
        .expect("plan");
        assert_eq!(plan["status"], "ready");
        assert_eq!(plan["items"].as_array().expect("items").len(), 2);
        assert_eq!(plan["volumeActions"][0]["action"], "will_create");
        assert_eq!(
            plan["alreadyOnPlatform"].as_array().expect("already").len(),
            0
        );
        let plan2 = build_plan(
            &intent,
            &platform_empty(),
            fixed_now(),
            ScheduleSlots::Unavailable,
            None,
        )
        .expect("plan2");
        assert_eq!(plan["planId"], plan2["planId"]);
        assert_eq!(plan["planId"].as_str().expect("id").len(), 64);
        assert!(verify_plan(&plan, plan["planId"].as_str().expect("id")).is_ok());
    }

    #[test]
    fn platform_gaps_duplicates_titles_and_book_name_are_blocked() {
        let (_dir, _intent_path, intent) = upload_dir_fixture();
        let gap = json!({"chapters": [{"number": 2, "title": "异变", "titleKey": title_key("异变", 2), "unpublished": false}], "drafts": [], "volumes": []});
        let plan =
            build_plan(&intent, &gap, fixed_now(), ScheduleSlots::Unavailable, None).expect("plan");
        let codes: Vec<&str> = plan["blockingIssues"]
            .as_array()
            .expect("blocks")
            .iter()
            .filter_map(|issue| issue["code"].as_str())
            .collect();
        assert_eq!(codes, vec!["REMOTE_GAP"]);

        let duplicate = json!({"chapters": [
            {"number": 1, "title": "开端", "titleKey": title_key("开端", 1)},
            {"number": 1, "title": "开端", "titleKey": title_key("开端", 1)}
        ], "drafts": [], "volumes": []});
        let plan = build_plan(
            &intent,
            &duplicate,
            fixed_now(),
            ScheduleSlots::Unavailable,
            None,
        )
        .expect("plan");
        assert!(plan["blockingIssues"]
            .as_array()
            .expect("blocks")
            .iter()
            .any(|issue| issue["code"] == "REMOTE_DUPLICATE"));

        let wrong_title = json!({"chapters": [{"number": 1, "title": "不同的标题", "titleKey": title_key("不同的标题", 1)}], "drafts": [], "volumes": []});
        let plan = build_plan(
            &intent,
            &wrong_title,
            fixed_now(),
            ScheduleSlots::Unavailable,
            None,
        )
        .expect("plan");
        assert!(plan["blockingIssues"]
            .as_array()
            .expect("blocks")
            .iter()
            .any(|issue| issue["code"] == "REMOTE_TITLE_CONFLICT"));

        let wrong_book = json!({"chapters": [], "drafts": [], "volumes": [], "book": {"id": "123456", "name": "别的书"}});
        let mut intent_named = intent.clone();
        intent_named.book_name = Some("我的小说".to_string());
        let plan = build_plan(
            &intent_named,
            &wrong_book,
            fixed_now(),
            ScheduleSlots::Unavailable,
            None,
        )
        .expect("plan");
        assert!(plan["blockingIssues"]
            .as_array()
            .expect("blocks")
            .iter()
            .any(|issue| issue["code"] == "BOOK_MISMATCH"));
    }

    #[test]
    fn drafts_are_skipped_in_draft_mode_and_block_in_other_modes() {
        let (_dir, _intent_path, intent) = upload_dir_fixture();
        let platform = json!({"chapters": [], "drafts": [{"number": 1, "title": "开端", "titleKey": title_key("开端", 1)}], "volumes": []});
        let plan = build_plan(
            &intent,
            &platform,
            fixed_now(),
            ScheduleSlots::Unavailable,
            None,
        )
        .expect("plan");
        assert_eq!(plan["items"].as_array().expect("items").len(), 1);
        assert_eq!(plan["items"][0]["number"], 2);
        assert_eq!(plan["alreadyInDrafts"][0]["number"], 1);

        let mut publish = intent.clone();
        publish.mode = "publish".to_string();
        let plan = build_plan(
            &publish,
            &platform,
            fixed_now(),
            ScheduleSlots::Unavailable,
            None,
        )
        .expect("plan");
        assert!(plan["blockingIssues"]
            .as_array()
            .expect("blocks")
            .iter()
            .any(|issue| issue["code"] == "DRAFT_CONFLICT"));
    }

    #[test]
    fn schedule_mode_embeds_slots_and_rejects_bad_counts() {
        let (_dir, _intent_path, intent) = upload_dir_fixture();
        let mut schedule = intent.clone();
        schedule.mode = "schedule".to_string();
        schedule.schedule = Some(ScheduleInfo {
            time: "12:00,20:00".to_string(),
            per_day: 2,
        });
        let slots = ScheduleSlots::Slots(vec![
            ("2026-12-26".to_string(), "12:00".to_string()),
            ("2026-12-26".to_string(), "20:00".to_string()),
        ]);
        let plan =
            build_plan(&schedule, &platform_empty(), fixed_now(), slots, None).expect("plan");
        assert_eq!(plan["items"][0]["schedule"]["date"], "2026-12-26");
        assert!(plan["summary"]
            .as_str()
            .expect("summary")
            .contains("2026-12-26 12:00"));

        let bad = build_plan(
            &schedule,
            &platform_empty(),
            fixed_now(),
            ScheduleSlots::Slots(vec![]),
            None,
        )
        .expect("plan");
        assert!(bad["blockingIssues"]
            .as_array()
            .expect("blocks")
            .iter()
            .any(|issue| issue["code"] == "SCHEDULE_INVALID"));
    }

    #[test]
    fn verify_plan_detects_tamper_confirmation_and_not_ready() {
        let (_dir, _intent_path, intent) = upload_dir_fixture();
        let plan = build_plan(
            &intent,
            &platform_empty(),
            fixed_now(),
            ScheduleSlots::Unavailable,
            None,
        )
        .expect("plan");
        let ok = verify_plan(&plan, plan["planId"].as_str().expect("id")).expect("verify");
        assert_eq!(ok["planId"], plan["planId"]);

        let mut tampered = plan.clone();
        tampered["items"][0]["title"] = json!("被篡改");
        assert_eq!(
            verify_plan(&tampered, tampered["planId"].as_str().expect("id"))
                .expect_err("tamper")
                .code,
            "PLAN_TAMPERED"
        );
        assert_eq!(
            verify_plan(&plan, "0000").expect_err("confirm").code,
            "CONFIRMATION_MISMATCH"
        );
        let gap = json!({"chapters": [{"number": 2, "title": "异变", "titleKey": title_key("异变", 2)}], "drafts": [], "volumes": []});
        let blocked =
            build_plan(&intent, &gap, fixed_now(), ScheduleSlots::Unavailable, None).expect("plan");
        assert_eq!(
            verify_plan(&blocked, blocked["planId"].as_str().expect("id"))
                .expect_err("blocked")
                .code,
            "PLAN_NOT_READY"
        );
    }

    #[test]
    fn verify_plan_local_reads_bodies_and_detects_stale_file() {
        let (_dir, _intent_path, intent) = upload_dir_fixture();
        let plan = build_plan(
            &intent,
            &platform_empty(),
            fixed_now(),
            ScheduleSlots::Unavailable,
            Some(std::path::Path::new("/tmp/intent.json")),
        )
        .expect("plan");
        let parsed = verify_plan_local(&plan).expect("verify local");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[&1].body, "正文一");
        let upload_dir = std::path::PathBuf::from(plan["uploadDir"].as_str().expect("upload"));
        let target = upload_dir.join(plan["items"][0]["path"].as_str().expect("path"));
        let original = fs::read(&target).expect("read original");
        fs::write(&target, [original.as_slice(), b"\nnew line"].concat()).expect("modify");
        assert_eq!(
            verify_plan_local(&plan).expect_err("stale").code,
            "PLAN_STALE"
        );
    }

    #[test]
    fn plan_lock_is_exclusive_and_cleans_up() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("plans").join("p.lock");
        {
            let _lock = PlanLock::acquire(&path).expect("lock");
            assert_eq!(
                PlanLock::acquire(&path).expect_err("relock").code,
                "PLAN_LOCKED"
            );
            assert!(path.exists());
        }
        assert!(!path.exists());
        let second = PlanLock::acquire(&path).expect("relock after release");
        assert!(path.exists());
        drop(second);
        assert!(!path.exists());
    }

    #[test]
    fn write_plan_refuses_upload_dir_and_round_trips() {
        let (dir, _intent_path, intent) = upload_dir_fixture();
        let plan = build_plan(
            &intent,
            &platform_empty(),
            fixed_now(),
            ScheduleSlots::Unavailable,
            None,
        )
        .expect("plan");
        let upload_dir = std::path::PathBuf::from(plan["uploadDir"].as_str().expect("upload"));
        assert_eq!(
            write_plan(&upload_dir.join("plan.json"), &plan, Some(&upload_dir))
                .expect_err("protected")
                .code,
            "INVALID_PLAN_PATH"
        );
        let out = dir.path().join("06_发布辅助").join("plan.json");
        write_plan(&out, &plan, Some(&upload_dir)).expect("write");
        assert_eq!(
            read_plan_file(&out).expect("read")["planId"],
            plan["planId"]
        );
        assert!(out.exists());
    }

    #[test]
    fn platform_normalization_matches_python_shape() {
        let items = vec![
            json!({"title": "第1章 开端", "display_status": 1, "index": 10000, "pos": 0, "volume_name": "第一卷：争命"}),
            json!({"title": "第2章 异变", "display_status": 10, "timer_time": 1793000000, "index": 10001, "pos": 1, "volume_name": "第一卷：争命"}),
            json!({"title": "第3章 归途", "display_status": 4, "index": 10002, "pos": 2, "volume_name": "第一卷：争命"}),
        ];
        let snap = normalize_platform(
            &items,
            &[json!({"title": "第4章 草稿"})],
            &[json!({"volume_id": 11, "volume_name": "第一卷：争命"})],
            Some(&json!({"id": "123456", "name": "我的小说"})),
        );
        assert_eq!(snap["chapters"][0]["title"], "开端");
        assert_eq!(snap["chapters"][0]["number"], 1);
        assert_eq!(snap["chapters"][1]["unpublished"], true);
        assert_eq!(snap["chapters"][2]["displayStatus"], 4);
        assert_eq!(snap["drafts"][0]["number"], 4);
        assert_eq!(
            snap["volumes"][0],
            json!({"id": "11", "name": "第一卷：争命"})
        );
        assert_eq!(snap["book"], json!({"id": "123456", "name": "我的小说"}));
    }

    #[test]
    fn item_statuses_follow_verification_then_failure_reasons() {
        let plan = json!({"mode": "publish", "items": [
            {"number": 1, "title": "开端", "titleKey": title_key("开端", 1)},
            {"number": 2, "title": "异变", "titleKey": title_key("异变", 2)},
            {"number": 3, "title": "归途", "titleKey": title_key("归途", 3)}
        ]});
        let verification = vec![json!({"number": 1, "titleKey": title_key("开端", 1)})];
        let statuses = item_statuses(
            &plan,
            Some(&verification),
            None,
            &[
                ("第2章 异变".to_string(), "提交后平台查不到该章".to_string()),
                ("第3章 归途".to_string(), "前方中止，未处理".to_string()),
            ],
        );
        assert_eq!(statuses["status"], "partial");
        assert_eq!(
            statuses["counts"],
            json!({"verified": 1, "failed": 1, "not_attempted": 1, "unverified": 0})
        );
        let unknown = item_statuses(&plan, None, Some("网络超时"), &[]);
        assert_eq!(unknown["status"], "unverified");
        assert!(unknown["items"][0]["error"]
            .as_str()
            .expect("error")
            .contains("网络超时"));
    }
}
