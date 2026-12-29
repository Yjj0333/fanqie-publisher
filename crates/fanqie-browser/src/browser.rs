use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::page::Page;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

use crate::error::BrowserError;
use crate::storage::{
    apply_local_storage, apply_storage_state as apply_state, capture_local_storage, export_cookies,
    load_storage_state as read_storage_state, save_storage_state, StorageState,
};

pub const FANQIE_BASE_URL: &str = "https://fanqienovel.com";
pub const FANQIE_ZONE_URL: &str = "https://fanqienovel.com/writer/zone/";
pub const FANQIE_BOOK_MANAGE_URL: &str = "https://fanqienovel.com/main/writer/book-manage";
pub const FANQIE_LOGIN_URL: &str = "https://fanqienovel.com/main/writer/login";

#[derive(Debug, Clone)]
pub struct BrowserOptions {
    pub executable: Option<PathBuf>,
    pub headless: bool,
    pub user_data_dir: Option<PathBuf>,
    pub window_size: (u32, u32),
    pub launch_timeout: Duration,
    pub request_timeout: Duration,
    pub args: Vec<String>,
}

impl Default for BrowserOptions {
    fn default() -> Self {
        Self {
            executable: None,
            headless: true,
            user_data_dir: None,
            window_size: (1440, 900),
            launch_timeout: Duration::from_secs(30),
            request_timeout: Duration::from_secs(30),
            args: Vec::new(),
        }
    }
}

