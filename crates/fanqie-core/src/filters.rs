//! Chapter-number filter expressions shared by GUI and CLI.
//!
//! A failed chapter list is pasted into the GUI's chapter filter or passed to
//! the CLI's `--chapters`. Both entries must interpret the same string the
//! same way; a single bare number is exact in the CLI, so `compress` emits
//! `83-83` when the whole expression would otherwise be one bare number.

use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

static RE_INTERVAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d+)\s*[-~]\s*(\d+)$").expect("valid chapter interval regex"));
static RE_COMPARISON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(≤|<=|≥|>=|<|>)\s*(\d+)$").expect("valid chapter comparison regex")
});

/// A parsed chapter-number filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChapterFilter {
    Exact(i64),
    LessThan(i64),
    LessOrEqual(i64),
    GreaterThan(i64),
    GreaterOrEqual(i64),
    Intervals(Vec<(i64, i64)>),
}

impl ChapterFilter {
    pub fn matches(&self, value: i64) -> bool {
        match self {
            Self::Exact(n) => value == *n,
            Self::LessThan(n) => value < *n,
            Self::LessOrEqual(n) => value <= *n,
            Self::GreaterThan(n) => value > *n,
            Self::GreaterOrEqual(n) => value >= *n,
            Self::Intervals(intervals) => intervals
                .iter()
                .any(|(low, high)| *low <= value && value <= *high),
        }
    }
}

fn normalize_spec(raw: &str) -> String {
    raw.nfkc().collect::<String>().trim().to_string()
}

fn is_decimal(token: &str) -> bool {
    !token.is_empty() && token.chars().all(|c| c.is_ascii_digit())
}

/// Parse `1,3,5-10` into inclusive intervals. Returns `None` if any token is
/// invalid; an empty/whitespace expression returns `Some(vec![])`.
pub fn parse_chapter_spec(raw: &str) -> Option<Vec<(i64, i64)>> {
    let normalized = normalize_spec(raw);
    let mut intervals = Vec::new();
    for part in normalized.split([',', ';', '、']) {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        if let Some(caps) = RE_INTERVAL.captures(token) {
            let mut low = caps[1].parse::<i64>().ok()?;
            let mut high = caps[2].parse::<i64>().ok()?;
            if low > high {
                std::mem::swap(&mut low, &mut high);
            }
            intervals.push((low, high));
            continue;
        }
        if is_decimal(token) {
            let n = token.parse::<i64>().ok()?;
            intervals.push((n, n));
            continue;
        }
        return None;
    }
    Some(intervals)
}

/// Parse the full filter grammar: `30`, `5-10`, `1,3,5-10`, `≥30`, `<=30`.
///
/// Returns `Ok(None)` for an empty expression, meaning "filter not active".
pub fn parse_chapter_filter(spec: &str) -> Result<Option<ChapterFilter>, String> {
    let normalized = normalize_spec(spec);
    if normalized.is_empty() {
        return Ok(None);
    }

    let mut raw = normalized.clone();
    let mut op: Option<String> = None;
    if let Some(caps) = RE_COMPARISON.captures(&normalized) {
        op = Some(caps[1].to_string());
        raw = caps[2].to_string();
    }

    if is_decimal(&raw) {
        let n = raw
            .parse::<i64>()
            .map_err(|_| format!("章节号筛选格式错误: {spec}（应为 30 / 5-10 / 1,3,5-10）"))?;
        let filter = match op.as_deref() {
            None => ChapterFilter::Exact(n),
            Some("<") => ChapterFilter::LessThan(n),
            Some("<=") | Some("≤") => ChapterFilter::LessOrEqual(n),
            Some(">") => ChapterFilter::GreaterThan(n),
            Some(">=") | Some("≥") => ChapterFilter::GreaterOrEqual(n),
            Some(other) => return Err(format!("章节号筛选格式错误: {spec}（未知比较符 {other}）")),
        };
        return Ok(Some(filter));
    }

    let Some(intervals) = parse_chapter_spec(&raw) else {
        return Err(format!(
            "章节号筛选格式错误: {spec}（应为 30 / 5-10 / 1,3,5-10）"
        ));
    };
    if intervals.is_empty() {
        return Err(format!(
            "章节号筛选格式错误: {spec}（应为 30 / 5-10 / 1,3,5-10）"
        ));
    }
    Ok(Some(ChapterFilter::Intervals(intervals)))
}

