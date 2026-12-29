//! Volume naming, whole-book position mapping and inventory/continuity guards.
//!
//! Multi-volume chapter indexes are encoded as `volume_slot * 10000 + local
//! position`. Comparing a raw index with the chapter number in the title
//! would mark an entire volume as misplaced. All callers use the one
//! `global_position` conversion here.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::audit::{audit_chapter_positions, DISPLAY_PENDING, MOVE_WINDOW_H};
use crate::chapter::{chapter_title_num, cn_to_int, natural_sort_key, ParsedChapter};
use crate::filters::compress_chapter_nums;
use crate::schedule::de_id;
use crate::schedule::PlatformItem;

pub const MAX_VOLUME_NAME_LEN: usize = 16;
pub const VOLUME_INDEX_STRIDE: i64 = 10_000;

static LEADING_NUM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d+[\s._\-、]+").expect("valid leading-number regex"));
static VOL_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:第\s*[一二三四五六七八九十百千万零〇\d]+\s*卷|卷\s*[一二三四五六七八九十百千万零〇\d]+)[\s:：·•._\-—]+",
    )
    .expect("valid volume-prefix regex")
});
static CHAPTER_RANGE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[（(]\s*第?\s*\d+\s*[-–—~～至]\s*\d+\s*章\s*[)）]\s*$")
        .expect("valid chapter-range regex")
});
static PURE_VOL_ORDINAL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:第\s*([一二三四五六七八九十百千万零〇\d]+)\s*卷|卷\s*([一二三四五六七八九十百千万零〇\d]+)|(\d+))$")
        .expect("valid pure-volume ordinal regex")
});
static PREFIX_VOL_ORDINAL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:第\s*([一二三四五六七八九十百千万零〇\d]+)\s*卷|卷\s*([一二三四五六七八九十百千万零〇\d]+))(?:$|[\s:：·•._\-—])")
        .expect("valid volume-prefix ordinal regex")
});

fn parse_cn_or_int(token: &str) -> Option<i64> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    if token.chars().all(|c| c.is_ascii_digit()) {
        let value = token.parse::<i64>().ok()?;
        return (value > 0).then_some(value);
    }
    let value = cn_to_int(token);
    (value > 0).then_some(value as i64)
}

fn capture_ordinal(caps: &regex::Captures<'_>) -> Option<i64> {
    for index in 1..caps.len() {
        if let Some(value) = caps.get(index) {
            return parse_cn_or_int(value.as_str());
        }
    }
    None
}

/// Return a positive ordinal only when the input itself is a pure volume
/// ordinal (`第一卷`, `卷一`, `第2卷`, `2`); otherwise `None`.
pub fn extract_volume_ordinal(raw_name: &str) -> Option<i64> {
    let text = raw_name.trim();
    if text.is_empty() {
        return None;
    }
    let caps = PURE_VOL_ORDINAL_RE.captures(text)?;
    capture_ordinal(&caps)
}

/// Extract a volume ordinal from a full name prefix (`第二卷：归途续篇` -> 2).
pub fn extract_prefix_volume_ordinal(full_name: &str) -> Option<i64> {
    let text = full_name.trim();
    if text.is_empty() {
        return None;
    }
    let caps = PREFIX_VOL_ORDINAL_RE.captures(text)?;
    let token = caps
        .get(1)
        .or_else(|| caps.get(2))
        .map(|value| value.as_str())?;
    parse_cn_or_int(token)
}

/// Normalize a full volume name for exact comparison: unify colons, drop all
/// whitespace and lowercase.
pub fn normalize_full_volume_name(raw_name: &str) -> String {
    let text = raw_name.trim();
    if text.is_empty() {
        return String::new();
    }
    let text = text.replace(':', "：");
    let whitespace = Regex::new(r"\s+").expect("valid whitespace regex");
    whitespace.replace_all(&text, "").to_lowercase()
}

