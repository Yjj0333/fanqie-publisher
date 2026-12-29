//! Chapter file discovery, parsing, ordering and Markdown cleanup.
//!
//! This is a first-pass port of the pure logic in `fanqie_upload.py`. The
//! ordering rules are intentionally conservative: directory order becomes the
//! platform chapter position, and a wrong order cannot be fixed after the
//! platform's 72-hour move window.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

const CN_NUM_CHARS: &str = "零〇一二两三四五六七八九十百千";

fn cn_digit(ch: char) -> Option<u64> {
    match ch {
        '零' | '〇' => Some(0),
        '一' => Some(1),
        '二' | '两' => Some(2),
        '三' => Some(3),
        '四' => Some(4),
        '五' => Some(5),
        '六' => Some(6),
        '七' => Some(7),
        '八' => Some(8),
        '九' => Some(9),
        '十' => Some(10),
        '百' => Some(100),
        '千' => Some(1000),
        _ => None,
    }
}

/// Convert a Chinese numeral such as `一百二十三` to `123`.
///
/// The Python implementation returns `0` for any unknown character; keeping
/// that behaviour avoids silently inventing a chapter number for a filename
/// that merely starts with Chinese text.
pub fn cn_to_int(cn: &str) -> u64 {
    let mut result = 0u64;
    let mut current = 0u64;
    for ch in cn.chars() {
        let Some(val) = cn_digit(ch) else {
            return 0;
        };
        if val >= 10 {
            if current == 0 {
                current = 1;
            }
            result = result.saturating_add(current.saturating_mul(val));
            current = 0;
        } else {
            current = val;
        }
    }
    result.saturating_add(current)
}

static RE_NUM_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\d+)(?:$|[\s:：_\-.、章回节话])").expect("valid numeric-prefix regex")
});
static RE_ARABIC_CHAPTER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^第\s*(\d+)\s*[章回节话]").expect("valid arabic chapter regex"));
static RE_CN_CHAPTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^第([零〇一二两三四五六七八九十百千]+)[章回节话]")
        .expect("valid chinese chapter regex")
});
static RE_CHAPTER_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^chapter[_\-\s]*(\d+)").expect("valid chapter-word regex"));
static RE_TITLE_ARABIC_CHAPTER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^第\s*(\d+)\s*[章回节话]").expect("valid title chapter regex"));
static RE_TITLE_NUM_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\d+)(?:$|[\s:：_\-.、章回节话])").expect("valid title numeric prefix regex")
});

fn normalize_digits(raw: &str) -> String {
    let trimmed = raw.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Extract a chapter number using the same priority as the Python version:
/// numeric filename prefix, `第N章/回/节/话`, then `chapter-N`.
pub fn extract_chapter_num(text: &str) -> Option<String> {
    if let Some(caps) = RE_NUM_PREFIX.captures(text) {
        return Some(normalize_digits(&caps[1]));
    }
    if let Some(caps) = RE_ARABIC_CHAPTER.captures(text) {
        return Some(normalize_digits(&caps[1]));
    }
    if let Some(caps) = RE_CN_CHAPTER.captures(text) {
        let num = cn_to_int(&caps[1]);
        if num > 0 {
            return Some(num.to_string());
        }
    }
    if let Some(caps) = RE_CHAPTER_WORD.captures(text) {
        return Some(normalize_digits(&caps[1]));
    }
    None
}

/// Parse the chapter number printed in a platform chapter title.
///
/// This is only display text, not the platform's ordering field. The guard
/// after a bare numeric prefix keeps `2023年的夏天` from becoming chapter 2023.
pub fn chapter_title_num(title: &str) -> Option<i64> {
    if let Some(caps) = RE_TITLE_ARABIC_CHAPTER.captures(title) {
        return caps[1].parse::<i64>().ok();
    }
    if let Some(caps) = RE_TITLE_NUM_PREFIX.captures(title) {
        return caps[1].parse::<i64>().ok();
    }
    None
}

static PREFIX_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"^第\s*\d+\s*[章回节话][\s:：_\-]*").expect("valid prefix regex"),
        Regex::new(r"^第[零〇一二两三四五六七八九十百千]+[章回节话][\s:：_\-]*")
            .expect("valid chinese prefix regex"),
        Regex::new(r"^\d+[\s:：_\-]+").expect("valid numeric prefix regex"),
        Regex::new(r"(?i)^chapter[\s_\-]*\d+[\s_\-]*").expect("valid chapter prefix regex"),
    ]
});

