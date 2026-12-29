//! Scheduling, queue state and "publish order == directory order" guards.
//!
//! These rules come from real incidents: new chapters can only be appended,
//! every unpublished chapter occupies a future slot, and a slot collision or
//! inversion can make readers see chapters out of order.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::LazyLock;

use chrono::{Duration, Local, LocalResult, NaiveDate, NaiveDateTime, TimeZone};
use regex::Regex;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

const DAY_LAST_MINUTE: i64 = 24 * 60 - 1; // 23:59

static RE_TIME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d{1,2}):(\d{2})$").expect("valid HH:MM regex"));

fn parse_hhmm(value: &str) -> Option<i64> {
    let mut parts = value.split(':');
    let hour = parts.next()?.parse::<i64>().ok()?;
    let minute = parts.next()?.parse::<i64>().ok()?;
    if parts.next().is_some() || !(0..=23).contains(&hour) || !(0..=59).contains(&minute) {
        return None;
    }
    Some(hour * 60 + minute)
}

fn format_minutes(minutes: i64) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// Normalize a comma-separated time list to sorted, unique `HH:MM` values.
///
/// Full-width comma/semicolon/colon are accepted. Invalid tokens are skipped,
/// matching `validate_times` in the Python version.
pub fn validate_times(raw: &str) -> Vec<String> {
    let normalized = raw.replace(['\u{FF0C}', '\u{FF1B}', ';'], ",");
    let mut result = Vec::new();
    for part in normalized.split(',') {
        let token = part.trim().replace('\u{FF1A}', ":");
        let Some(caps) = RE_TIME.captures(&token) else {
            continue;
        };
        let (Ok(hour), Ok(minute)) = (caps[1].parse::<u32>(), caps[2].parse::<u32>()) else {
            continue;
        };
        if hour <= 23 && minute <= 59 {
            result.push(format!("{:02}:{:02}", hour, minute));
        }
    }
    result.sort();
    result.dedup();
    result
}

/// Result of `compute_schedule`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleOutcome {
    pub slots: Vec<(String, String)>,
    /// Some times were shifted to keep same-day slots strictly increasing.
    pub adjusted: bool,
    /// A day had more chapters than 1,440 minutes; uniqueness cannot be kept.
    pub saturated: bool,
}

/// Compute `(date, time)` slots for `file_count` new chapters.
///
/// Mirrors the Python algorithm, including the per-day backward pass that
/// moves a midnight-clipped tail earlier without crossing days or changing
/// the number of chapters per day.
pub fn compute_schedule(
    file_count: usize,
    start_date: &str,
    pub_time: &str,
    per_day: usize,
) -> Result<ScheduleOutcome, String> {
    let per_day = per_day.max(1);
    let base = NaiveDate::parse_from_str(start_date, "%Y-%m-%d")
        .map_err(|err| format!("起始日期格式错误: {err}"))?;

    let mut times = validate_times(pub_time);
    if times.is_empty() {
        times.push("08:00".to_string());
    }

    let effective = per_day.max(times.len());
    if times.len() < effective {
        let n_times = times.len();
        let parsed_times: Vec<i64> = times
            .iter()
            .map(|t| parse_hhmm(t).expect("validated time"))
            .collect();
        let mut expanded = Vec::with_capacity(effective);
        for t_idx in 0..n_times {
            let count = effective / n_times + usize::from(t_idx < effective % n_times);
            let base_t = parsed_times[t_idx];
            let slot_cap = if t_idx + 1 < n_times {
                parsed_times[t_idx + 1] - 1
            } else {
                DAY_LAST_MINUTE
            };
            for j in 0..count {
                let mut next = base_t + j as i64;
                if next > slot_cap {
                    next = slot_cap;
                }
                expanded.push(format_minutes(next));
            }
        }
        times = expanded;
    }

    let mut schedule: Vec<(String, String)> = Vec::with_capacity(file_count);
    for i in 0..file_count {
        let day_offset = (i / effective) as i64;
        let day = base + Duration::days(day_offset);
        let slot = i % effective;
        schedule.push((day.format("%Y-%m-%d").to_string(), times[slot].clone()));
    }

    let mut fixed = Vec::with_capacity(schedule.len());
    let mut adjusted = false;
    let mut saturated = false;

    let mut i = 0usize;
    while i < schedule.len() {
        let date = schedule[i].0.clone();
        let mut j = i;
        while j < schedule.len() && schedule[j].0 == date {
            j += 1;
        }
        let ideals: Vec<i64> = schedule[i..j]
            .iter()
            .map(|(_, time)| parse_hhmm(time).expect("generated time"))
            .collect();
        let mut mins = ideals.clone();

        for k in 1..mins.len() {
            if mins[k] <= mins[k - 1] {
                mins[k] = mins[k - 1] + 1;
            }
        }

        if let Some(&last) = mins.last() {
            if last > DAY_LAST_MINUTE {
                let len = mins.len();
                mins[len - 1] = DAY_LAST_MINUTE;
                for k in (0..len - 1).rev() {
                    if mins[k] >= mins[k + 1] {
                        mins[k] = mins[k + 1] - 1;
                    }
                }
                if mins[0] < 0 {
                    saturated = true;
                    let mut current = 0i64;
                    for k in 0..len {
                        let value = ideals[k].max(current).min(DAY_LAST_MINUTE);
                        mins[k] = value;
                        current = value + 1;
                    }
                }
            }
        }

        if mins != ideals {
            adjusted = true;
        }
        for minute in mins {
            fixed.push((
                date.clone(),
                format_minutes(minute.clamp(0, DAY_LAST_MINUTE)),
            ));
        }
        i = j;
    }

    Ok(ScheduleOutcome {
        slots: fixed,
        adjusted,
        saturated,
    })
}