/// Strip only the directory ordering number, explicit volume prefix and an
/// explicit chapter range; keep subtitles, years and the full name.
pub fn extract_pure_volume_name(raw_name: &str) -> String {
    let without_leading = LEADING_NUM_RE.replace(raw_name.trim(), "");
    let name = without_leading.trim();
    let without_prefix = VOL_PREFIX_RE.replace(name, "");
    let without_range = CHAPTER_RANGE_RE.replace(without_prefix.trim(), "");
    without_range.trim().to_string()
}

/// Key comparison for names coming from a directory or platform: the platform
/// title has no local directory annotations, so only the explicit volume
/// prefix is removed here; digits and brackets inside the real name stay.
pub fn normalize_volume_key(name: &str) -> String {
    normalize_full_volume_name(&VOL_PREFIX_RE.replace(name.trim(), ""))
}

/// Strict volume-name match; substring matching is forbidden.
pub fn volume_names_match(existing_full_name: &str, target_name: &str) -> bool {
    if existing_full_name.is_empty() || target_name.is_empty() {
        return false;
    }
    if normalize_full_volume_name(existing_full_name) == normalize_full_volume_name(target_name) {
        return true;
    }

    let target_trimmed = target_name.trim();
    let target_without_leading = LEADING_NUM_RE.replace(target_trimmed, "");
    let target = target_without_leading.trim();

    if let Some(target_ordinal) = extract_volume_ordinal(target) {
        let existing_ordinal = extract_prefix_volume_ordinal(existing_full_name);
        return existing_ordinal == Some(target_ordinal);
    }

    let ordinal = extract_prefix_volume_ordinal(target);
    if ordinal.is_some() && extract_prefix_volume_ordinal(existing_full_name) != ordinal {
        return false;
    }

    let existing_key = normalize_volume_key(existing_full_name);
    let target_key = normalize_volume_key(target);
    !existing_key.is_empty() && !target_key.is_empty() && existing_key == target_key
}

/// Target name used for creation and reconciliation. A directory sort number
/// is dropped; an explicit volume ordinal is preserved.
pub fn volume_target(raw: &str) -> String {
    let trimmed = raw.trim();
    let name = LEADING_NUM_RE.replace(trimmed, "");
    let name = name.trim();
    let ordinal = extract_prefix_volume_ordinal(name);
    let pure = extract_pure_volume_name(trimmed);
    let Some(ordinal) = ordinal else {
        return pure;
    };
    let explicit_pure_ordinal = extract_volume_ordinal(name).is_some();
    if pure.is_empty() || explicit_pure_ordinal {
        format!("第{ordinal}卷")
    } else {
        format!("第{ordinal}卷：{pure}")
    }
}

/// Reject ambiguous names, mismatched ordinals and out-of-order new volumes.
pub fn plan_volume_creation(
    existing: &[String],
    targets: &[String],
) -> Result<Vec<String>, String> {
    let mut missing: Vec<String> = Vec::new();
    for target in targets {
        if extract_pure_volume_name(target).chars().count() > MAX_VOLUME_NAME_LEN {
            return Err(format!(
                "「{target}」的卷名超过 {MAX_VOLUME_NAME_LEN} 字，请缩短后再新建。"
            ));
        }

        let hits: Vec<&String> = existing
            .iter()
            .chain(missing.iter())
            .filter(|name| volume_names_match(name, target))
            .collect();
        if hits.len() > 1 {
            return Err(format!("分卷「{target}」存在歧义，请核对卷号和卷名。"));
        }
        if !hits.is_empty() {
            continue;
        }

        let ordinal = extract_prefix_volume_ordinal(target);
        if extract_volume_ordinal(target).is_some() {
            return Err(format!("找不到指定分卷「{target}」，新建时请提供卷名。"));
        }
        if let Some(ordinal) = ordinal {
            let names: Vec<&String> = existing.iter().chain(missing.iter()).collect();
            let numbers: Vec<Option<i64>> = names
                .iter()
                .map(|name| extract_prefix_volume_ordinal(name))
                .collect();
            let has_unnamed_ordinal = numbers.iter().any(Option::is_none);
            let max_ordinal = numbers.iter().flatten().copied().max().unwrap_or(0);
            let same_key = names
                .iter()
                .any(|name| normalize_volume_key(name) == normalize_volume_key(target));
            if numbers.contains(&Some(ordinal))
                || same_key
                || has_unnamed_ordinal
                || ordinal != max_ordinal + 1
            {
                return Err(format!(
                    "「{target}」与已有分卷或下一卷的卷号冲突，请核对目录和平台分卷。"
                ));
            }
        }
        missing.push(target.clone());
    }
    Ok(missing)
}