/// Remove a chapter-number prefix from a title, keeping the title text.
pub fn strip_chapter_prefix(text: &str) -> String {
    let original = text.trim();
    for pat in PREFIX_PATTERNS.iter() {
        let cleaned = pat.replace(original, "").trim().to_string();
        if !cleaned.is_empty() && cleaned != original {
            return cleaned;
        }
    }
    original.to_string()
}

static SORT_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\d+|[零〇一二两三四五六七八九十百千]+)").expect("valid sort-token regex")
});

/// One component of a natural-sort key.
///
/// Text and number components alternate by index, so comparing two keys of
/// this type compares text with text and number with number at every position.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum NaturalPart {
    Text(String),
    Number(u64),
}

/// Key matching `fanqie_upload.natural_sort_key`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NaturalKey {
    pub parts: Vec<NaturalPart>,
    pub name: String,
}

fn natural_sort_key_name(name: &str) -> NaturalKey {
    let mut raw: Vec<String> = Vec::new();
    let mut last = 0usize;
    for m in SORT_TOKEN_RE.find_iter(name) {
        raw.push(name[last..m.start()].to_string());
        raw.push(m.as_str().to_string());
        last = m.end();
    }
    raw.push(name[last..].to_string());

    // Preserve the historical exception for names that START with a Chinese
    // numeral ("一.md", "十二.md"): those remain text, not numeric segments.
    // Changing this would silently reorder an existing user's chapter files.
    if raw.len() >= 3
        && raw[0].is_empty()
        && !raw[1].is_empty()
        && raw[1].chars().all(|c| CN_NUM_CHARS.contains(c))
    {
        let merged = format!("{}{}", raw[1], raw[2]);
        let mut next = Vec::with_capacity(raw.len() - 2);
        next.push(merged);
        next.extend(raw[3..].iter().cloned());
        raw = next;
    }

    let parts = raw
        .into_iter()
        .enumerate()
        .map(|(i, s)| {
            if i % 2 == 0 {
                NaturalPart::Text(s.to_lowercase())
            } else if s.chars().all(|c| c.is_ascii_digit()) {
                NaturalPart::Number(s.parse::<u64>().unwrap_or(0))
            } else {
                NaturalPart::Number(cn_to_int(&s))
            }
        })
        .collect();

    NaturalKey {
        parts,
        name: name.to_string(),
    }
}

/// Natural sort key for a path's file name (`001 < 2 < 10`, `第一章 < 第二章`).
pub fn natural_sort_key(path: &Path) -> NaturalKey {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    natural_sort_key_name(&name)
}

fn is_chapter_file(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("txt"))
        .unwrap_or(false)
}

/// Scan one directory level plus its immediate subdirectories, matching
/// `get_md_files` in the Python version.
pub fn get_md_files(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut subdirs: Vec<PathBuf> = Vec::new();

    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            subdirs.push(path);
        } else if path.is_file() && is_chapter_file(&path) {
            files.push(path);
        }
    }

    files.sort_by_cached_key(|path| natural_sort_key(path));
    subdirs.sort_by_cached_key(|path| natural_sort_key(path));

    for sub in subdirs {
        let entries = match fs::read_dir(&sub) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        let mut sub_files: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && is_chapter_file(&path) {
                sub_files.push(path);
            }
        }
        sub_files.sort_by_cached_key(|path| natural_sort_key(path));
        files.extend(sub_files);
    }

    Ok(files)
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn decode_text(bytes: &[u8]) -> (String, Vec<String>) {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => (normalize_newlines(text), Vec::new()),
        Err(_) => {
            let (decoded, _, had_errors) = encoding_rs::GBK.decode(bytes);
            let mut warnings = Vec::new();
            if had_errors || decoded.contains('\u{FFFD}') {
                warnings.push("编码异常，部分内容可能损坏".to_string());
            }
            (normalize_newlines(&decoded), warnings)
        }
    }
}

/// Parsed chapter file. The original path is kept so callers can report which
/// file would be used for each chapter position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedChapter {
    pub chapter_num: Option<String>,
    pub title: String,
    pub content: String,
    pub path: PathBuf,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Parse one Markdown/TXT chapter.
