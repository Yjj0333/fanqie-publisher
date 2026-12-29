//! Pure remap planning: which positions need chapter i written into them, and
//! in what order writes can run without creating a duplicate chapter number.
//!
//! The platform enforces chapter-number uniqueness and new chapters can only
//! be appended. A remap is therefore a permutation. Chains are ordered with a
//! dependency graph; a closed cycle needs a real, unpublished buffer chapter
//! with body text (not a synthetic "adjusting" placeholder).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use chrono::Local;
use serde::{Deserialize, Serialize};

use crate::audit::{
    DISPLAY_PENDING, DISPLAY_PUBLISHED, DISPLAY_REVIEWING, DISPLAY_REVIEWING_PUBLISHED,
    DISPLAY_REVIEW_FAILED,
};
use crate::chapter::chapter_title_num;
use crate::schedule::{item_position, PlatformItem};

pub const SAFETY_MINUTES: i64 = 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemapEntry {
    /// Whole-book position; this is the chapter number that should occupy it.
    pub index: i64,
    pub item_id: String,
    pub now_title: String,
    pub want_num: i64,
    pub timer: i64,
    pub published: bool,
    pub review_failed: bool,
    pub needs_review: bool,
    /// Original platform index (volume-local for multi-volume books).
    pub raw_index: i64,
    pub volume_id: Option<String>,
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn status_text(status: Option<i32>) -> String {
    status
        .map(|value| value.to_string())
        .unwrap_or_else(|| "None".to_string())
}

/// Compute the remap plan and skipped reasons.
///
/// Published chapters are skipped unless `include_published` is true. A
/// published chapter changed too recently (within `safety_minutes`) is left
/// for the next run. A rejected chapter with no `cant_modify_reason` is
/// editable. Chapters within `safety_minutes` of their scheduled publish time
/// are left alone.
pub fn compute_remap(
    items: &[PlatformItem],
    now_ts: Option<i64>,
    safety_minutes: i64,
    include_published: bool,
) -> (Vec<RemapEntry>, Vec<(i64, String)>) {
    let now_ts = now_ts.unwrap_or_else(|| Local::now().timestamp());
    let cutoff = now_ts + safety_minutes * 60;
    let mut plan = Vec::new();
    let mut skipped = Vec::new();

    let mut sorted: Vec<&PlatformItem> = items.iter().collect();
    sorted.sort_by_key(|item| item_position(item));

    for item in sorted {
        let position = item_position(item);
        let status = item.display_status;
        let reason = item.cant_modify_reason.as_deref().unwrap_or("").trim();

        if status == Some(DISPLAY_PUBLISHED) {
            if !include_published {
                continue;
            }
            let created = item.create_time;
            if created != 0 && created >= now_ts - safety_minutes * 60 {
                skipped.push((
                    position,
                    format!("发布不足 {safety_minutes} 分钟，平台可能仍在收尾"),
                ));
                continue;
            }
        } else if status == Some(DISPLAY_REVIEW_FAILED) && reason.is_empty() {
            // Review-failed with no blocking reason: the editor is available.
        } else if status != Some(DISPLAY_PENDING) {
            let why = if !reason.is_empty() {
                reason.to_string()
            } else {
                match status {
                    Some(DISPLAY_REVIEWING) => "审核中，等审完再改".to_string(),
                    Some(DISPLAY_REVIEWING_PUBLISHED) => {
                        "已发布章的修改审核中，等审完再改".to_string()
                    }
                    Some(DISPLAY_REVIEW_FAILED) => {
                        "审核不通过（平台给了不可修改的理由）".to_string()
                    }
                    other => format!("状态 {} 非待发布", status_text(other)),
                }
            };
            skipped.push((position, why));
            continue;
        }

        let Some(number) = chapter_title_num(&item.title) else {
            skipped.push((
                position,
                format!(
                    "标题无章节号（{}），不参与主线编号",
                    truncate_chars(&item.title, 16)
                ),
            ));
            continue;
        };
        if number == position {
            continue;
        }
        if !reason.is_empty() {
            skipped.push((position, reason.to_string()));
            continue;
        }

        let needs_review = matches!(
            status,
            Some(DISPLAY_PUBLISHED) | Some(DISPLAY_REVIEW_FAILED)
        );
        let timer = if needs_review {
            0
        } else {
            item.timer_time.max(0)
        };
        if timer != 0 && timer <= cutoff {
            skipped.push((position, format!("{safety_minutes}分钟内就要发布，不动")));
            continue;
        }

        plan.push(RemapEntry {
            index: position,
            item_id: item.item_id.clone(),
            now_title: item.title.clone(),
            want_num: position,
            timer,
            published: status == Some(DISPLAY_PUBLISHED),
            review_failed: status == Some(DISPLAY_REVIEW_FAILED),
            needs_review,
            raw_index: item.index.unwrap_or(0),
            volume_id: item.volume_id.clone(),
        });
    }

    (plan, skipped)
}

/// Chapter number -> all whole-book positions currently holding it (ascending).
///
/// Must be computed from all items, including positions outside the selected
/// remap range: a chapter held outside the range cannot be freed by this run.
pub fn build_chapter_holders(items: &[PlatformItem]) -> BTreeMap<i64, Vec<i64>> {
    let mut sorted: Vec<&PlatformItem> = items.iter().collect();
    sorted.sort_by_key(|item| item_position(item));
    let mut holders: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for item in sorted {
        if let Some(number) = chapter_title_num(&item.title) {
            holders.entry(number).or_default().push(item_position(item));
        }
    }
    holders
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteStep {
    pub entry: RemapEntry,
    pub placeholder: bool,
    pub buffer_num: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WritePlan {
    pub steps: Vec<WriteStep>,
    pub dropped: Vec<RemapEntry>,
    pub cycles: Vec<Vec<i64>>,
}

fn order_key(
    node: i64,
    by_position: &BTreeMap<i64, RemapEntry>,
    events: &BTreeMap<i64, (RemapEntry, i64)>,
) -> (u8, i64) {
    if node < 0 {
        let (entry, _) = events.get(&node).expect("event node exists");
        (1, entry.index)
    } else {
        (0, by_position.get(&node).expect("normal node exists").index)
    }
}

fn topo_sort(
    nodes: &BTreeSet<i64>,
    deps: &BTreeMap<i64, BTreeSet<i64>>,
    by_position: &BTreeMap<i64, RemapEntry>,
    events: &BTreeMap<i64, (RemapEntry, i64)>,
) -> (Vec<i64>, BTreeSet<i64>) {
    let mut indegree: BTreeMap<i64, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
    for &node in nodes {
        let node_deps = deps.get(&node).cloned().unwrap_or_default();
        indegree.insert(node, node_deps.len());
        for dep in node_deps {
            dependents.entry(dep).or_default().insert(node);
        }
    }

    let mut ready: Vec<i64> = nodes
        .iter()
        .copied()
        .filter(|node| indegree.get(node).copied().unwrap_or(0) == 0)
        .collect();
    let mut order = Vec::new();

    while !ready.is_empty() {
        ready.sort_by_key(|&node| order_key(node, by_position, events));
        let node = ready.remove(0);
        order.push(node);
        if let Some(next_nodes) = dependents.get(&node) {
            for &next in next_nodes {
                if let Some(deg) = indegree.get_mut(&next) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.push(next);
                    }
                }
            }
        }
    }

    let ordered: BTreeSet<i64> = order.iter().copied().collect();
    let left: BTreeSet<i64> = nodes.difference(&ordered).copied().collect();
    (order, left)
}

/// Extract one cycle from the nodes that could not be topologically sorted.
fn one_cycle(left: &BTreeSet<i64>, deps: &BTreeMap<i64, BTreeSet<i64>>) -> Vec<i64> {
    let Some(&start) = left.iter().next() else {
        return Vec::new();
    };
    let mut path = Vec::new();
    let mut seen: BTreeMap<i64, usize> = BTreeMap::new();
    let mut current = start;

    while !seen.contains_key(&current) {
        seen.insert(current, path.len());
        path.push(current);
        let next = deps
            .get(&current)
            .into_iter()
            .flatten()
            .copied()
            .filter(|dep| left.contains(dep))
            .min();
        let Some(next) = next else {
            return Vec::new();
        };
        current = next;
    }
    let start_index = seen[&current];
    path[start_index..].to_vec()
}

/// Resolve write order for a remap plan.
///
/// `buffer_nums` are real chapter numbers with unpublished body text, one per
/// closed cycle. A buffer breaks the cycle at its smallest position; the
/// placeholder write is scheduled as a negative event node and sorts after
/// ordinary nodes. Cycles without a buffer are skipped as a whole, along with
/// any chain that depends on a dropped position.
pub fn resolve_write_plan(
    entries: &[RemapEntry],
    holders: &BTreeMap<i64, Vec<i64>>,
    buffer_nums: &[i64],
) -> Result<WritePlan, String> {
    let mut by_position: BTreeMap<i64, RemapEntry> = BTreeMap::new();
    for entry in entries {
        by_position.insert(entry.index, entry.clone());
    }

    let mut live: BTreeSet<i64> = by_position.keys().copied().collect();
    let mut dropped: Vec<RemapEntry> = Vec::new();
    let mut changed = true;
    while changed {
        changed = false;
        let positions: Vec<i64> = live.iter().copied().collect();
        for position in positions {
            if !live.contains(&position) {
                continue;
            }
            let want = by_position[&position].want_num;
            let blocker = holders
                .get(&want)
                .into_iter()
                .flatten()
                .any(|holder| !live.contains(holder));
            if blocker {
                live.remove(&position);
                dropped.push(by_position[&position].clone());
                changed = true;
            }
        }
    }
    dropped.sort_by_key(|entry| entry.index);
    if live.is_empty() {
        return Ok(WritePlan {
            steps: Vec::new(),
            dropped,
            cycles: Vec::new(),
        });
    }

    let mut deps: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
    for &position in &live {
        let want = by_position[&position].want_num;
        let node_deps: BTreeSet<i64> = holders
            .get(&want)
            .into_iter()
            .flatten()
            .copied()
            .filter(|holder| live.contains(holder))
            .collect();
        deps.insert(position, node_deps);
    }

    let mut events: BTreeMap<i64, (RemapEntry, i64)> = BTreeMap::new();
    let mut cycles: Vec<Vec<i64>> = Vec::new();
    let mut buffers: VecDeque<i64> = buffer_nums.iter().copied().collect();

    while !deps.is_empty() {
        let nodes: BTreeSet<i64> = deps.keys().copied().collect();
        let (_order, left) = topo_sort(&nodes, &deps, &by_position, &events);
        if left.is_empty() {
            break;
        }

        let cycle = one_cycle(&left, &deps);
        if cycle.is_empty() {
            let sample: Vec<i64> = left.iter().take(10).copied().collect();
            return Err(format!("依赖图有环却找不到环: {sample:?}"));
        }

        if let Some(buffer_num) = buffers.pop_front() {
            let breakpoint = *cycle.iter().min().expect("cycle non-empty");
            let event = -(events.len() as i64 + 1);
            events.insert(event, (by_position[&breakpoint].clone(), buffer_num));

            let keys: Vec<i64> = deps.keys().copied().collect();
            for key in keys {
                if let Some(node_deps) = deps.get_mut(&key) {
                    if node_deps.remove(&breakpoint) {
                        node_deps.insert(event);
                    }
                }
            }
            deps.get_mut(&breakpoint)
                .expect("breakpoint in live graph")
                .insert(event);
            deps.insert(event, BTreeSet::new());
            continue;
        }

        let mut cycle_sorted = cycle.clone();
        cycle_sorted.sort_unstable();
        cycles.push(cycle_sorted);
        let mut drop: BTreeSet<i64> = cycle.iter().copied().collect();

        let mut changed = true;
        while changed {
            changed = false;
            let keys: Vec<i64> = deps.keys().copied().collect();
            for position in keys {
                if drop.contains(&position) {
                    continue;
                }
                let want = by_position[&position].want_num;
                let blocked = holders
                    .get(&want)
                    .into_iter()
                    .flatten()
                    .any(|holder| drop.contains(holder));
                if blocked {
                    drop.insert(position);
                    changed = true;
                }
            }
        }

        for &position in &drop {
            deps.remove(&position);
            live.remove(&position);
            if !cycle.contains(&position) {
                dropped.push(by_position[&position].clone());
            }
        }
        for node_deps in deps.values_mut() {
            node_deps.retain(|dep| !drop.contains(dep));
        }
    }

    let nodes: BTreeSet<i64> = deps.keys().copied().collect();
    let (order, left) = topo_sort(&nodes, &deps, &by_position, &events);
    if !left.is_empty() {
        let sample: Vec<i64> = left.iter().take(10).copied().collect();
        return Err(format!("排序后仍有未处理位置: {sample:?}"));
    }

    dropped.sort_by_key(|entry| entry.index);
    let steps = order
        .into_iter()
        .map(|node| {
            if node < 0 {
                let (entry, buffer_num) = events.get(&node).expect("event node exists");
                WriteStep {
                    entry: entry.clone(),
                    placeholder: true,
                    buffer_num: Some(*buffer_num),
                }
            } else {
                WriteStep {
                    entry: by_position[&node].clone(),
                    placeholder: false,
                    buffer_num: None,
                }
            }
        })
        .collect();

    Ok(WritePlan {
        steps,
        dropped,
        cycles,
    })
}

/// Published chapters whose edit is still under review and whose position is
/// itself wrong. They block the whole range until review finishes.
pub fn reviewing_in_scope(items: &[PlatformItem], lo: i64, hi: i64) -> Vec<(i64, String, String)> {
    let mut out = Vec::new();
    for item in items {
        if item.display_status != Some(DISPLAY_REVIEWING_PUBLISHED) {
            continue;
        }
        let position = item_position(item);
        if !(lo..=hi).contains(&position) {
            continue;
        }
        let Some(number) = chapter_title_num(&item.title) else {
            continue;
        };
        if number == position {
            continue;
        }
        out.push((
            position,
            item.title.clone(),
            item.cant_modify_reason.clone().unwrap_or_default(),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule;
    use crate::schedule::slot_timestamp;

    fn item(
        pos: i64,
        title: &str,
        status: Option<i32>,
        timer_time: i64,
        create_time: i64,
        reason: Option<&str>,
    ) -> PlatformItem {
        PlatformItem {
            pos: Some(pos),
            index: Some(pos),
            title: title.to_string(),
            display_status: status,
            timer_time,
            create_time,
            cant_modify_reason: reason.map(str::to_string),
            item_id: format!("id-{pos}"),
            volume_id: Some("vol-1".to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn plan_marks_misplaced_pending_and_respects_time_cutoff() {
        let now = 10_000i64;
        let items = vec![
            item(
                1,
                "第2章 当前内容",
                Some(DISPLAY_PENDING),
                now + 2 * 3600,
                0,
                None,
            ),
            item(
                2,
                "第1章 当前内容",
                Some(DISPLAY_PENDING),
                now + 30 * 60,
                0,
                None,
            ),
            item(
                3,
                "第3章 正确",
                Some(DISPLAY_PENDING),
                now + 2 * 3600,
                0,
                None,
            ),
            item(4, "第5章 驳回可改", Some(DISPLAY_REVIEW_FAILED), 0, 0, None),
            item(5, "第6章 审核中", Some(DISPLAY_REVIEWING), 0, 0, None),
            item(6, "番外", Some(DISPLAY_PENDING), now + 2 * 3600, 0, None),
        ];
        let (plan, skipped) = compute_remap(&items, Some(now), SAFETY_MINUTES, false);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].index, 1);
        assert_eq!(plan[0].want_num, 1);
        assert_eq!(plan[0].timer, now + 2 * 3600);
        assert_eq!(plan[1].index, 4);
        assert!(plan[1].review_failed);
        assert!(plan[1].needs_review);
        assert_eq!(plan[1].timer, 0);
        assert!(skipped
            .iter()
            .any(|(pos, why)| *pos == 2 && why.contains("分钟内就要发布")));
        assert!(skipped
            .iter()
            .any(|(pos, why)| *pos == 5 && why.contains("审核中")));
        assert!(skipped
            .iter()
            .any(|(pos, why)| *pos == 6 && why.contains("标题无章节号")));
    }

    #[test]
    fn published_changes_are_opt_in_and_recent_publish_is_skipped() {
        let now = 10_000i64;
        let items = vec![
            item(1, "第2章 已发", Some(DISPLAY_PUBLISHED), 0, now - 60, None),
            item(
                2,
                "第1章 已发",
                Some(DISPLAY_PUBLISHED),
                0,
                now - 7200,
                None,
            ),
        ];
        let (plan, skipped) = compute_remap(&items, Some(now), SAFETY_MINUTES, false);
        assert!(plan.is_empty());
        assert!(skipped.is_empty());

        let (plan, skipped) = compute_remap(&items, Some(now), SAFETY_MINUTES, true);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].index, 2);
        assert!(plan[0].published);
        assert!(plan[0].needs_review);
        assert!(skipped
            .iter()
            .any(|(pos, why)| *pos == 1 && why.contains("发布不足")));
    }

    #[test]
    fn holders_collect_every_position_for_duplicate_chapter_numbers() {
        let items = vec![
            item(3, "第2章 A", Some(DISPLAY_PENDING), 0, 0, None),
            item(1, "第2章 B", Some(DISPLAY_PENDING), 0, 0, None),
            item(2, "第2章 C", Some(DISPLAY_PENDING), 0, 0, None),
            item(4, "番外", Some(DISPLAY_PENDING), 0, 0, None),
        ];
        let holders = build_chapter_holders(&items);
        assert_eq!(holders.get(&2), Some(&vec![1, 2, 3]));
        assert!(!holders.contains_key(&4));
    }

    #[test]
    fn write_plan_orders_a_chain_and_drops_unfreenable_positions() {
        // position 1 holds chapter 2; position 2 holds chapter 1.
        // Swap chain is a cycle without a buffer, so both are dropped.
        let entries = vec![entry(1, 1, "第2章", "id-1"), entry(2, 2, "第1章", "id-2")];
        let holders = BTreeMap::from([(1, vec![2]), (2, vec![1])]);
        let plan = resolve_write_plan(&entries, &holders, &[]).expect("plan");
        assert!(plan.steps.is_empty());
        assert_eq!(plan.cycles, vec![vec![1, 2]]);
        // Cycle members are reported in `cycles`; `dropped` only gets chains
        // that depend on a dropped cycle and were not themselves in the cycle.
        assert!(plan.dropped.is_empty());

        // With one real buffer the cycle is broken.
        let plan = resolve_write_plan(&entries, &holders, &[99]).expect("plan");
        assert_eq!(plan.steps.len(), 3);
        assert!(plan.steps[0].placeholder);
        assert_eq!(plan.steps[0].buffer_num, Some(99));
        assert_eq!(plan.steps[0].entry.index, 1);
        assert!(!plan.steps[1].placeholder);
        assert!(!plan.steps[2].placeholder);
    }

    fn entry(index: i64, want_num: i64, title: &str, item_id: &str) -> RemapEntry {
        RemapEntry {
            index,
            item_id: item_id.to_string(),
            now_title: title.to_string(),
            want_num,
            timer: 0,
            published: false,
            review_failed: false,
            needs_review: false,
            raw_index: index,
            volume_id: None,
        }
    }

    #[test]
    fn reviewing_in_scope_only_reports_wrong_positions_in_range() {
        let items = vec![
            item(
                3,
                "第4章 审核",
                Some(DISPLAY_REVIEWING_PUBLISHED),
                0,
                0,
                Some("审核中"),
            ),
            item(
                4,
                "第5章 审核",
                Some(DISPLAY_REVIEWING_PUBLISHED),
                0,
                0,
                Some("审核中"),
            ),
            item(5, "第1章 待发", Some(DISPLAY_PENDING), 999, 0, None),
        ];
        let hits = reviewing_in_scope(&items, 0, 3);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, 3);
    }

    #[test]
    fn parsed_pending_timer_uses_slot_timestamp() {
        let now = slot_timestamp("2026-09-01", "08:00");
        let items = vec![item(1, "第2章", Some(DISPLAY_PENDING), now + 7200, 0, None)];
        let (plan, _) = compute_remap(&items, Some(now), SAFETY_MINUTES, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].timer, now + 7200);
        let _ = schedule::format_ts(now);
    }
}
