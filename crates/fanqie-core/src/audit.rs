//! Read-only chapter-position audit and the shared alert wording.
//!
//! The audit separates "position != chapter number" (what can be rewritten)
//! from "reader order was broken" (diagnostic only). A chapter that jumped to
//! the front makes every later chapter smaller than the running maximum, but
//! that does not mean all those later positions are wrong.

use std::collections::BTreeMap;

use chrono::Local;
use serde::{Deserialize, Serialize};

use crate::chapter::chapter_title_num;
use crate::schedule::{item_position, queue_state, InvertedSlot, PlatformItem, QueueSlot};

pub const DISPLAY_PUBLISHED: i32 = 1;
pub const DISPLAY_PENDING: i32 = 10;
pub const DISPLAY_REVIEWING: i32 = 4;
pub const DISPLAY_REVIEWING_PUBLISHED: i32 = 5;
pub const DISPLAY_REVIEW_FAILED: i32 = 7;
pub const MOVE_WINDOW_H: i64 = 72;
pub const REVIEW_BLOCK_MIN: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewBlock {
    pub index: i64,
    pub title: String,
    pub status: Option<i32>,
    pub blocked: usize,
    pub blocked_to: Option<i64>,
}

/// Find a rejected/reviewing chapter followed by at least 10 consecutive
/// chapters whose `cant_modify_reason` contains `审核中`.
pub fn find_review_block(items: &[PlatformItem]) -> Option<ReviewBlock> {
    let mut rows: Vec<&PlatformItem> = items.iter().collect();
    rows.sort_by_key(|item| item_position(item));

    for (i, item) in rows.iter().enumerate() {
        let status = item.display_status;
        if matches!(status, Some(DISPLAY_PUBLISHED) | Some(DISPLAY_PENDING)) {
            continue;
        }
        let reason = item.cant_modify_reason.as_deref().unwrap_or("").trim();
        if reason.contains("审核中") {
            continue;
        }

        let mut blocked = 0usize;
        let mut blocked_to = None;
        for next in rows.iter().skip(i + 1) {
            let next_reason = next.cant_modify_reason.as_deref().unwrap_or("").trim();
            if next_reason.contains("审核中") {
                blocked += 1;
                blocked_to = Some(item_position(next));
            } else {
                break;
            }
        }
        if blocked >= REVIEW_BLOCK_MIN {
            return Some(ReviewBlock {
                index: item_position(item),
                title: item.title.clone(),
                status,
                blocked,
                blocked_to,
            });
        }
    }
    None
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

pub fn review_block_headline(block: &ReviewBlock) -> String {
    let to = block
        .blocked_to
        .map(|position| format!("（一直排到位置 {position}）"))
        .unwrap_or_default();
    format!(
        "⚠ 审核卡住了：位置 {} 这一章没过审核，后面 {} 章全卡在审核中{}",
        block.index, block.blocked, to
    )
}

pub fn review_block_where(block: &ReviewBlock) -> String {
    format!(
        "   被卡的那章：位置 {}「{}」",
        block.index,
        truncate_chars(&block.title, 24)
    )
}

pub fn review_block_never_passes(block: &ReviewBlock) -> String {
    format!(
        "   ⚠ 它不会自己过审：平台按位置顺序审，这一章不解决，后面这 {} 章就一直卡着不发布",
        block.blocked
    )
}

pub fn order_break_line(order_break: &OrderBreak) -> String {
    format!(
        "顺序断在位置 {}：从那儿往后 {} 章的顺序被隔断（它们自己的位置大多是对的，重排会自动跳过）",
        order_break.at, order_break.affected
    )
}

pub fn schedule_order_warning(inverted: usize, clash: usize) -> String {
    format!(
        "⚠ 平台未公开段排期有错：{inverted} 章排在比它前面那章更早的时刻、{clash} 个时刻被两章以上占用 —— 新章会排在队尾之后，但已有的错位要自己用「修改排期」改回来"
    )
}

pub fn mid_gap_headline(gaps: &[i64]) -> String {
    let listed = gaps
        .iter()
        .take(5)
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join("、第");
    format!(
        "⚠ 平台中段还缺 {} 章（如 第{}章…）——这些不能靠发布补回原位",
        gaps.len(),
        listed
    )
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MisplacedRow {
    pub index: i64,
    pub num: i64,
    pub title: String,
    pub pub_at: i64,
    pub left_h: f64,
    pub published: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_failed: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewingRow {
    pub index: i64,
    pub title: String,
    pub status: Option<i32>,
    pub reason: String,
    pub wrong: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedRow {
    pub index: i64,
    pub title: String,
    pub status: Option<i32>,
    pub reason: String,
    pub editable: bool,
    pub wrong: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderBreak {
    pub at: i64,
    pub affected: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditReport {
    pub pending_bad: Vec<i64>,
    pub in_window: Vec<MisplacedRow>,
    pub expired: Vec<MisplacedRow>,
    pub misplaced_pub: Vec<MisplacedRow>,
    pub reviewing: Vec<ReviewingRow>,
    pub rejected: Vec<RejectedRow>,
    pub order_break: Option<OrderBreak>,
    pub review_block: Option<ReviewBlock>,
    pub sched_inverted: Vec<InvertedSlot>,
    pub sched_clash: BTreeMap<i64, Vec<i64>>,
    pub queue_tail: Option<QueueSlot>,
    pub queue_last: Option<QueueSlot>,
}

/// Audit chapter positions and schedule order.
///
/// Published chapters with `create_time` inside `window_h` hours and an actual
/// inversion go to `in_window` (the expensive App-move path); inverted ones
/// outside the window go to `expired`. A rejected chapter with no
/// `cant_modify_reason` is editable and joins `misplaced_pub` when misplaced.
pub fn audit_chapter_positions(
    items: &[PlatformItem],
    now_ts: Option<i64>,
    window_h: i64,
) -> AuditReport {
    let now_ts = now_ts.unwrap_or_else(|| Local::now().timestamp());
    let mut pending_bad = Vec::new();
    let mut in_window = Vec::new();
    let mut expired = Vec::new();
    let mut misplaced_pub = Vec::new();
    let mut reviewing = Vec::new();
    let mut rejected = Vec::new();
    let mut inverted_pos = Vec::new();
    let mut running_max = 0i64;

    let mut sorted: Vec<&PlatformItem> = items.iter().collect();
    sorted.sort_by_key(|item| item_position(item));

    for item in sorted {
        let pos = item_position(item);
        let title = item.title.clone();
        let status = item.display_status;
        let number = chapter_title_num(&title);

        if status == Some(DISPLAY_PUBLISHED) {
            if let Some(number) = number {
                let inverted = number < running_max;
                if inverted {
                    inverted_pos.push(pos);
                }
                if number != pos {
                    let pub_at = item.create_time;
                    let left_h = (pub_at + window_h * 3600 - now_ts) as f64 / 3600.0;
                    let row = MisplacedRow {
                        index: pos,
                        num: number,
                        title: title.clone(),
                        pub_at,
                        left_h,
                        published: true,
                        review_failed: None,
                    };
                    misplaced_pub.push(row.clone());
                    if inverted {
                        if left_h > 0.0 {
                            in_window.push(row);
                        } else {
                            expired.push(row);
                        }
                    }
                }
                running_max = running_max.max(number);
            }
        } else if matches!(
            status,
            Some(DISPLAY_REVIEWING) | Some(DISPLAY_REVIEWING_PUBLISHED)
        ) {
            let wrong = number.is_some_and(|value| value != pos);
            reviewing.push(ReviewingRow {
                index: pos,
                title,
                status,
                reason: item
                    .cant_modify_reason
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                wrong,
            });
        } else if status == Some(DISPLAY_REVIEW_FAILED) {
            let reason = item
                .cant_modify_reason
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_string();
            let editable = reason.is_empty();
            let wrong = number.is_some_and(|value| value != pos);
            rejected.push(RejectedRow {
                index: pos,
                title: title.clone(),
                status,
                reason,
                editable,
                wrong,
            });
            if editable {
                if let Some(number) = number {
                    if number != pos {
                        misplaced_pub.push(MisplacedRow {
                            index: pos,
                            num: number,
                            title,
                            pub_at: 0,
                            left_h: -1.0,
                            published: false,
                            review_failed: Some(true),
                        });
                    }
                }
            }
        } else if status == Some(DISPLAY_PENDING) {
            if let Some(number) = number {
                if number != pos {
                    pending_bad.push(pos);
                }
            }
        }
    }

    let order_break = inverted_pos.first().map(|&at| OrderBreak {
        at,
        affected: inverted_pos.len(),
    });
    let queue = queue_state(items);

    AuditReport {
        pending_bad,
        in_window,
        expired,
        misplaced_pub,
        reviewing,
        rejected,
        order_break,
        review_block: find_review_block(items),
        sched_inverted: queue.inverted,
        sched_clash: queue.clash,
        queue_tail: queue.tail,
        queue_last: queue.last,
    }
}

/// Counts for the three position segments: unpublished, public within the
/// move window, public expired. Matches `audit_position_counts`.
pub fn audit_position_counts(report: &AuditReport) -> (usize, usize, usize) {
    (
        report.pending_bad.len(),
        report.in_window.len(),
        report.misplaced_pub.len(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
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
            ..Default::default()
        }
    }

    #[test]
    fn clean_book_has_no_misplaced_rows_and_no_alerts() {
        let items = vec![
            item(1, "第1章 开始", Some(DISPLAY_PUBLISHED), 0, 1000, None),
            item(2, "第2章 继续", Some(DISPLAY_PUBLISHED), 0, 2000, None),
            item(3, "第3章 待发", Some(DISPLAY_PENDING), 9_999, 0, None),
        ];
        let report = audit_chapter_positions(&items, Some(10_000), MOVE_WINDOW_H);
        assert!(report.pending_bad.is_empty());
        assert!(report.in_window.is_empty());
        assert!(report.expired.is_empty());
        assert!(report.misplaced_pub.is_empty());
        assert!(report.order_break.is_none());
        assert!(report.review_block.is_none());
        assert_eq!(audit_position_counts(&report), (0, 0, 0));
    }

    #[test]
    fn front_jump_breaks_reader_order_without_marking_every_later_row() {
        let now = 1_000_000;
        let items = vec![
            item(1, "第5章 冲到前面", Some(DISPLAY_PUBLISHED), 0, now, None),
            item(2, "第2章 应在位置2", Some(DISPLAY_PUBLISHED), 0, now, None),
            item(3, "第3章 应在位置3", Some(DISPLAY_PUBLISHED), 0, now, None),
        ];
        let report = audit_chapter_positions(&items, Some(now), MOVE_WINDOW_H);
        assert_eq!(report.misplaced_pub.len(), 1);
        assert_eq!(report.misplaced_pub[0].index, 1);
        // The jumped-forward chapter is misplaced, but it was not pushed
        // later; the App-move window only applies to inversions.
        assert!(report.in_window.is_empty());
        let order_break = report.order_break.as_ref().expect("order break");
        assert_eq!(order_break.at, 2);
        assert_eq!(order_break.affected, 2);
        assert_eq!(report.misplaced_pub[0].num, 5);
    }

    #[test]
    fn expired_inversion_goes_to_expired_and_reviewing_is_separate() {
        let now = 1_000_000;
        let items = vec![
            item(1, "第2章 已发", Some(DISPLAY_PUBLISHED), 0, 0, None),
            item(2, "第1章 早该发", Some(DISPLAY_PUBLISHED), 0, 0, None),
            item(
                3,
                "第4章 审核",
                Some(DISPLAY_REVIEWING),
                0,
                0,
                Some("审核中暂不支持修改"),
            ),
            item(4, "第5章 驳回可改", Some(DISPLAY_REVIEW_FAILED), 0, 0, None),
            item(5, "第6章 待发布错位", Some(DISPLAY_PENDING), 0, 0, None),
        ];
        let report = audit_chapter_positions(&items, Some(now), MOVE_WINDOW_H);
        assert!(report.in_window.is_empty());
        assert_eq!(report.expired.len(), 1);
        assert_eq!(report.expired[0].index, 2);
        assert_eq!(report.reviewing.len(), 1);
        assert!(report.reviewing[0].wrong);
        assert_eq!(report.rejected.len(), 1);
        assert!(report.rejected[0].editable);
        assert!(report.rejected[0].wrong);
        assert_eq!(report.misplaced_pub.len(), 3);
        assert!(report
            .misplaced_pub
            .iter()
            .any(|row| row.index == 4 && row.review_failed == Some(true)));
        assert_eq!(report.pending_bad, vec![5]);
        assert_eq!(audit_position_counts(&report), (1, 0, 3));
    }

    #[test]
    fn review_block_requires_ten_consecutive_reviewing_rows() {
        let mut items = vec![item(
            1,
            "第1章 被卡",
            Some(DISPLAY_REVIEW_FAILED),
            0,
            0,
            Some("审核不通过"),
        )];
        for pos in 2..=11 {
            items.push(item(
                pos,
                &format!("第{pos}章 审核中"),
                Some(DISPLAY_REVIEWING),
                0,
                0,
                Some("审核中暂不支持修改"),
            ));
        }
        let block = find_review_block(&items).expect("review block");
        assert_eq!(block.index, 1);
        assert_eq!(block.blocked, 10);
        assert_eq!(block.blocked_to, Some(11));
        assert!(review_block_headline(&block).contains("审核卡住了"));
        assert!(review_block_where(&block).contains("位置 1"));
        assert!(review_block_never_passes(&block).contains("不会自己过审"));

        let mut short = items.clone();
        short.truncate(10);
        assert!(find_review_block(&short).is_none());
    }

    #[test]
    fn schedule_audit_surfaces_queue_inversions_and_clashes() {
        let t1 = slot_timestamp("2026-09-01", "08:00");
        let t2 = slot_timestamp("2026-09-01", "09:00");
        let items = vec![
            item(1, "第1章", Some(DISPLAY_PENDING), t2, 0, None),
            item(2, "第2章", Some(DISPLAY_PENDING), t1, 0, None),
        ];
        let report = audit_chapter_positions(&items, Some(t2), MOVE_WINDOW_H);
        assert_eq!(report.sched_inverted.len(), 1);
        assert_eq!(report.queue_tail.as_ref().map(|s| s.pos), Some(1));
    }

    #[test]
    fn shared_wording_matches_python_examples() {
        assert_eq!(
            mid_gap_headline(&[3, 4, 5, 6, 7, 8]),
            "⚠ 平台中段还缺 6 章（如 第3、第4、第5、第6、第7章…）——这些不能靠发布补回原位"
        );
        assert!(schedule_order_warning(2, 1).contains("2 章排在比它前面那章更早的时刻"));
        assert!(order_break_line(&OrderBreak { at: 2, affected: 3 }).contains("顺序断在位置 2"));
    }
}