/// Scan direct subdirectories of a chapter root and derive volume targets in
/// natural-sort order, removing duplicate normalized names.
pub fn infer_volume_names_from_dir(directory: &Path) -> Vec<String> {
    if !directory.is_dir() {
        return Vec::new();
    }
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut subdirs: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && !path
                    .file_name()
                    .map(|name| name.to_string_lossy().starts_with('.'))
                    .unwrap_or(false)
        })
        .collect();
    subdirs.sort_by_cached_key(|path| natural_sort_key(path));

    let mut result = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for sub in subdirs {
        let name = sub
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        let pure = volume_target(&name);
        let key = normalize_full_volume_name(&pure);
        if !pure.is_empty() && seen.insert(key) {
            result.push(pure);
        }
    }
    result
}

/// Platform volume record used by volume-name resolution and coverage checks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeInfo {
    #[serde(default, deserialize_with = "de_id")]
    pub volume_id: String,
    #[serde(default)]
    pub volume_name: String,
    #[serde(default)]
    pub item_count: Option<i64>,
    #[serde(default)]
    pub index: Option<i64>,
}

fn volume_label(volume: &VolumeInfo) -> String {
    if volume.volume_name.is_empty() {
        "未命名".to_string()
    } else {
        volume.volume_name.clone()
    }
}

fn finish_volume_hit(hits: Vec<&VolumeInfo>, spec: &str, kind: &str) -> Result<VolumeInfo, String> {
    if hits.len() > 1 {
        let names = hits
            .iter()
            .map(|volume| {
                let label = volume_label(volume);
                let id = if volume.volume_id.is_empty() {
                    "无"
                } else {
                    &volume.volume_id
                };
                format!("{label}(id={id})")
            })
            .collect::<Vec<_>>()
            .join("、");
        return Err(format!(
            "分卷「{spec}」存在歧义（按{kind}同时匹配到 {} 个分卷：{names}），请改填完整分卷名或 volume_id",
            hits.len()
        ));
    }
    let chosen = hits[0];
    if chosen.volume_id.trim().is_empty() {
        let name = if chosen.volume_name.is_empty() {
            spec
        } else {
            &chosen.volume_name
        };
        return Err(format!("分卷「{name}」缺少 volume_id，无法安全限定"));
    }
    Ok(chosen.clone())
}