/// Candidate browser paths, in preference order. An explicit
/// `FANQIE_BROWSER` environment variable is checked before this list.
pub fn browser_candidates() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        for path in [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ] {
            candidates.push(PathBuf::from(path));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let local = PathBuf::from(local);
            candidates.push(local.join(r"Google\Chrome\Application\chrome.exe"));
            candidates.push(local.join(r"Chromium\Application\chrome.exe"));
            let playwright = local.join("ms-playwright");
            if let Ok(entries) = fs::read_dir(&playwright) {
                let mut dirs: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
                dirs.sort();
                dirs.reverse();
                for dir in dirs {
                    let name = dir
                        .file_name()
                        .map(|value| value.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if !name.starts_with("chromium-") {
                        continue;
                    }
                    for relative in [
                        r"chrome-win64\chrome.exe",
                        r"chrome-win\chrome.exe",
                        r"chrome-headless-shell-win64\chrome-headless-shell.exe",
                    ] {
                        candidates.push(dir.join(relative));
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        for path in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ] {
            candidates.push(PathBuf::from(path));
        }
        if let Some(home) = std::env::var_os("HOME") {
            let cache = PathBuf::from(home).join("Library/Caches/ms-playwright");
            if let Ok(entries) = fs::read_dir(cache) {
                for entry in entries.flatten() {
                    let dir = entry.path();
                    if dir
                        .file_name()
                        .map(|value| value.to_string_lossy().starts_with("chromium-"))
                        .unwrap_or(false)
                    {
                        candidates
                            .push(dir.join("chrome-mac/Chromium.app/Contents/MacOS/Chromium"));
                    }
                }
            }
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for command in [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
        ] {
            if let Some(path) = find_in_path(command) {
                candidates.push(path);
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            let cache = PathBuf::from(home).join(".cache/ms-playwright");
            if let Ok(entries) = fs::read_dir(cache) {
                for entry in entries.flatten() {
                    let dir = entry.path();
                    if dir
                        .file_name()
                        .map(|value| value.to_string_lossy().starts_with("chromium-"))
                        .unwrap_or(false)
                    {
                        candidates.push(dir.join("chrome-linux/chrome"));
                    }
                }
            }
        }
    }

    candidates
}

#[cfg(all(unix, not(target_os = "macos")))]
fn find_in_path(command: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(command))
        .find(|candidate| candidate.is_file())
}

pub fn find_browser_executable(explicit: Option<&Path>) -> Result<PathBuf, BrowserError> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        return Err(BrowserError::BrowserNotFound(format!(
            "指定的浏览器不存在：{}",
            path.display()
        )));
    }
    if let Some(env_path) = std::env::var_os("FANQIE_BROWSER") {
        let path = PathBuf::from(env_path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(BrowserError::BrowserNotFound(format!(
            "环境变量 FANQIE_BROWSER 指向的文件不存在：{}",
            path.display()
        )));
    }
    let candidates = browser_candidates();
    if let Some(found) = candidates.iter().find(|path| path.is_file()) {
        return Ok(found.clone());
    }
    let checked = candidates
        .iter()
        .take(6)
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join("；");
    Err(BrowserError::BrowserNotFound(format!(
        "未找到 Edge/Chrome/Chromium。可通过 --executable 或 FANQIE_BROWSER 指定。已检查：{checked}"
    )))
}

/// Per-account browser profile directory. Account names are sanitized so a
/// crafted name cannot escape the profiles root.
pub fn profile_dir(root: &Path, account: &str) -> PathBuf {
    let name = fanqie_core::sanitize_account_name(account);
    let name = if name.is_empty() {
        "default".to_string()
    } else {
        name
    };
    root.join("browser-profiles").join(name)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageProbe {
    pub url: String,
    pub title: String,
    #[serde(rename = "readyState")]
    pub ready_state: String,
    #[serde(rename = "bodyPreview", default)]
    pub body_preview: String,
    #[serde(rename = "hasLoginPrompt", default)]
    pub has_login_prompt: bool,
    #[serde(rename = "hasWorkspaceHint", default)]
    pub has_workspace_hint: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginWait {
    pub logged_in: bool,
    pub state: String,
    pub probe: PageProbe,
}

pub fn is_login_url(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.ends_with("/login") || path.contains("/login/")
}

/// Conservative login classification for a page probe.
///
/// The public writer-zone page is reachable without login and contains
/// "立即登录"/"请登录"; a book-manage shell can be empty until its SPA renders.
/// Returning "unknown" for an unrecognized page is safer than claiming login.
pub fn classify_login_probe(probe: &PageProbe) -> &'static str {
    if is_login_url(&probe.url) {
        return "logged_out";
    }
    if probe.has_login_prompt
        || probe.body_preview.contains("立即登录")
        || probe.body_preview.contains("请登录")
    {
        return "logged_out";
    }
    if probe.has_workspace_hint
        || probe.body_preview.contains("作品管理")
        || probe.body_preview.contains("章节管理")
        || probe.body_preview.contains("我的作品")
    {
        return "logged_in";
    }
    "unknown"
}

pub struct BrowserSession {
    browser: Browser,
    handler: JoinHandle<()>,
    executable: PathBuf,
}

impl BrowserSession {
    pub async fn launch(options: &BrowserOptions) -> Result<Self, BrowserError> {
        let executable = find_browser_executable(options.executable.as_deref())?;
        if let Some(profile) = &options.user_data_dir {
            fs::create_dir_all(profile)?;
        }

        let mut builder = BrowserConfig::builder()
            .chrome_executable(&executable)
            .window_size(options.window_size.0, options.window_size.1)
            .launch_timeout(options.launch_timeout)
            .request_timeout(options.request_timeout);
        if let Some(profile) = &options.user_data_dir {
            builder = builder.user_data_dir(profile);
        }
        if options.headless {
            builder = builder.new_headless_mode();
        } else {
            builder = builder.with_head();
        }
        for arg in [
            "--lang=zh-CN",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-popup-blocking",
            "--disable-features=msEdgeFirstRunExperience",
        ] {
            builder = builder.arg(arg);
        }
        for arg in &options.args {
            builder = builder.arg(arg.clone());
        }

        let config = builder.build().map_err(BrowserError::Launch)?;
        let (browser, mut handler) = Browser::launch(config)
            .await
            .map_err(|err| BrowserError::Launch(err.to_string()))?;
        let handle = tokio::spawn(async move {
            while let Some(event) = handler.next().await {
                if event.is_err() {
                    break;
                }
            }
        });

        Ok(Self {
            browser,
            handler: handle,
            executable,
        })
    }

    pub fn executable(&self) -> &Path {
        &self.executable
    }

    pub fn browser(&self) -> &Browser {
        &self.browser
    }

    pub async fn new_page(&self, url: &str) -> Result<Page, BrowserError> {
        self.browser
            .new_page(url)
            .await
            .map_err(|err| BrowserError::Cdp(err.to_string()))
    }

    pub async fn navigate(&self, page: &Page, url: &str) -> Result<(), BrowserError> {
        if let Err(err) = page.goto(url).await {
            // CDP's Page.navigate can time out while the renderer is already
            // committing the navigation. As in the Python version, treat the
            // final URL as the truth over a slow navigation acknowledgement.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            loop {
                match self.probe(page).await {
                    Ok(probe) if !probe.url.is_empty() && probe.url != "about:blank" => {
                        break;
                    }
                    Ok(_) if tokio::time::Instant::now() < deadline => {
                        sleep(Duration::from_millis(300)).await;
                    }
                    Ok(probe) => {
                        return Err(BrowserError::Cdp(format!(
                            "goto {url} 失败（{err}），当前仍为 {}",
                            probe.url
                        )))
                    }
                    Err(probe_err) if tokio::time::Instant::now() >= deadline => {
                        return Err(BrowserError::Cdp(format!(
                            "goto {url} 失败（{err}），读取当前页也失败（{probe_err}）"
                        )))
                    }
                    Err(_) => sleep(Duration::from_millis(300)).await,
                }
            }
        }
        self.wait_document_ready(page, Duration::from_secs(20))
            .await
    }

    pub async fn wait_document_ready(
        &self,
        page: &Page,
        limit: Duration,
    ) -> Result<(), BrowserError> {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            let state: String = page
                .evaluate("() => document.readyState")
                .await
                .map_err(|err| BrowserError::Cdp(format!("读取 readyState 失败：{err}")))?
                .into_value()
                .map_err(|err| BrowserError::Cdp(err.to_string()))?;
            if state == "interactive" || state == "complete" {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(BrowserError::Timeout(format!(
                    "等待 document.readyState 超时（当前 {state}）"
                )));
            }
            sleep(Duration::from_millis(200)).await;
        }
    }

    pub async fn probe(&self, page: &Page) -> Result<PageProbe, BrowserError> {
        page.evaluate(
            "() => { const text = document.body ? document.body.innerText : ''; return {url: location.href, title: document.title, readyState: document.readyState, bodyPreview: text.slice(0, 400), hasLoginPrompt: text.includes('立即登录') || text.includes('请登录'), hasWorkspaceHint: text.includes('作品管理') || text.includes('章节管理') || text.includes('我的作品')}; }",
        )
        .await
        .map_err(|err| BrowserError::Cdp(err.to_string()))?
        .into_value::<PageProbe>()
        .map_err(|err| BrowserError::Cdp(err.to_string()))
    }

    /// Poll until the page is classified as logged in, or return the last
    /// probe when the timeout expires. The caller decides whether a timeout
    /// is an error; no credentials are inspected here.
    pub async fn wait_for_login(
        &self,
        page: &Page,
        limit: Duration,
        poll: Duration,
    ) -> Result<LoginWait, BrowserError> {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            let probe = match self.probe(page).await {
                Ok(probe) => probe,
                Err(err) => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(err);
                    }
                    sleep(poll).await;
                    continue;
                }
            };
            let state = classify_login_probe(&probe);
            if state == "logged_in" {
                return Ok(LoginWait {
                    logged_in: true,
                    state: state.to_string(),
                    probe,
                });
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(LoginWait {
                    logged_in: false,
                    state: state.to_string(),
                    probe,
                });
            }
            sleep(poll).await;
        }
    }

    pub async fn save_storage_state(
        &self,
        path: &Path,
        page: Option<&Page>,
    ) -> Result<StorageState, BrowserError> {
        let state = self.capture_storage_state(page).await?;
        save_storage_state(path, &state)?;
        Ok(state)
    }

    pub async fn capture_storage_state(
        &self,
        page: Option<&Page>,
    ) -> Result<StorageState, BrowserError> {
        let cookies = self
            .browser
            .get_cookies()
            .await
            .map_err(|err| BrowserError::Cdp(err.to_string()))?;
        let mut state = StorageState {
            cookies: export_cookies(&cookies),
            origins: Vec::new(),
        };
        if let Some(page) = page {
            if let Some(origin) = capture_local_storage(page).await? {
                state.origins.push(origin);
            }
        }
        Ok(state)
    }

    pub async fn load_storage_state(&self, path: &Path) -> Result<StorageState, BrowserError> {
        let state = read_storage_state(path)?;
        apply_state(&self.browser, &state).await?;
        Ok(state)
    }

    pub async fn apply_local_storage(
        &self,
        page: &Page,
        state: &StorageState,
    ) -> Result<usize, BrowserError> {
        let mut applied = 0usize;
        for origin in &state.origins {
            if apply_local_storage(page, origin).await? {
                applied += 1;
            }
        }
        Ok(applied)
    }

    pub async fn close(mut self) -> Result<(), BrowserError> {
        let result = timeout(Duration::from_secs(30), self.browser.close()).await;
        self.handler.abort();
        match result {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(err)) => Err(BrowserError::Cdp(err.to_string())),
            Err(_) => Err(BrowserError::Timeout(
                "关闭浏览器超过 30 秒未完成".to_string(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(url: &str, login: bool, workspace: bool) -> PageProbe {
        PageProbe {
            url: url.to_string(),
            title: String::new(),
            ready_state: "complete".to_string(),
            body_preview: String::new(),
            has_login_prompt: login,
            has_workspace_hint: workspace,
        }
    }

    #[test]
    fn login_classification_is_conservative() {
        assert_eq!(
            classify_login_probe(&probe("https://fanqienovel.com/login", false, false)),
            "logged_out"
        );
        assert_eq!(
            classify_login_probe(&probe("https://fanqienovel.com/writer/zone/", true, false)),
            "logged_out"
        );
        assert_eq!(
            classify_login_probe(&probe(
                "https://fanqienovel.com/main/writer/book-manage",
                false,
                true
            )),
            "logged_in"
        );
        assert_eq!(
            classify_login_probe(&probe(
                "https://fanqienovel.com/main/writer/book-manage",
                false,
                false
            )),
            "unknown"
        );
    }
}