/// Filter chapter numbers. The boolean is `true` only when a non-empty
/// expression was applied.
pub fn filter_chapter_nums(nums: &[i64], spec: &str) -> Result<(Vec<i64>, bool), String> {
    let Some(filter) = parse_chapter_filter(spec)? else {
        return Ok((nums.to_vec(), false));
    };
    let kept = nums
        .iter()
        .copied()
        .filter(|value| filter.matches(*value))
        .collect();
    Ok((kept, true))
}

/// Compress chapter numbers into the shared pasteable expression:
/// `[79, 80, 81, 83] -> "79-81,83"`.
///
/// If the entire result would be one bare number (`[83]`), emit `83-83` so
/// that the GUI's threshold dropdown cannot turn it into `≥83`.
pub fn compress_chapter_nums(nums: &[i64]) -> String {
    let mut unique = nums.to_vec();
    unique.sort_unstable();
    unique.dedup();

    let mut parts = Vec::new();
    let mut i = 0usize;
    while i < unique.len() {
        let mut j = i;
        while j + 1 < unique.len() && unique[j + 1] == unique[j] + 1 {
            j += 1;
        }
        if i == j {
            parts.push(unique[i].to_string());
        } else {
            parts.push(format!("{}-{}", unique[i], unique[j]));
        }
        i = j + 1;
    }

    let out = parts.join(",");
    if is_decimal(&out) {
        format!("{out}-{out}")
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chapter_spec_ranges_and_combinations_match_python() {
        assert_eq!(
            parse_chapter_spec("1,3,5-10"),
            Some(vec![(1, 1), (3, 3), (5, 10)])
        );
        assert_eq!(
            parse_chapter_spec("10~5; 2、4"),
            Some(vec![(5, 10), (2, 2), (4, 4)])
        );
        assert_eq!(parse_chapter_spec("  "), Some(vec![]));
        assert_eq!(parse_chapter_spec("1-2-bad"), None);
        assert_eq!(
            parse_chapter_spec("1，3；5－10"),
            Some(vec![(1, 1), (3, 3), (5, 10)])
        );
    }

    #[test]
    fn comparison_operators_keep_strict_vs_inclusive_semantics() {
        let values = vec![28, 29, 30, 31, 32];
        let cases = [
            ("30", vec![30]),
            ("≥30", vec![30, 31, 32]),
            (">=30", vec![30, 31, 32]),
            (">30", vec![31, 32]),
            ("≤30", vec![28, 29, 30]),
            ("<=30", vec![28, 29, 30]),
            ("<30", vec![28, 29]),
            ("29-31", vec![29, 30, 31]),
            ("1,30,32", vec![1, 30, 32]),
        ];
        for (spec, expected) in cases {
            let (kept, applied) = filter_chapter_nums(&values, spec).expect("valid spec");
            assert!(applied, "{spec}");
            let expected_owned: Vec<i64> = expected.into_iter().collect();
            // The comma expression includes chapter 1, which is not in values.
            let expected_filtered: Vec<i64> = expected_owned
                .into_iter()
                .filter(|n| values.contains(n))
                .collect();
            assert_eq!(kept, expected_filtered, "{spec}");
        }
    }

    #[test]
    fn empty_filter_is_not_applied_and_invalid_filter_errors() {
        let (kept, applied) = filter_chapter_nums(&[1, 2, 3], "  ").expect("empty spec");
        assert_eq!(kept, vec![1, 2, 3]);
        assert!(!applied);

        let err = filter_chapter_nums(&[1, 2], "abc").expect_err("invalid spec");
        assert!(err.contains("章节号筛选格式错误"), "{err}");
        assert!(filter_chapter_nums(&[1, 2], "1-").is_err());
        assert!(filter_chapter_nums(&[1, 2], ">=abc").is_err());
    }

    #[test]
    fn compress_matches_python_and_keeps_single_chapter_unambiguous() {
        assert_eq!(compress_chapter_nums(&[79, 80, 81, 83]), "79-81,83");
        assert_eq!(compress_chapter_nums(&[83]), "83-83");
        assert_eq!(compress_chapter_nums(&[5, 5, 6, 8, 9]), "5-6,8-9");
        assert_eq!(compress_chapter_nums(&[]), "");
    }
}
