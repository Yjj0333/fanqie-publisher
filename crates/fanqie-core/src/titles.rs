//! Manuscript-vs-book title checks.
//!
//! Before an unattended job writes to a book, it samples published platform
//! chapters and compares their titles with local files of the same chapter
//! number. A mismatch usually means the selected folder belongs to another
//! book, which is as dangerous as publishing a chapter to the wrong position.

use std::collections::BTreeMap;

use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;

use crate::audit::DISPLAY_PUBLISHED;
use crate::chapter::{chapter_title_num, strip_chapter_prefix, ParsedChapter};
use crate::schedule::{item_position, PlatformItem};

const SAMPLE_SIZE: usize = 8;

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// Normalize a title for comparison: NFKC, strip an auto-dedup suffix
/// `(N)` at the end, remove all whitespace and lowercase.
pub fn title_key(title: &str, number: i64) -> String {
    let normalized: String = title.nfkc().collect();
    let suffix = format!("({number})");
    let without_suffix = normalized.strip_suffix(&suffix).unwrap_or(&normalized);
    let compact: String = without_suffix
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    compact.chars().case_fold().collect()
}

/// Build the chapter-number -> title map used by both book-title checks.
/// The first occurrence wins, matching `setdefault` in the Python version.
pub fn local_title_map(chapters: &[ParsedChapter]) -> BTreeMap<i64, String> {
    let mut titles: BTreeMap<i64, String> = BTreeMap::new();
    for chapter in chapters {
        if let Some(raw) = chapter.chapter_num.as_deref() {
            if let Ok(number) = raw.parse::<i64>() {
                titles
                    .entry(number)
                    .or_insert_with(|| chapter.title.clone());
            }
        }
    }
    titles
}

/// Compare up to `sample` platform chapters, from the highest position down,
/// with local titles of the same chapter number.
///
/// A book is rejected when fewer than half of the checked titles match.
pub fn compare_book_titles(
    items: &[PlatformItem],
    local: &BTreeMap<i64, String>,
    sample: usize,
) -> (bool, String) {
    let mut sorted: Vec<&PlatformItem> = items.iter().collect();
    sorted.sort_by_key(|item| std::cmp::Reverse(item_position(item)));

    let mut checked = 0usize;
    let mut matched = 0usize;
    let mut misses: Vec<String> = Vec::new();

    for item in sorted {
        if checked >= sample {
            break;
        }
        let number = item.chapter_num.or_else(|| chapter_title_num(&item.title));
        let Some(number) = number else {
            continue;
        };
        let Some(local_title) = local.get(&number) else {
            continue;
        };
        checked += 1;
        let local_title = local_title.trim();
        let platform_title = strip_chapter_prefix(&item.title);
        if !local_title.is_empty()
            && title_key(local_title, number) == title_key(&platform_title, number)
        {
            matched += 1;
        } else {
            misses.push(format!(
                "第{number}章 平台「{}」≠ 本地「{}」",
                truncate_chars(&item.title, 22),
                truncate_chars(local_title, 16)
            ));
        }
    }

    if checked == 0 {
        return (
            true,
            "无可比对样本（平台已发布章都不在本地），跳过校验".to_string(),
        );
    }
    if matched * 2 < checked {
        return (
            false,
            format!(
                "抽查 {checked} 章仅 {matched} 章标题吻合，本地目录疑似不属于这本书：{}",
                misses
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("；")
            ),
        );
    }
    (true, format!("抽查 {checked} 章，{matched} 章标题吻合"))
}

/// Compare only published platform chapters with local titles.
pub fn verify_content_matches_book(
    items: &[PlatformItem],
    local: &BTreeMap<i64, String>,
    sample: usize,
) -> (bool, String) {
    let published: Vec<PlatformItem> = items
        .iter()
        .filter(|item| item.display_status == Some(DISPLAY_PUBLISHED))
        .cloned()
        .collect();
    compare_book_titles(&published, local, sample)
}