///
/// Only the first line may be a `# ` heading. Scanning the whole document
/// would treat a mid-body `# scene` as the title and silently drop everything
/// before it, which is exactly the kind of truncation this tool must avoid.
pub fn parse_chapter_file(path: &Path) -> io::Result<ParsedChapter> {
    let bytes = fs::read(path)?;
    let (text, warnings) = decode_text(&bytes);
    let text = text.trim().to_string();
    let lines: Vec<&str> = text.split('\n').collect();

    let mut heading: Option<String> = None;
    let mut content_start = 0usize;
    if let Some(first) = lines.first() {
        let first = first.trim();
        if let Some(rest) = first.strip_prefix("# ") {
            heading = Some(rest.trim().to_string());
            content_start = 1;
        }
    }

    let content = if content_start < lines.len() {
        lines[content_start..].join("\n").trim().to_string()
    } else {
        String::new()
    };

    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();

    let chapter_num =
        extract_chapter_num(&stem).or_else(|| heading.as_deref().and_then(extract_chapter_num));

    let mut title = if let Some(heading) = heading.as_deref() {
        strip_chapter_prefix(heading)
    } else {
        strip_chapter_prefix(&stem)
    };
    if title.is_empty() {
        title = stem;
    }

    Ok(ParsedChapter {
        chapter_num,
        title,
        content,
        path: path.to_path_buf(),
        warnings,
    })
}

/// Result of scanning a chapter directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanResult {
    pub chapters: Vec<ParsedChapter>,
    pub skipped: Vec<(PathBuf, String)>,
}

/// Discover and parse all readable chapters. Unreadable files are reported in
/// `skipped` instead of aborting the whole scan, matching `parse_md_files`.
pub fn scan_chapters(directory: &Path) -> io::Result<ScanResult> {
    let files = get_md_files(directory)?;
    let mut chapters = Vec::new();
    let mut skipped = Vec::new();
    for path in files {
        match parse_chapter_file(&path) {
            Ok(chapter) => chapters.push(chapter),
            Err(err) => skipped.push((path, err.to_string())),
        }
    }
    Ok(ScanResult { chapters, skipped })
}

struct MdRegexes {
    image: Regex,
    link: Regex,
    bold: Regex,
    italic: Regex,
    strike: Regex,
    heading: Regex,
    quote: Regex,
    horizontal_rule: Regex,
    code_block: Regex,
    inline_code: Regex,
    html_comment: Regex,
    html_tag: Regex,
    task_ul: Regex,
    task_ol: Regex,
    unordered_list: Regex,
    ordered_list: Regex,
    blank_lines: Regex,
}

static MD: LazyLock<MdRegexes> = LazyLock::new(|| MdRegexes {
    image: Regex::new(r"!\[.*?\]\(.*?\)").expect("valid markdown image regex"),
    link: Regex::new(r"\[([^\]]*)\]\([^)]*\)").expect("valid markdown link regex"),
    bold: Regex::new(r"\*{1,3}(.*?)\*{1,3}").expect("valid markdown bold regex"),
    italic: Regex::new(r"_{1,3}(.*?)_{1,3}").expect("valid markdown italic regex"),
    strike: Regex::new(r"~~(.*?)~~").expect("valid markdown strike regex"),
    heading: Regex::new(r"(?m)^#{1,6}\s+").expect("valid markdown heading regex"),
    quote: Regex::new(r"(?m)^>\s?").expect("valid markdown quote regex"),
    horizontal_rule: Regex::new(r"(?m)^[-*_]{3,}\s*$").expect("valid markdown hr regex"),
    code_block: Regex::new(r"(?s)```.*?```").expect("valid markdown code-block regex"),
    inline_code: Regex::new(r"`([^`]*)`").expect("valid markdown inline-code regex"),
    html_comment: Regex::new(r"(?s)<!--.*?-->").expect("valid markdown html-comment regex"),
    html_tag: Regex::new(r"</?[a-zA-Z][^>\n]*>").expect("valid markdown html-tag regex"),
    task_ul: Regex::new(r"(?m)^\s*[-*+]\s+\[[ xX]\]\s*").expect("valid markdown task-ul regex"),
    task_ol: Regex::new(r"(?m)^\s*\d+[.)]\s+\[[ xX]\]\s*").expect("valid markdown task-ol regex"),
    unordered_list: Regex::new(r"(?m)^\s*[-*+]\s+").expect("valid markdown ul regex"),
    ordered_list: Regex::new(r"(?m)^\s*\d+[.)]\s+").expect("valid markdown ol regex"),
    blank_lines: Regex::new(r"\n{3,}").expect("valid markdown blank-lines regex"),
});