/// Resolve a user volume spec to one platform record by strict precedence:
/// volume_id, normalized full name, pure ordinal, then full-name rules.
pub fn resolve_unique_volume(
    volumes: &[VolumeInfo],
    volume_spec: &str,
) -> Result<VolumeInfo, String> {
    let spec = volume_spec.trim();
    if spec.is_empty() {
        return Err("限定分卷不能为空".to_string());
    }
    if volumes.is_empty() {
        return Err(format!(
            "平台未返回分卷列表，无法唯一确定目标分卷「{spec}」"
        ));
    }

    let id_hits: Vec<&VolumeInfo> = volumes
        .iter()
        .filter(|volume| volume.volume_id.trim() == spec)
        .collect();
    if !id_hits.is_empty() {
        return finish_volume_hit(id_hits, spec, "volume_id");
    }

    let spec_full = normalize_full_volume_name(spec);
    let full_hits: Vec<&VolumeInfo> = volumes
        .iter()
        .filter(|volume| normalize_full_volume_name(&volume.volume_name) == spec_full)
        .collect();
    if !full_hits.is_empty() {
        return finish_volume_hit(full_hits, spec, "完整卷名");
    }

    if let Some(spec_ordinal) = extract_volume_ordinal(spec) {
        let ordinal_hits: Vec<&VolumeInfo> = volumes
            .iter()
            .filter(|volume| {
                extract_prefix_volume_ordinal(&volume.volume_name) == Some(spec_ordinal)
            })
            .collect();
        if !ordinal_hits.is_empty() {
            return finish_volume_hit(ordinal_hits, spec, "卷序号");
        }
        let available = volumes
            .iter()
            .map(|volume| {
                if volume.volume_name.is_empty() {
                    volume.volume_id.clone()
                } else {
                    volume.volume_name.clone()
                }
            })
            .collect::<Vec<_>>()
            .join("、");
        return Err(format!(
            "未找到第 {spec_ordinal} 卷（平台现有分卷：{available}）"
        ));
    }

    let matches: Vec<&VolumeInfo> = volumes
        .iter()
        .filter(|volume| volume_names_match(&volume.volume_name, spec))
        .collect();
    if !matches.is_empty() {
        return finish_volume_hit(matches, spec, "卷号与卷名");
    }

    let spec_without_leading = LEADING_NUM_RE.replace(spec, "");
    if extract_prefix_volume_ordinal(spec_without_leading.trim()).is_some() {
        return Err(format!("未找到完整分卷名「{spec}」，请核对卷号和卷名"));
    }

    let available = volumes
        .iter()
        .map(|volume| {
            if volume.volume_name.is_empty() {
                volume.volume_id.clone()
            } else {
                volume.volume_name.clone()
            }
        })
        .collect::<Vec<_>>()
        .join("、");
    Err(format!(
        "未找到唯一匹配的分卷「{spec}」（平台现有分卷：{available}）"
    ))
}

/// Convert a raw `chapter_list` index into a whole-book position.
pub fn global_position(index: i64, offsets: &HashMap<i64, i64>) -> i64 {
    let volume = index.div_euclid(VOLUME_INDEX_STRIDE);
    offsets.get(&volume).copied().unwrap_or(0) + index.rem_euclid(VOLUME_INDEX_STRIDE)
}

/// Visible chapter ids and volumes whose item count matches the platform
/// volume metadata. Missing/duplicate item ids make coverage untrustworthy.
pub fn chapter_coverage(
    items: &[PlatformItem],
    volumes: &[VolumeInfo],
) -> (HashSet<String>, HashSet<String>) {
    let mut remaining_ids: HashSet<String> = HashSet::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for item in items {
        let item_id = item.item_id.trim();
        let volume_id = item.volume_id.as_deref().unwrap_or("").trim();
        *counts.entry(volume_id.to_string()).or_default() += 1;
        if !item_id.is_empty() {
            remaining_ids.insert(item_id.to_string());
        }
    }
    if remaining_ids.len() != items.len() {
        return (remaining_ids, HashSet::new());
    }

    let mut covered = HashSet::new();
    for volume in volumes {
        let volume_id = volume.volume_id.trim();
        let count = counts.get(volume_id).copied().unwrap_or(0);
        if !volume_id.is_empty() && volume.item_count.map(|value| value as usize) == Some(count) {
            covered.insert(volume_id.to_string());
        }
    }
    (remaining_ids, covered)
}

/// Require every volume to be fully covered before using "not in list" as
/// proof that a chapter is absent. Used by daily publishing to find the true
/// last chapter across all volumes.
pub fn require_full_inventory(
    items: &[PlatformItem],
    volumes: &[VolumeInfo],
) -> Result<(), String> {
    let (_, covered) = chapter_coverage(items, volumes);
    let all_items_covered = items.iter().all(|item| {
        let volume_id = item.volume_id.as_deref().unwrap_or("").trim();
        covered.contains(volume_id)
    });
    if volumes.is_empty() || covered.len() != volumes.len() || !all_items_covered {
        return Err(
            "平台分卷或章节列表不完整，无法确定末章，已停止续发。请刷新作品后重试。".to_string(),
        );
    }
    Ok(())
}

/// Highest chapter number parsed from titles; 0 for an empty book.
pub fn compute_platform_max_chapter_num(items: &[PlatformItem]) -> i64 {
    items
        .iter()
        .filter_map(|item| chapter_title_num(&item.title))
        .max()
        .unwrap_or(0)
}

