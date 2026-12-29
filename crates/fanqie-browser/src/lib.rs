//! Chromium/Edge automation over CDP.
//!
//! This crate owns only the browser process, pages, navigation, JavaScript
//! evaluation and Playwright-compatible storage state. Platform-specific DOM
//! logic belongs in higher layers.

mod browser;
mod error;
mod platform;
mod storage;

pub use browser::{
    browser_candidates, classify_login_probe, find_browser_executable, is_login_url, profile_dir,
    BrowserOptions, BrowserSession, LoginWait, PageProbe, FANQIE_BASE_URL, FANQIE_BOOK_MANAGE_URL,
    FANQIE_LOGIN_URL, FANQIE_ZONE_URL,
};
pub use error::BrowserError;
pub use platform::{
    read_book_list, read_book_page_state, wait_book_list_ready, BookPageState, BookRow, BOOKS_JS,
    BOOK_PAGE_STATE_JS,
};
pub use storage::{
    apply_local_storage, capture_local_storage, export_cookies, load_storage_state,
    save_storage_state, StorageCookie, StorageItem, StorageOrigin, StorageState,
};