/// Strip Markdown formatting while keeping the prose. Regex order mirrors the
/// Python implementation, including the narrow HTML-tag pattern that avoids
/// eating prose between `>` and `<` characters.
pub fn strip_md_formatting(text: &str) -> String {
    let mut out = MD.image.replace_all(text, "").into_owned();
    out = MD.link.replace_all(&out, "${1}").into_owned();
    out = MD.bold.replace_all(&out, "${1}").into_owned();
    out = MD.italic.replace_all(&out, "${1}").into_owned();
    out = MD.strike.replace_all(&out, "${1}").into_owned();
    out = MD.heading.replace_all(&out, "").into_owned();
    out = MD.quote.replace_all(&out, "").into_owned();
    out = MD.horizontal_rule.replace_all(&out, "").into_owned();
    out = MD.code_block.replace_all(&out, "").into_owned();
    out = MD.inline_code.replace_all(&out, "${1}").into_owned();
    out = MD.html_comment.replace_all(&out, "").into_owned();
    out = MD.html_tag.replace_all(&out, "").into_owned();
    out = MD.task_ul.replace_all(&out, "").into_owned();
    out = MD.task_ol.replace_all(&out, "").into_owned();
    out = MD.unordered_list.replace_all(&out, "").into_owned();
    out = MD.ordered_list.replace_all(&out, "").into_owned();
    out = MD.blank_lines.replace_all(&out, "\n\n").into_owned();
    out.trim().to_string()
}