/// Platform chapter shape needed by the queue and conflict checks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformItem {
    #[serde(default)]
    pub pos: Option<i64>,
    #[serde(default)]
    pub index: Option<i64>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub display_status: Option<i32>,
    #[serde(default)]
    pub timer_time: i64,
    #[serde(default)]
    pub create_time: i64,
    #[serde(default, alias = "cantModifyReason")]
    pub cant_modify_reason: Option<String>,
    #[serde(default, rename = "chapterNum")]
    pub chapter_num: Option<i64>,
    #[serde(default, deserialize_with = "de_id")]
    pub item_id: String,
    #[serde(default, deserialize_with = "de_opt_id")]
    pub volume_id: Option<String>,
    #[serde(default)]
    pub volume_name: Option<String>,
}

pub(crate) fn de_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    struct IdVisitor;
    impl Visitor<'_> for IdVisitor {
        type Value = String;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a string, integer or null id")
        }
        fn visit_str<E: de::Error>(self, value: &str) -> Result<String, E> {
            Ok(value.to_string())
        }
        fn visit_string<E: de::Error>(self, value: String) -> Result<String, E> {
            Ok(value)
        }
        fn visit_i64<E: de::Error>(self, value: i64) -> Result<String, E> {
            Ok(value.to_string())
        }
        fn visit_u64<E: de::Error>(self, value: u64) -> Result<String, E> {
            Ok(value.to_string())
        }
        fn visit_none<E: de::Error>(self) -> Result<String, E> {
            Ok(String::new())
        }
        fn visit_unit<E: de::Error>(self) -> Result<String, E> {
            Ok(String::new())
        }
    }
    deserializer.deserialize_any(IdVisitor)
}

pub(crate) fn de_opt_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    struct OptIdVisitor;
    impl<'de> Visitor<'de> for OptIdVisitor {
        type Value = Option<String>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an optional string or integer id")
        }
        fn visit_str<E: de::Error>(self, value: &str) -> Result<Option<String>, E> {
            Ok(Some(value.to_string()))
        }
        fn visit_string<E: de::Error>(self, value: String) -> Result<Option<String>, E> {
            Ok(Some(value))
        }
        fn visit_i64<E: de::Error>(self, value: i64) -> Result<Option<String>, E> {
            Ok(Some(value.to_string()))
        }
        fn visit_u64<E: de::Error>(self, value: u64) -> Result<Option<String>, E> {
            Ok(Some(value.to_string()))
        }
        fn visit_none<E: de::Error>(self) -> Result<Option<String>, E> {
            Ok(None)
        }
        fn visit_unit<E: de::Error>(self) -> Result<Option<String>, E> {
            Ok(None)
        }
        fn visit_some<D2: Deserializer<'de>>(
            self,
            deserializer: D2,
        ) -> Result<Option<String>, D2::Error> {
            de_id(deserializer).map(Some)
        }
    }
    deserializer.deserialize_any(OptIdVisitor)
}