/// Same as `verify_content_matches_book`, using the shared default sample.
pub fn verify_content_matches_book_default(
    items: &[PlatformItem],
    local: &BTreeMap<i64, String>,
) -> (bool, String) {
    verify_content_matches_book(items, local, SAMPLE_SIZE)
}

/// Return a user-facing warning when the local folder looks like another
/// book; return an empty string when it passes (including no samples).
pub fn book_title_warning(items: &[PlatformItem], local: &BTreeMap<i64, String>) -> String {
    let (ok, detail) = compare_book_titles(items, local, SAMPLE_SIZE);
    if ok {
        String::new()
    } else {
        format!("{detail}。请核对作品和章节文件夹。")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::{DISPLAY_PENDING, DISPLAY_PUBLISHED};

    fn item(pos: i64, title: &str, status: Option<i32>, chapter_num: Option<i64>) -> PlatformItem {
        PlatformItem {
            pos: Some(pos),
            index: Some(pos),
            title: title.to_string(),
            display_status: status,
            chapter_num,
            ..Default::default()
        }
    }

    fn chapter(num: i64, title: &str) -> ParsedChapter {
        ParsedChapter {
            chapter_num: Some(num.to_string()),
            title: title.to_string(),
            content: String::new(),
            path: std::path::PathBuf::from(format!("{num:03}_{title}.md")),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn title_key_normalizes_width_space_case_and_auto_suffix() {
        assert_eq!(title_key("第1章 重新开始", 1), "第1章重新开始");
        assert_eq!(title_key("归途（1）", 1), "归途");
        assert_eq!(title_key("ＡＢＣ　def", 1), "abcdef");
        assert_eq!(title_key("归途（2）", 1), "归途(2)");
        // Python uses str.casefold(), not lower(): ß must expand to ss.
        assert_eq!(title_key("Straße", 1), "strasse");
    }

    #[test]
    fn matching_titles_pass_and_wrong_folder_fails() {
        let items = vec![
            item(2, "第2章 继续", Some(DISPLAY_PUBLISHED), Some(2)),
            item(3, "第3章 归途", Some(DISPLAY_PUBLISHED), None),
            item(4, "第4章 未发", Some(DISPLAY_PENDING), Some(4)),
        ];
        let local = local_title_map(&[
            chapter(1, "开始"),
            chapter(2, "继续"),
            chapter(3, "归途"),
            chapter(4, "完全不同"),
        ]);
        let (ok, detail) = verify_content_matches_book_default(&items, &local);
        assert!(ok, "{detail}");
        assert!(detail.contains("抽查 2 章，2 章标题吻合"), "{detail}");

        let wrong = local_title_map(&[chapter(2, "另一本书"), chapter(3, "另一本")]);
        let (ok, detail) = verify_content_matches_book_default(&items, &wrong);
        assert!(!ok, "{detail}");
        assert!(detail.contains("本地目录疑似不属于这本书"), "{detail}");
        let warning = book_title_warning(&items, &wrong);
        assert!(warning.contains("请核对作品和章节文件夹"), "{warning}");
    }

    #[test]
    fn no_common_samples_passes_with_explicit_reason() {
        let items = vec![item(1, "第1章 新书", Some(DISPLAY_PUBLISHED), Some(1))];
        let local = local_title_map(&[chapter(2, "本地第二章")]);
        let (ok, detail) = verify_content_matches_book_default(&items, &local);
        assert!(ok);
        assert!(detail.contains("无可比对样本"));
        assert_eq!(book_title_warning(&items, &local), "");
    }

    #[test]
    fn suffix_examples_tolerate_auto_dedup_suffix_only_for_matching_number() {
        let items = vec![item(1, "第1章 选择（1）", Some(DISPLAY_PUBLISHED), Some(1))];
        let local = local_title_map(&[chapter(1, "选择")]);
        let (ok, detail) = verify_content_matches_book_default(&items, &local);
        assert!(ok, "{detail}");
    }
}