/// Append chapter-number suffixes to duplicate titles, matching the Python
/// `deduplicate_titles` algorithm (including its collision retry order).
pub fn deduplicate_titles(chapters: &mut [ParsedChapter]) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for chapter in chapters.iter() {
        *counts.entry(chapter.title.clone()).or_insert(0) += 1;
    }
    let duplicates: HashSet<String> = counts
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .map(|(title, _)| title)
        .collect();
    if duplicates.is_empty() {
        return;
    }

    let mut used: HashSet<String> = chapters
        .iter()
        .filter(|chapter| !duplicates.contains(&chapter.title))
        .map(|chapter| chapter.title.clone())
        .collect();
    let mut seen: HashMap<String, usize> = HashMap::new();

    for chapter in chapters.iter_mut() {
        if !duplicates.contains(&chapter.title) {
            continue;
        }
        let base = chapter.title.clone();
        let suffix = chapter
            .chapter_num
            .clone()
            .unwrap_or_else(|| seen.get(&base).copied().unwrap_or(1).to_string());
        let mut new_title = format!("{}（{}）", base, suffix);
        let count = seen.get(&base).copied().unwrap_or(1);
        seen.insert(base.clone(), count + 1);

        while used.contains(&new_title) {
            let next = seen.get(&base).copied().unwrap_or(1);
            new_title = format!("{}（{}）", base, next);
            seen.insert(base.clone(), next + 1);
        }
        used.insert(new_title.clone());
        chapter.title = new_title;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chapter(num: Option<&str>, title: &str, content: &str) -> ParsedChapter {
        ParsedChapter {
            chapter_num: num.map(str::to_string),
            title: title.to_string(),
            content: content.to_string(),
            path: PathBuf::from(format!("{}.md", title)),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn chinese_numbers_match_python_cases() {
        assert_eq!(cn_to_int("十"), 10);
        assert_eq!(cn_to_int("十六"), 16);
        assert_eq!(cn_to_int("二十"), 20);
        assert_eq!(cn_to_int("一百二十三"), 123);
        assert_eq!(cn_to_int("零"), 0);
        assert_eq!(cn_to_int("不是数字"), 0);
    }

    #[test]
    fn chapter_number_extraction_matches_python_cases() {
        let cases = [
            ("001_标题", Some("1")),
            ("046_标题", Some("46")),
            ("第27章_标题", Some("27")),
            ("第 27 章 标题", Some("27")),
            ("第十六章 发布会", Some("16")),
            ("第一百二十三章 标题", Some("123")),
            ("第27回 黛玉葬花", Some("27")),
            ("第十六话 出发", Some("16")),
            ("chapter-027", Some("27")),
            ("Chapter 3 - Title", Some("3")),
            ("2023年的夏天", None),
            ("尾声", None),
        ];
        for (input, expected) in cases {
            assert_eq!(extract_chapter_num(input).as_deref(), expected, "{input}");
        }
    }

    #[test]
    fn prefix_stripping_matches_python_cases() {
        let cases = [
            ("第 27 章 重新开始", "重新开始"),
            ("第27章重新开始", "重新开始"),
            ("第27回 黛玉葬花", "黛玉葬花"),
            ("第十六话 出发", "出发"),
            ("001 新的旅程", "新的旅程"),
            ("001：新的旅程", "新的旅程"),
            ("chapter-3 出发", "出发"),
            ("Chapter 3 - Hello", "Hello"),
        ];
        for (input, expected) in cases {
            assert_eq!(strip_chapter_prefix(input), expected, "{input}");
        }
    }

    #[test]
    fn natural_sort_preserves_legacy_chinese_filename_exception() {
        let mut names = vec![
            "第十章.md",
            "第二章.md",
            "第一章.md",
            "chapter-10.md",
            "chapter-2.md",
            "001_x.md",
            "1_x.md",
            "一.md",
            "十二.md",
            "第1章.md",
            "第01章.md",
            "第2章.md",
            "第10章.md",
            "abc.md",
        ];
        names.sort_by(|a, b| natural_sort_key(Path::new(a)).cmp(&natural_sort_key(Path::new(b))));
        assert_eq!(
            names,
            vec![
                "001_x.md",
                "1_x.md",
                "abc.md",
                "chapter-2.md",
                "chapter-10.md",
                "一.md",
                "十二.md",
                "第01章.md",
                "第1章.md",
                "第一章.md",
                "第2章.md",
                "第二章.md",
                "第10章.md",
                "第十章.md",
            ]
        );
    }

    #[test]
    fn markdown_cleanup_matches_python_shape() {
        let input = "# 标题\n\n**粗体** 和 *斜体*，[链接](https://x) ![图](a.png)\n\n- [x] 任务\n1. 列表\n\n```py\nprint(1)\n```\n<!-- c -->\n<tag>正文</tag>\n\n\n\n结束";
        let expected = "标题\n\n粗体 和 斜体，链接 \n任务\n列表\n\n正文\n\n结束";
        assert_eq!(strip_md_formatting(input), expected);
    }

    #[test]
    fn duplicate_titles_get_suffixes_in_python_order() {
        let mut chapters = vec![
            chapter(Some("33"), "选择", "a"),
            chapter(Some("39"), "选择", "b"),
            chapter(None, "选择", "c"),
            chapter(Some("1"), "唯一", "d"),
        ];
        deduplicate_titles(&mut chapters);
        assert_eq!(chapters[0].title, "选择（33）");
        assert_eq!(chapters[1].title, "选择（39）");
        assert_eq!(chapters[2].title, "选择（3）");
        assert_eq!(chapters[3].title, "唯一");
    }

    #[test]
    fn parse_file_uses_first_heading_only_and_skips_it_from_content() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("第27章_重新开始.md");
        fs::write(
            &path,
            "# 第27章 重新开始\n\n第一段。\n\n# 场景一\n\n第二段。\n",
        )
        .expect("write chapter");

        let parsed = parse_chapter_file(&path).expect("parse chapter");
        assert_eq!(parsed.chapter_num.as_deref(), Some("27"));
        assert_eq!(parsed.title, "重新开始");
        assert_eq!(parsed.content, "第一段。\n\n# 场景一\n\n第二段。");
    }

    #[test]
    fn parse_file_falls_back_to_gbk_without_losing_text() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("第5章_编码.md");
        let (encoded, _, had_errors) = encoding_rs::GBK.encode("# 第5章 编码\n\nGBK 正文");
        assert!(!had_errors);
        fs::write(&path, encoded.as_ref()).expect("write gbk chapter");

        let parsed = parse_chapter_file(&path).expect("parse gbk chapter");
        assert_eq!(parsed.chapter_num.as_deref(), Some("5"));
        assert_eq!(parsed.title, "编码");
        assert_eq!(parsed.content, "GBK 正文");
        assert!(parsed.warnings.is_empty());
    }

    #[test]
    fn scan_orders_direct_files_before_subdirectories_and_skips_non_chapters() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::write(dir.path().join("第2章.md"), "二").expect("write");
        fs::write(dir.path().join("第10章.md"), "十").expect("write");
        fs::write(dir.path().join("notes.json"), "{}").expect("write");
        let sub = dir.path().join("第一卷");
        fs::create_dir(&sub).expect("mkdir");
        fs::write(sub.join("第1章.md"), "一").expect("write");
        fs::write(sub.join("第3章.txt"), "三").expect("write");

        let scan = scan_chapters(dir.path()).expect("scan");
        let nums: Vec<&str> = scan
            .chapters
            .iter()
            .map(|c| c.chapter_num.as_deref().unwrap_or(""))
            .collect();
        assert_eq!(nums, vec!["2", "10", "1", "3"]);
        assert!(scan.skipped.is_empty());
    }
}