/// Published codes: `1` is public, `5` is a public chapter under edit review.
/// Unknown or missing codes are treated as unpublished, matching Python.
pub fn is_unpublished(display_status: Option<i32>) -> bool {
    !matches!(display_status, Some(1) | Some(5))
}

/// Position in the whole book, preferring `pos` and falling back to `index`.
pub fn item_position(item: &PlatformItem) -> i64 {
    item.pos.or(item.index).unwrap_or(0)
}

/// Slot occupied by this chapter; 0 means it does not occupy a future slot.
pub fn chapter_slot_time(item: &PlatformItem) -> i64 {
    if !is_unpublished(item.display_status) {
        return 0;
    }
    if item.timer_time > 0 {
        item.timer_time
    } else {
        0
    }
}

/// Publish timestamp used for ordering: schedule time if unpublished, actual
/// publish time otherwise.
pub fn chapter_publish_ts(item: &PlatformItem) -> i64 {
    if is_unpublished(item.display_status) {
        item.timer_time.max(0)
    } else {
        item.create_time.max(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueSlot {
    pub pos: i64,
    pub timer: i64,
    pub title: String,
    pub display_status: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvertedSlot {
    #[serde(flatten)]
    pub slot: QueueSlot,
    pub after_timer: i64,
    pub after_pos: Option<i64>,
    pub after_title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueState {
    pub slots: Vec<QueueSlot>,
    pub tail: Option<QueueSlot>,
    pub last: Option<QueueSlot>,
    pub tail_timer: Option<i64>,
    pub inverted: Vec<InvertedSlot>,
    pub clash: BTreeMap<i64, Vec<i64>>,
    pub unpublished: usize,
}

/// Compute occupied slots, queue tail, inversions and same-time collisions.
///
/// Every unpublished chapter with a positive `timer_time` occupies a slot,
/// regardless of whether its status is pending, reviewing or review-failed.
pub fn queue_state(items: &[PlatformItem]) -> QueueState {
    let mut slots = Vec::new();
    for item in items {
        let timer = chapter_slot_time(item);
        if timer == 0 {
            continue;
        }
        slots.push(QueueSlot {
            pos: item_position(item),
            timer,
            title: item.title.clone(),
            display_status: item.display_status,
        });
    }
    slots.sort_by_key(|slot| slot.pos);

    // Python's max() keeps the FIRST maximal element; use an explicit fold so
    // a tie in timer does not silently pick the later position.
    let mut tail: Option<QueueSlot> = None;
    for slot in &slots {
        if tail
            .as_ref()
            .map(|current| slot.timer > current.timer)
            .unwrap_or(true)
        {
            tail = Some(slot.clone());
        }
    }

    let mut inverted = Vec::new();
    let mut run_max = 0i64;
    let mut run_at: Option<QueueSlot> = None;
    for slot in &slots {
        if slot.timer < run_max {
            inverted.push(InvertedSlot {
                slot: slot.clone(),
                after_timer: run_max,
                after_pos: run_at.as_ref().map(|at| at.pos),
                after_title: run_at.as_ref().map(|at| at.title.clone()),
            });
        } else {
            run_max = slot.timer;
            run_at = Some(slot.clone());
        }
    }

    let mut by_timer: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for slot in &slots {
        by_timer.entry(slot.timer).or_default().push(slot.pos);
    }
    let clash = by_timer
        .into_iter()
        .filter(|(_, positions)| positions.len() > 1)
        .collect();

    let known_positions = slots.iter().all(|slot| slot.pos != 0);
    let last = if !slots.is_empty() && known_positions {
        slots.last().cloned()
    } else {
        None
    };
    let tail_timer = tail.as_ref().map(|slot| slot.timer);
    let unpublished = slots.len();

    QueueState {
        slots,
        tail,
        last,
        tail_timer,
        inverted,
        clash,
        unpublished,
    }
}

fn local_timestamp(naive: NaiveDateTime) -> Option<i64> {
    match Local.from_local_datetime(&naive) {
        LocalResult::Single(dt) => Some(dt.timestamp()),
        LocalResult::Ambiguous(dt, _) => Some(dt.timestamp()),
        LocalResult::None => None,
    }
}

/// Convert `YYYY-MM-DD` + `HH:MM` in the local timezone to Unix seconds.
/// Empty time means `00:00`; invalid input returns 0.
pub fn slot_timestamp(date_str: &str, time_str: &str) -> i64 {
    let time = if time_str.is_empty() {
        "00:00"
    } else {
        time_str
    };
    let raw = format!("{date_str} {time}");
    match NaiveDateTime::parse_from_str(&raw, "%Y-%m-%d %H:%M") {
        Ok(naive) => local_timestamp(naive).unwrap_or(0),
        Err(_) => 0,
    }
}

/// Format a Unix timestamp in local time as `YYYY-MM-DD HH:MM`.
pub fn format_ts(ts: i64) -> String {
    match Local.timestamp_opt(ts, 0).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        None => ts.to_string(),
    }
}

/// Parse a modification-date filter: `YYYY-MM-DD` or `YYYY-MM-DD HH:MM`.
/// A date-only value means local midnight; invalid input returns `None`.
pub fn parse_time_spec(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    if let Ok(dt) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M") {
        return local_timestamp(dt);
    }
    if let Ok(date) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return local_timestamp(date.and_hms_opt(0, 0, 0)?);
    }
    None
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

const LEAD_MINUTES: i64 = 10;

/// Schedule `n` chapters after the queue tail: fill the remaining slots on the
/// tail's local date first, then continue day by day.
///
/// The cut is `max(tail_dt, now + 10 minutes)`. Slots at or before the cut on
/// the start date are dropped; if the per-day midnight repair pulls any slot
/// back to/before the cut, fall back to the next full day. Keeping new slots
/// strictly after the tail is more important than filling half a day.
pub fn schedule_after(
    tail_dt: Option<NaiveDateTime>,
    n: usize,
    pub_time: &str,
    per_day: usize,
    now: Option<NaiveDateTime>,
) -> Vec<(String, String)> {
    let now = now.unwrap_or_else(|| Local::now().naive_local());
    let mut cut = now + Duration::minutes(LEAD_MINUTES);
    if let Some(tail) = tail_dt {
        if tail > cut {
            cut = tail;
        }
    }
    if n == 0 {
        return Vec::new();
    }

    let start = cut.format("%Y-%m-%d").to_string();
    let cut_hm = cut.format("%H:%M").to_string();
    let times = validate_times(pub_time);
    let times = if times.is_empty() {
        vec!["08:00".to_string()]
    } else {
        times
    };
    let effective = per_day.max(times.len());
    let day = compute_schedule(effective, &start, pub_time, per_day)
        .expect("valid start date")
        .slots;
    let k = day
        .iter()
        .filter(|(_, time)| time.as_str() <= cut_hm.as_str())
        .count();
    let mut schedule = compute_schedule(n + k, &start, pub_time, per_day)
        .expect("valid start date")
        .slots;
    schedule = schedule[k..].to_vec();

    if schedule
        .iter()
        .any(|(date, time)| date == &start && time.as_str() <= cut_hm.as_str())
    {
        let next = (cut + Duration::days(1)).format("%Y-%m-%d").to_string();
        schedule = compute_schedule(n, &next, pub_time, per_day)
            .expect("valid next date")
            .slots;
    }
    schedule
}

/// One chapter moved by `schedule_repair_plan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairPlanItem {
    pub pos: i64,
    pub title: String,
    pub date: String,
    pub time: String,
}

/// Build the "fix schedule" plan by moving the first inverted/clashing
/// position and the whole unpublished tail after it to free slots after the
/// current queue tail.
pub fn schedule_repair_plan(
    items: &[PlatformItem],
    pub_time: &str,
    per_day: usize,
    now: Option<NaiveDateTime>,
) -> (Vec<RepairPlanItem>, Vec<String>) {
    let state = queue_state(items);
    let Some(tail_timer) = state.tail_timer else {
        return (Vec::new(), Vec::new());
    };
    if state.inverted.is_empty() && state.clash.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let mut cut: Option<i64> = None;
    for inverted in &state.inverted {
        let pos = inverted.slot.pos;
        cut = Some(cut.map_or(pos, |current| current.min(pos)));
    }
    for positions in state.clash.values() {
        if let Some(&pos) = positions.iter().max() {
            cut = Some(cut.map_or(pos, |current| current.min(pos)));
        }
    }
    let Some(cut) = cut else {
        return (Vec::new(), Vec::new());
    };

    let mut moving: Vec<&PlatformItem> = items
        .iter()
        .filter(|item| is_unpublished(item.display_status) && item_position(item) >= cut)
        .collect();
    moving.sort_by_key(|item| item_position(item));
    if moving.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let Some(tail_dt) = Local
        .timestamp_opt(tail_timer, 0)
        .single()
        .map(|dt| dt.naive_local())
    else {
        return (Vec::new(), Vec::new());
    };

    let slots = schedule_after(Some(tail_dt), moving.len() + 30, pub_time, per_day, now);
    let used: HashSet<i64> = items
        .iter()
        .map(chapter_publish_ts)
        .filter(|ts| *ts != 0)
        .collect();
    let free: Vec<(String, String)> = slots
        .into_iter()
        .filter(|(date, time)| !used.contains(&slot_timestamp(date, time)))
        .take(moving.len())
        .collect();
    if free.len() < moving.len() {
        return (Vec::new(), Vec::new());
    }

    let plan: Vec<RepairPlanItem> = moving
        .iter()
        .zip(free.iter())
        .map(|(item, (date, time))| RepairPlanItem {
            pos: item_position(item),
            title: item.title.clone(),
            date: date.clone(),
            time: time.clone(),
        })
        .collect();

    let first = &plan[0];
    let last = &plan[plan.len() - 1];
    let mut lines = vec![
        format!(
            "把位置 {cut}~{} 的 {} 章挪到队尾之后：",
            last.pos,
            plan.len()
        ),
        format!(
            "   队尾 {} → 新排期 {} {} ~ {} {}",
            tail_dt.format("%Y-%m-%d %H:%M"),
            first.date,
            first.time,
            last.date,
            last.time
        ),
    ];
    for item in plan.iter().take(8) {
        lines.push(format!(
            "   位置{}「{}」→ {} {}",
            item.pos,
            truncate_chars(&item.title, 20),
            item.date,
            item.time
        ));
    }
    if plan.len() > 8 {
        lines.push(format!("   … 共 {} 章", plan.len()));
    }
    (plan, lines)
}

#[derive(Debug, Clone)]
struct ConflictRow {
    pos: i64,
    ts: i64,
    title: String,
    changed: bool,
}

/// Check whether a proposed schedule change would make publish time order
/// disagree with directory position, or collide with another chapter.
///
/// Only rows touched by this change are reported. `new_slots` are appended
/// after the current last position, as the platform always appends new
/// chapters to the end of the book.
///
/// Note: the Rust port fixes a latent Python bug where the suffix-minimum
/// array was initialized to 0, making the "later than a following chapter"
/// check unreachable for positive timestamps. This version reports both
/// directions and has a regression test for it.
pub fn schedule_order_conflicts(
    items: &[PlatformItem],
    changes: &HashMap<i64, i64>,
    new_slots: &[(String, String)],
    tail_dt: Option<i64>,
) -> Vec<String> {
    let mut rows: Vec<ConflictRow> = Vec::new();
    for item in items {
        let pos = item_position(item);
        let ts = match changes.get(&pos) {
            Some(&value) => value,
            None => chapter_publish_ts(item),
        };
        if ts != 0 {
            rows.push(ConflictRow {
                pos,
                ts,
                title: item.title.clone(),
                changed: changes.contains_key(&pos),
            });
        }
    }

    if let Some(tail) = tail_dt {
        if rows.is_empty() && tail != 0 {
            rows.push(ConflictRow {
                pos: 0,
                ts: tail,
                title: "平台队列末尾".to_string(),
                changed: false,
            });
        }
    }

    if !new_slots.is_empty() {
        let max_pos = rows.iter().map(|row| row.pos).max().unwrap_or(0);
        for (index, (date, time)) in new_slots.iter().enumerate() {
            let ts = slot_timestamp(date, time);
            if ts != 0 {
                rows.push(ConflictRow {
                    pos: max_pos + 1 + index as i64,
                    ts,
                    title: format!("新排的第{}章", index + 1),
                    changed: true,
                });
            }
        }
    }

    if rows.is_empty() {
        return Vec::new();
    }
    rows.sort_by_key(|row| row.pos);

    let n = rows.len();
    let mut pre_max = vec![0i64; n + 1];
    for i in 0..n {
        pre_max[i + 1] = pre_max[i].max(rows[i].ts);
    }
    let mut suf_min = vec![i64::MAX; n + 1];
    for i in (0..n).rev() {
        suf_min[i] = suf_min[i + 1].min(rows[i].ts);
    }

    let mut by_ts: HashMap<i64, Vec<usize>> = HashMap::new();
    for (index, row) in rows.iter().enumerate() {
        by_ts.entry(row.ts).or_default().push(index);
    }

    let mut out = Vec::new();
    for i in 0..n {
        if !rows[i].changed {
            continue;
        }
        let row = &rows[i];
        let pos = row.pos;
        let ts = row.ts;
        let title = truncate_chars(&row.title, 20);
        let lo = pre_max[i];
        let hi = suf_min[i + 1];

        if lo != 0 && ts < lo {
            let worst = rows[..i].iter().fold(&rows[0], |best, candidate| {
                if candidate.ts > best.ts {
                    candidate
                } else {
                    best
                }
            });
            out.push(format!(
                "位置{}「{}」排在 {}，比它前面的位置{}（{}）更早 —— 读者会先看到它",
                pos,
                title,
                format_ts(ts),
                worst.pos,
                format_ts(worst.ts)
            ));
        }

        if hi != i64::MAX && ts > hi {
            let soonest = rows[i + 1..].iter().fold(&rows[i + 1], |best, candidate| {
                if candidate.ts < best.ts {
                    candidate
                } else {
                    best
                }
            });
            out.push(format!(
                "位置{}「{}」排在 {}，比它后面的位置{}（{}）更晚 —— 读者会先看到后面那章",
                pos,
                title,
                format_ts(ts),
                soonest.pos,
                format_ts(soonest.ts)
            ));
        }

        if let Some(same_indices) = by_ts.get(&ts) {
            let same: Vec<i64> = same_indices
                .iter()
                .map(|&index| rows[index].pos)
                .filter(|&other| other != pos)
                .collect();
            if !same.is_empty() {
                let positions = same
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>()
                    .join("、");
                out.push(format!(
                    "位置{}「{}」的时刻 {} 与位置{} 撞了 —— 平台只能挑一个先发",
                    pos,
                    title,
                    format_ts(ts),
                    positions
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(pos: i64, title: &str, timer: i64, status: Option<i32>) -> PlatformItem {
        PlatformItem {
            pos: Some(pos),
            index: Some(pos),
            title: title.to_string(),
            display_status: status,
            timer_time: timer,
            create_time: 0,
            ..Default::default()
        }
    }

    fn scheduled_item(
        pos: i64,
        title: &str,
        date: &str,
        time: &str,
        status: Option<i32>,
    ) -> PlatformItem {
        item(pos, title, slot_timestamp(date, time), status)
    }

    #[test]
    fn validate_times_accepts_mixed_separators_and_skips_invalid_tokens() {
        assert_eq!(
            validate_times("20:00，08:00; 08:00、12:30"),
            vec!["08:00", "20:00"]
        );
        assert_eq!(validate_times("25:00, 12:60, 7:5, 07:05"), vec!["07:05"]);
        assert_eq!(validate_times("08：30, 08:30"), vec!["08:30"]);
        assert!(validate_times("").is_empty());
    }

    #[test]
    fn compute_schedule_matches_python_cases() {
        let outcome =
            compute_schedule(5, "2026-09-01", "08:00,12:00,20:00", 2).expect("valid schedule");
        assert_eq!(
            outcome.slots,
            vec![
                ("2026-09-01".to_string(), "08:00".to_string()),
                ("2026-09-01".to_string(), "12:00".to_string()),
                ("2026-09-01".to_string(), "20:00".to_string()),
                ("2026-09-02".to_string(), "08:00".to_string()),
                ("2026-09-02".to_string(), "12:00".to_string()),
            ]
        );
        assert!(!outcome.adjusted);
        assert!(!outcome.saturated);
    }

    #[test]
    fn compute_schedule_expands_times_and_shifts_midnight_tail() {
        let outcome =
            compute_schedule(6, "2026-09-01", "07:00,12:00,20:00", 6).expect("valid schedule");
        assert_eq!(
            outcome.slots,
            vec![
                ("2026-09-01".to_string(), "07:00".to_string()),
                ("2026-09-01".to_string(), "07:01".to_string()),
                ("2026-09-01".to_string(), "12:00".to_string()),
                ("2026-09-01".to_string(), "12:01".to_string()),
                ("2026-09-01".to_string(), "20:00".to_string()),
                ("2026-09-01".to_string(), "20:01".to_string()),
            ]
        );

        let late = compute_schedule(3, "2026-09-01", "23:58", 3).expect("valid schedule");
        assert_eq!(
            late.slots,
            vec![
                ("2026-09-01".to_string(), "23:57".to_string()),
                ("2026-09-01".to_string(), "23:58".to_string()),
                ("2026-09-01".to_string(), "23:59".to_string()),
            ]
        );
        assert!(late.adjusted);

        let day_rollover = compute_schedule(4, "2026-09-01", "23:58", 3).expect("valid schedule");
        assert_eq!(
            day_rollover.slots[3],
            ("2026-09-02".to_string(), "23:58".to_string())
        );
    }

    #[test]
    fn compute_schedule_handles_empty_and_invalid_time_list() {
        let empty = compute_schedule(0, "2026-09-01", "08:00", 2).expect("empty schedule");
        assert!(empty.slots.is_empty());

        let fallback =
            compute_schedule(2, "2026-09-01", "not-a-time", 2).expect("fallback to 08:00");
        assert_eq!(
            fallback.slots,
            vec![
                ("2026-09-01".to_string(), "08:00".to_string()),
                ("2026-09-01".to_string(), "08:01".to_string()),
            ]
        );
    }

    #[test]
    fn queue_state_tracks_tail_last_inversion_and_clash() {
        let items = vec![
            item(1, "A", 100, Some(10)),
            item(2, "B", 50, Some(4)),
            item(3, "C", 100, Some(10)),
            PlatformItem {
                pos: Some(4),
                index: Some(4),
                title: "D".to_string(),
                display_status: Some(1),
                timer_time: 999,
                create_time: 20,
                ..Default::default()
            },
        ];
        let state = queue_state(&items);
        assert_eq!(state.unpublished, 3);
        assert_eq!(state.tail.as_ref().map(|s| s.pos), Some(1));
        assert_eq!(state.last.as_ref().map(|s| s.pos), Some(3));
        assert_eq!(state.tail_timer, Some(100));
        assert_eq!(state.inverted.len(), 1);
        assert_eq!(state.inverted[0].slot.pos, 2);
        assert_eq!(state.inverted[0].after_pos, Some(1));
        assert_eq!(state.clash.get(&100), Some(&vec![1, 3]));
    }

    #[test]
    fn conflicts_report_earlier_later_and_collision() {
        let mut items = vec![
            scheduled_item(1, "A", "2026-09-01", "08:00", Some(10)),
            scheduled_item(2, "B", "2026-09-01", "09:00", Some(10)),
            scheduled_item(3, "C", "2026-09-01", "10:00", Some(10)),
        ];

        let earlier = HashMap::from([(2, slot_timestamp("2026-09-01", "07:00"))]);
        let conf = schedule_order_conflicts(&items, &earlier, &[], None);
        assert!(conf.iter().any(|line| line.contains("更早")), "{conf:?}");

        let later = HashMap::from([(2, slot_timestamp("2026-09-01", "11:00"))]);
        let conf = schedule_order_conflicts(&items, &later, &[], None);
        assert!(conf.iter().any(|line| line.contains("更晚")), "{conf:?}");

        let collision = HashMap::from([(2, slot_timestamp("2026-09-01", "08:00"))]);
        let conf = schedule_order_conflicts(&items, &collision, &[], None);
        assert!(conf.iter().any(|line| line.contains("撞了")), "{conf:?}");

        // Only changed rows are reported: a pre-existing inversion elsewhere
        // must not make an unrelated edit look unsafe.
        items[1].timer_time = slot_timestamp("2026-09-01", "07:30");
        let unrelated = HashMap::from([(3, slot_timestamp("2026-09-01", "10:30"))]);
        let conf = schedule_order_conflicts(&items, &unrelated, &[], None);
        assert!(conf.iter().all(|line| line.contains("位置3")), "{conf:?}");
    }

    #[test]
    fn new_slots_before_tail_are_rejected_and_after_tail_are_clean() {
        let items = vec![
            scheduled_item(1, "A", "2026-09-01", "08:00", Some(10)),
            scheduled_item(2, "B", "2026-09-02", "08:00", Some(10)),
        ];
        let bad = vec![("2026-09-01".to_string(), "12:00".to_string())];
        let conf = schedule_order_conflicts(&items, &HashMap::new(), &bad, None);
        assert!(conf.iter().any(|line| line.contains("更早")), "{conf:?}");

        let ok = vec![("2026-09-02".to_string(), "12:00".to_string())];
        let conf = schedule_order_conflicts(&items, &HashMap::new(), &ok, None);
        assert!(conf.is_empty(), "{conf:?}");
    }

    #[test]
    fn time_spec_accepts_date_or_date_time_and_rejects_junk() {
        assert_eq!(
            parse_time_spec("2026-09-01"),
            Some(slot_timestamp("2026-09-01", "00:00"))
        );
        assert_eq!(
            parse_time_spec(" 2026-09-01 08:30 "),
            Some(slot_timestamp("2026-09-01", "08:30"))
        );
        // Python's strptime accepts single-digit hour/minute fields; keep the
        // same leniency instead of rejecting a date the old UI accepted.
        assert_eq!(
            parse_time_spec("2026-09-01 8:5"),
            Some(slot_timestamp("2026-09-01", "08:05"))
        );
        assert_eq!(parse_time_spec("not-a-date"), None);
        assert_eq!(parse_time_spec(""), None);
    }

    #[test]
    fn schedule_after_fills_remaining_slots_and_stays_strictly_after_tail() {
        let now =
            NaiveDateTime::parse_from_str("2026-09-01 07:05", "%Y-%m-%d %H:%M").expect("valid now");
        let tail = NaiveDateTime::parse_from_str("2026-09-01 08:00", "%Y-%m-%d %H:%M")
            .expect("valid tail");
        let slots = schedule_after(Some(tail), 2, "08:00,12:00", 2, Some(now));
        assert_eq!(
            slots,
            vec![
                ("2026-09-01".to_string(), "12:00".to_string()),
                ("2026-09-02".to_string(), "08:00".to_string()),
            ]
        );
        assert!(slots
            .iter()
            .all(|(date, time)| format!("{date} {time}").as_str() > "2026-09-01 08:00"));
    }

    #[test]
    fn repair_plan_moves_the_inverted_tail_after_the_queue_tail() {
        let now =
            NaiveDateTime::parse_from_str("2026-09-01 10:00", "%Y-%m-%d %H:%M").expect("valid now");
        let items = vec![
            scheduled_item(1, "第1章", "2026-09-02", "08:00", Some(10)),
            scheduled_item(2, "第2章", "2026-09-01", "08:00", Some(10)),
            scheduled_item(3, "第3章", "2026-09-01", "09:00", Some(10)),
        ];
        let (plan, lines) = schedule_repair_plan(&items, "08:00,12:00", 2, Some(now));
        assert_eq!(
            plan,
            vec![
                RepairPlanItem {
                    pos: 2,
                    title: "第2章".to_string(),
                    date: "2026-09-02".to_string(),
                    time: "12:00".to_string(),
                },
                RepairPlanItem {
                    pos: 3,
                    title: "第3章".to_string(),
                    date: "2026-09-03".to_string(),
                    time: "08:00".to_string(),
                },
            ]
        );
        assert!(lines[0].contains("位置 2~3 的 2 章"));
        assert!(lines[1].contains("队尾 2026-09-02 08:00"));
    }

    #[test]
    fn repair_plan_is_empty_for_a_clean_queue() {
        let items = vec![
            scheduled_item(1, "第1章", "2026-09-01", "08:00", Some(10)),
            scheduled_item(2, "第2章", "2026-09-01", "09:00", Some(10)),
        ];
        let (plan, lines) = schedule_repair_plan(&items, "08:00,12:00", 2, None);
        assert!(plan.is_empty());
        assert!(lines.is_empty());
    }
}