/// Pre-publish continuity check for daily auto-publishing. Returns the
/// platform maximum chapter number and any issues that must abort before the
/// first chapter is submitted.
pub fn check_platform_continuity(items: &[PlatformItem]) -> (i64, Vec<String>) {
    if items.is_empty() {
        return (0, Vec::new());
    }
    let mut issues = Vec::new();

    if let Some(pending) = items
        .iter()
        .find(|item| item.display_status == Some(DISPLAY_PENDING))
    {
        issues.push(format!(
            "「{}」仍待发布，请等已有排期发布后再启动每日循环。",
            pending.title
        ));
    }

    let report = audit_chapter_positions(items, None, MOVE_WINDOW_H);
    if !report.pending_bad.is_empty() {
        issues.push(format!(
            "平台未公开段有 {} 章位置与章号错位",
            report.pending_bad.len()
        ));
    }

    let published: Vec<&crate::audit::MisplacedRow> = report
        .misplaced_pub
        .iter()
        .filter(|row| row.review_failed != Some(true))
        .collect();
    if !published.is_empty() {
        let nums: Vec<i64> = published.iter().map(|row| row.num).collect();
        issues.push(format!(
            "平台已发布段有 {} 章位置错位（章号 {}）",
            published.len(),
            compress_chapter_nums(&nums)
        ));
    }

    let reviewing_wrong: Vec<_> = report.reviewing.iter().filter(|row| row.wrong).collect();
    if let Some(first) = reviewing_wrong.first() {
        issues.push(format!(
            "审核中的章节有 {} 章错位，位置 {} 是「{}」",
            reviewing_wrong.len(),
            first.index,
            first.title
        ));
    }
    let rejected_wrong: Vec<_> = report.rejected.iter().filter(|row| row.wrong).collect();
    if let Some(first) = rejected_wrong.first() {
        issues.push(format!(
            "审核未通过的章节有 {} 章错位，位置 {} 是「{}」",
            rejected_wrong.len(),
            first.index,
            first.title
        ));
    }

    if let Some(order_break) = &report.order_break {
        issues.push(format!(
            "平台读者顺序在位置 {} 断裂（影响 {} 章）",
            order_break.at, order_break.affected
        ));
    }
    if !report.sched_inverted.is_empty() {
        issues.push(format!(
            "平台未公开段存在 {} 章排期倒挂",
            report.sched_inverted.len()
        ));
    }
    if !report.sched_clash.is_empty() {
        issues.push(format!(
            "平台未公开段存在 {} 个发布时刻冲突",
            report.sched_clash.len()
        ));
    }

    let mut seen: BTreeMap<i64, usize> = BTreeMap::new();
    for item in items {
        if let Some(number) = chapter_title_num(&item.title) {
            *seen.entry(number).or_default() += 1;
        }
    }
    let max_num = seen.keys().next_back().copied().unwrap_or(0);
    let duplicates: Vec<i64> = seen
        .iter()
        .filter(|(_, count)| **count > 1)
        .map(|(number, _)| *number)
        .collect();
    if !duplicates.is_empty() {
        issues.push(format!(
            "平台存在重复章号：{}",
            compress_chapter_nums(&duplicates)
        ));
    }
    if max_num > 0 {
        let missing: Vec<i64> = (1..=max_num)
            .filter(|number| !seen.contains_key(number))
            .collect();
        if !missing.is_empty() {
            issues.push(format!(
                "平台 1–{max_num} 章中段缺失章号：{}",
                compress_chapter_nums(&missing)
            ));
        }
    }

    (max_num, issues)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextSelection {
    pub indices: Vec<usize>,
    pub remaining: usize,
}

fn display_names_from_paths(chapters: &[ParsedChapter], indices: &[usize]) -> Vec<String> {
    indices
        .iter()
        .filter_map(|&index| chapters.get(index))
        .map(|chapter| {
            chapter
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .collect()
}

/// Select the next strictly consecutive local chapters after
/// `platform_max_num`. Any unreadable/unnumbered file, duplicate, reversed
/// order or gap before the batch aborts before the first submission.
pub fn select_next_local_chapters(
    chapters: &[ParsedChapter],
    skipped_files: &[String],
    platform_max_num: i64,
    batch_size: i64,
) -> Result<NextSelection, String> {
    if batch_size <= 0 {
        return Err(format!("每次发布章数必须为正整数，当前: {batch_size}"));
    }

    if !skipped_files.is_empty() {
        let first = skipped_files
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("、");
        let more = if skipped_files.len() > 5 {
            format!(" 等共 {} 个文件", skipped_files.len())
        } else {
            String::new()
        };
        return Err(format!(
            "本地存在无法读取的章节文件（{first}{more}），为防静默跳章已中止，请修复文件权限/编码后重试"
        ));
    }

    let mut pending: Vec<(usize, i64)> = Vec::new();
    let mut unnumbered: Vec<String> = Vec::new();
    for (index, chapter) in chapters.iter().enumerate() {
        let Some(raw) = chapter.chapter_num.as_deref() else {
            unnumbered.push(display_names_from_paths(chapters, &[index]).remove(0));
            continue;
        };
        let Ok(number) = raw.parse::<i64>() else {
            unnumbered.push(display_names_from_paths(chapters, &[index]).remove(0));
            continue;
        };
        if number > platform_max_num {
            pending.push((index, number));
        }
    }
    if !unnumbered.is_empty() {
        let names = unnumbered
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("、");
        return Err(format!(
            "本地目录存在无法解析章号的文件（{names}），请在文件名或首行标题中补全章号后重试"
        ));
    }
    if pending.is_empty() {
        return Ok(NextSelection {
            indices: Vec::new(),
            remaining: 0,
        });
    }

    let mut seen: HashSet<i64> = HashSet::new();
    let mut duplicates: Vec<i64> = Vec::new();
    let mut out_of_order: Vec<String> = Vec::new();
    let mut previous: Option<i64> = None;
    for &(_, number) in &pending {
        if !seen.insert(number) {
            duplicates.push(number);
        }
        if let Some(previous) = previous {
            if number < previous {
                out_of_order.push(format!("第{previous}章 -> 第{number}章"));
            }
        }
        previous = Some(number);
    }
    if !duplicates.is_empty() {
        duplicates.sort_unstable();
        duplicates.dedup();
        return Err(format!(
            "本地待发章节存在重复章号（{}），已中止以防重发/错位",
            compress_chapter_nums(&duplicates)
        ));
    }
    if !out_of_order.is_empty() {
        return Err(format!(
            "本地待发章节存在倒序（{}），已中止以防永久错位",
            out_of_order
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("；")
        ));
    }

    let chosen: Vec<(usize, i64)> = pending.iter().copied().take(batch_size as usize).collect();
    let mut expected = platform_max_num + 1;
    let mut missing_nums: Vec<i64> = Vec::new();
    for &(_, number) in &chosen {
        if number > expected {
            missing_nums.extend(expected..number);
        }
        expected = expected.max(number) + 1;
    }
    if !missing_nums.is_empty() {
        return Err(format!(
            "本地待发章节不连续（平台末章为第{platform_max_num}章，缺失第 {} 章），为避免在平台留下永久缺口，已在首章提交前中止",
            compress_chapter_nums(&missing_nums)
        ));
    }

    Ok(NextSelection {
        indices: chosen.iter().map(|(index, _)| *index).collect(),
        remaining: pending.len().saturating_sub(chosen.len()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::{DISPLAY_PENDING, DISPLAY_PUBLISHED, DISPLAY_REVIEW_FAILED};

    fn platform(pos: i64, title: &str, status: i32) -> PlatformItem {
        PlatformItem {
            pos: Some(pos),
            index: Some(pos),
            title: title.to_string(),
            display_status: Some(status),
            item_id: format!("id-{pos}"),
            volume_id: Some("vol-1".to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn global_position_translates_volume_offsets() {
        let offsets = HashMap::from([(0, 0), (1, 100), (2, 250)]);
        assert_eq!(global_position(1, &offsets), 1);
        assert_eq!(global_position(100, &offsets), 100);
        assert_eq!(global_position(10001, &offsets), 101);
        assert_eq!(global_position(20001, &offsets), 251);
    }

    #[test]
    fn volume_name_matching_is_exact_and_ordinal_aware() {
        assert!(volume_names_match("第一卷: 归途", "第一卷：归途"));
        assert!(volume_names_match("第一卷：归途", "归途"));
        assert!(volume_names_match("第二卷：归途续篇", "第二卷"));
        assert!(!volume_names_match("第二卷：归途续篇", "归途"));
        assert!(volume_names_match("第二卷：归途续篇", "02_卷二_归途续篇"));
        assert!(!volume_names_match("01_卷一_归途", "归途"));
    }

    #[test]
    fn volume_target_keeps_explicit_ordinal_and_drops_directory_number() {
        assert_eq!(volume_target("01_卷一_争命"), "第1卷：争命");
        assert_eq!(volume_target("第一卷：争命"), "第1卷：争命");
        assert_eq!(volume_target("卷三 · 烛照"), "第3卷：烛照");
        assert_eq!(volume_target("番外"), "番外");
        assert_eq!(volume_target("2"), "2");
    }

    #[test]
    fn plan_volume_creation_rejects_duplicates_and_bad_ordinals() {
        let existing = vec!["第一卷：归途".to_string(), "第二卷：归途续篇".to_string()];
        assert_eq!(
            plan_volume_creation(&existing, &["第三卷：新章".to_string()]).expect("plan"),
            vec!["第三卷：新章".to_string()]
        );
        assert_eq!(
            plan_volume_creation(&existing, &["归途".to_string()]).expect("existing"),
            Vec::<String>::new()
        );
        assert!(plan_volume_creation(&existing, &["第四卷：跳号".to_string()]).is_err());
        assert!(plan_volume_creation(&existing, &["第三卷".to_string()]).is_err());
        // Pure ordinals that already exist are treated as "already present".
        assert_eq!(
            plan_volume_creation(&existing, &["第一卷".to_string()]).expect("existing ordinal"),
            Vec::<String>::new()
        );
        assert!(plan_volume_creation(
            &existing,
            &["第三卷：这是一个非常非常非常非常长的卷名啊".to_string()]
        )
        .is_err());
    }

    #[test]
    fn resolve_unique_volume_prefers_id_then_full_name_then_ordinal() {
        let volumes = vec![
            VolumeInfo {
                volume_id: "v1".to_string(),
                volume_name: "第一卷：归途".to_string(),
                item_count: Some(2),
                index: Some(1),
            },
            VolumeInfo {
                volume_id: "v2".to_string(),
                volume_name: "第二卷：归途续篇".to_string(),
                item_count: Some(1),
                index: Some(2),
            },
        ];
        assert_eq!(
            resolve_unique_volume(&volumes, "v2").expect("id").volume_id,
            "v2"
        );
        assert_eq!(
            resolve_unique_volume(&volumes, "第一卷: 归途")
                .expect("full")
                .volume_id,
            "v1"
        );
        assert_eq!(
            resolve_unique_volume(&volumes, "第一卷")
                .expect("ordinal")
                .volume_id,
            "v1"
        );
        assert_eq!(
            resolve_unique_volume(&volumes, "归途续篇")
                .expect("pure name")
                .volume_id,
            "v2"
        );
        assert!(resolve_unique_volume(&volumes, "归途").is_ok());
        assert!(resolve_unique_volume(&volumes, "第三卷").is_err());
        let mut ambiguous = volumes.clone();
        ambiguous.push(VolumeInfo {
            volume_id: "v3".to_string(),
            volume_name: "第一卷：另一版".to_string(),
            ..Default::default()
        });
        assert!(resolve_unique_volume(&ambiguous, "第一卷").is_err());
    }

    #[test]
    fn coverage_requires_unique_ids_and_matching_volume_counts() {
        let items = vec![
            platform(1, "第1章", DISPLAY_PENDING),
            platform(2, "第2章", DISPLAY_PENDING),
            PlatformItem {
                pos: Some(3),
                title: "第3章".to_string(),
                display_status: Some(DISPLAY_PENDING),
                item_id: "id-3".to_string(),
                volume_id: Some("vol-2".to_string()),
                ..Default::default()
            },
        ];
        let volumes = vec![
            VolumeInfo {
                volume_id: "vol-1".to_string(),
                volume_name: "第一卷".to_string(),
                item_count: Some(2),
                index: Some(1),
            },
            VolumeInfo {
                volume_id: "vol-2".to_string(),
                volume_name: "第二卷".to_string(),
                item_count: Some(1),
                index: Some(2),
            },
        ];
        let (ids, covered) = chapter_coverage(&items, &volumes);
        assert_eq!(ids.len(), 3);
        assert_eq!(covered.len(), 2);
        assert!(require_full_inventory(&items, &volumes).is_ok());

        let mut duplicate = items.clone();
        duplicate[1].item_id = duplicate[0].item_id.clone();
        let (ids, covered) = chapter_coverage(&duplicate, &volumes);
        assert_eq!(ids.len(), 2);
        assert!(covered.is_empty());

        let wrong_count = vec![VolumeInfo {
            volume_id: "vol-1".to_string(),
            volume_name: "第一卷".to_string(),
            item_count: Some(3),
            index: Some(1),
        }];
        assert!(require_full_inventory(&items, &wrong_count).is_err());
    }

    #[test]
    fn continuity_check_reports_missing_duplicate_and_misplaced_chapters() {
        let items = vec![
            platform(1, "第1章 开始", DISPLAY_PUBLISHED),
            platform(2, "第2章 继续", DISPLAY_PUBLISHED),
            platform(3, "第2章 重复", DISPLAY_PUBLISHED),
            platform(4, "第5章 缺号", DISPLAY_REVIEW_FAILED),
        ];
        let (max_num, issues) = check_platform_continuity(&items);
        assert_eq!(max_num, 5);
        assert!(
            issues.iter().any(|line| line.contains("重复章号")),
            "{issues:?}"
        );
        assert!(
            issues.iter().any(|line| line.contains("中段缺失章号")),
            "{issues:?}"
        );
        assert!(
            issues.iter().any(|line| line.contains("位置错位")),
            "{issues:?}"
        );
    }

    fn parsed(index: i64, title: &str) -> ParsedChapter {
        ParsedChapter {
            chapter_num: Some(index.to_string()),
            title: title.to_string(),
            content: String::new(),
            path: std::path::PathBuf::from(format!("{index:03}_{title}.md")),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn next_local_selection_requires_strictly_consecutive_after_platform_max() {
        let chapters = vec![
            parsed(1, "旧章"),
            parsed(11, "下一章"),
            parsed(12, "再下一章"),
            parsed(13, "第三章"),
        ];
        let selection = select_next_local_chapters(&chapters, &[], 10, 2).expect("selection");
        assert_eq!(selection.indices, vec![1, 2]);
        assert_eq!(selection.remaining, 1);

        let gap = vec![parsed(11, "下一章"), parsed(13, "跳号")];
        let err = select_next_local_chapters(&gap, &[], 10, 2).expect_err("gap");
        assert!(err.contains("不连续"), "{err}");

        let reversed = vec![parsed(12, "后"), parsed(11, "前")];
        let err = select_next_local_chapters(&reversed, &[], 10, 2).expect_err("reversed");
        assert!(err.contains("倒序"), "{err}");

        let duplicate = vec![parsed(11, "A"), parsed(11, "B")];
        let err = select_next_local_chapters(&duplicate, &[], 10, 2).expect_err("duplicate");
        assert!(err.contains("重复章号"), "{err}");

        let unnumbered = vec![ParsedChapter {
            chapter_num: None,
            title: "番外".to_string(),
            content: String::new(),
            path: std::path::PathBuf::from("番外.md"),
            warnings: Vec::new(),
        }];
        let err = select_next_local_chapters(&unnumbered, &[], 10, 2).expect_err("unnumbered");
        assert!(err.contains("无法解析章号"), "{err}");
    }
}
