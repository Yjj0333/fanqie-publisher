//! Read-only DOM extraction for the writer book list.
//!
//! These scripts are ports of `BOOKS_JS` and `BOOK_PAGE_STATE_JS` from
//! `fanqie_upload.py`. Keep the selectors and the "shell ready, not spinning"
//! readiness rule in sync with the Python version until the Python path is
//! retired.

use std::time::Duration;

use chromiumoxide::page::Page;
use serde::{Deserialize, Serialize};
use tokio::time::{sleep, Instant};

use crate::error::BrowserError;

pub const BOOKS_JS: &str = r#"() => {
    const results = [];
    const links = document.querySelectorAll('a[href*="chapter-manage/"]');
    for (const link of links) {
        const href = link.getAttribute('href') || '';
        const m = href.match(/chapter-manage\/(\d+)(?:&([^?]*))?/);
        if (!m) continue;
        const bookId = m[1];
        let name;
        if (m[2]) {
            try { name = decodeURIComponent(m[2]); }
            catch { name = m[2]; }
        } else {
            name = '';
        }
        let container = link;
        for (let i = 0; i < 12; i++) {
            if (!container.parentElement) break;
            container = container.parentElement;
            const ct = container.textContent || '';
            if (ct.length > 30 &&
                (ct.includes('万字') || /\d+\s*章/.test(ct))) break;
        }
        const text = container.textContent || '';
        const chapterMatch = text.match(/(\d+)\s*章/);
        const wordMatch = text.match(/([\d.]+)\s*万字/);
        const statusMatch = text.match(/(连载中|已完结)/);
        const signMatch = text.match(/(已签约|未签约)/);
        if (!name) {
            const linkText = link.textContent.trim();
            if (linkText) name = linkText;
            else name = '未命名作品';
        }
        results.push({
            bookId, name,
            chapters: chapterMatch ? chapterMatch[1] : '0',
            words: wordMatch ? wordMatch[1] + '万' : '0',
            status: (statusMatch ? statusMatch[1] : '') +
                    (signMatch ? ' · ' + signMatch[1] : ''),
        });
    }
    return results;
}"#;

pub const BOOK_PAGE_STATE_JS: &str = r#"() => {
    const body = document.body.innerText || '';
    const ids = [...new Set([...document.querySelectorAll('a[href*="/main/writer/"]')]
        .map(a => (a.getAttribute('href') || '')
            .match(/\/main\/writer\/(\d{10,})/)?.[1])
        .filter(Boolean))];
    return {
        url: location.href,
        body_len: body.length,
        shell: /我的小说|作品管理/.test(body),
        spinning: document.querySelectorAll(
            '[class*="skeleton"], [class*="loading"], [class*="spin"], '
            + '[class*="placeholder"], [class*="Skeleton"]').length > 0,
        cards: document.querySelectorAll('a[href*="chapter-manage/"]').length,
        ids,
        short_story: /短故事/.test(body),
        empty_hint: (body.match(/还没有作品|暂无作品|去创建|新建作品|创建作品/g) || [])
            .slice(0, 3),
    };
}"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookRow {
    #[serde(rename = "bookId")]
    pub book_id: String,
    pub name: String,
    pub chapters: String,
    pub words: String,
    pub status: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookPageState {
    #[serde(default)]
    pub url: String,
    #[serde(default, rename = "body_len")]
    pub body_len: usize,
    #[serde(default)]
    pub shell: bool,
    #[serde(default)]
    pub spinning: bool,
    #[serde(default)]
    pub cards: usize,
    #[serde(default)]
    pub ids: Vec<String>,
    #[serde(default, rename = "short_story")]
    pub short_story: bool,
    #[serde(default, rename = "empty_hint")]
    pub empty_hint: Vec<String>,
}

pub async fn read_book_list(page: &Page) -> Result<Vec<BookRow>, BrowserError> {
    page.evaluate(BOOKS_JS)
        .await
        .map_err(|err| BrowserError::Cdp(err.to_string()))?
        .into_value::<Vec<BookRow>>()
        .map_err(|err| BrowserError::Cdp(err.to_string()))
}

pub async fn read_book_page_state(page: &Page) -> Result<BookPageState, BrowserError> {
    page.evaluate(BOOK_PAGE_STATE_JS)
        .await
        .map_err(|err| BrowserError::Cdp(err.to_string()))?
        .into_value::<BookPageState>()
        .map_err(|err| BrowserError::Cdp(err.to_string()))
}

/// Poll until the sidebar shell rendered and no skeleton/spinner remains.
/// `ready == false` is a statement about page rendering, not about whether
/// the account has books; callers inspect `state.cards` and `read_book_list`.
pub async fn wait_book_list_ready(
    page: &Page,
    timeout: Duration,
    poll: Duration,
) -> Result<(bool, BookPageState), BrowserError> {
    let deadline = Instant::now() + timeout;
    loop {
        let state = read_book_page_state(page).await?;
        if state.shell && !state.spinning {
            return Ok((true, state));
        }
        if Instant::now() >= deadline {
            return Ok((false, state));
        }
        sleep(poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn book_page_state_deserializes_script_shape() {
        let value = serde_json::json!({
            "url": "https://fanqie.example/main/writer/book-manage",
            "body_len": 123,
            "shell": true,
            "spinning": false,
            "cards": 2,
            "ids": ["1234567890"],
            "short_story": false,
            "empty_hint": ["新建作品"]
        });
        let state: BookPageState = serde_json::from_value(value).expect("state");
        assert!(state.shell);
        assert!(!state.spinning);
        assert_eq!(state.cards, 2);
        assert_eq!(state.body_len, 123);
    }

    #[test]
    fn book_row_deserializes_script_shape() {
        let value = serde_json::json!({
            "bookId": "123456",
            "name": "我的小说",
            "chapters": "10",
            "words": "2.5万",
            "status": "连载中 · 已签约"
        });
        let row: BookRow = serde_json::from_value(value).expect("row");
        assert_eq!(row.book_id, "123456");
        assert_eq!(row.words, "2.5万");
    }
}
