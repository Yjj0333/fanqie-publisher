use std::fs;
use std::path::Path;

use chromiumoxide::browser::Browser;
use chromiumoxide::cdp::browser_protocol::network::{
    Cookie, CookieParam, CookieSameSite, TimeSinceEpoch,
};
use chromiumoxide::page::Page;
use serde::{Deserialize, Serialize};

use crate::error::BrowserError;

fn default_expires() -> f64 {
    -1.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StorageCookie {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default = "default_path")]
    pub path: String,
    #[serde(default = "default_expires")]
    pub expires: f64,
    #[serde(default, rename = "httpOnly")]
    pub http_only: bool,
    #[serde(default)]
    pub secure: bool,
    #[serde(default, rename = "sameSite")]
    pub same_site: Option<String>,
}

fn default_path() -> String {
    "/".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageItem {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageOrigin {
    pub origin: String,
    #[serde(default, rename = "localStorage")]
    pub local_storage: Vec<StorageItem>,
}

/// Playwright-compatible storage state (`cookies` + `origins`). The Python
/// version's `.auth_*.json` files can be read and written in this shape.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StorageState {
    #[serde(default)]
    pub cookies: Vec<StorageCookie>,
    #[serde(default)]
    pub origins: Vec<StorageOrigin>,
}

pub fn load_storage_state(path: &Path) -> Result<StorageState, BrowserError> {
    let raw = fs::read_to_string(path)
        .map_err(|err| BrowserError::Storage(format!("读取 {} 失败：{err}", path.display())))?;
    serde_json::from_str(&raw)
        .map_err(|err| BrowserError::Storage(format!("解析 {} 失败：{err}", path.display())))
}

pub fn save_storage_state(path: &Path, state: &StorageState) -> Result<(), BrowserError> {
    let value = serde_json::to_value(state)?;
    fanqie_core::atomic_write_json(path, &value)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn parse_same_site(value: &str) -> CookieSameSite {
    match value.to_ascii_lowercase().as_str() {
        "strict" => CookieSameSite::Strict,
        "none" => CookieSameSite::None,
        _ => CookieSameSite::Lax,
    }
}

fn same_site_name(value: &CookieSameSite) -> &'static str {
    match value {
        CookieSameSite::Strict => "Strict",
        CookieSameSite::Lax => "Lax",
        CookieSameSite::None => "None",
    }
}

fn cookie_to_param(cookie: &StorageCookie) -> Result<CookieParam, BrowserError> {
    let mut builder = CookieParam::builder()
        .name(cookie.name.clone())
        .value(cookie.value.clone())
        .domain(cookie.domain.clone())
        .path(cookie.path.clone())
        .secure(cookie.secure)
        .http_only(cookie.http_only);
    if cookie.expires > 0.0 {
        builder = builder.expires(TimeSinceEpoch::new(cookie.expires));
    }
    if let Some(same_site) = cookie.same_site.as_deref() {
        builder = builder.same_site(parse_same_site(same_site));
    }
    builder
        .build()
        .map_err(|err| BrowserError::Storage(format!("无效 Cookie：{err}")))
}

pub fn export_cookies(cookies: &[Cookie]) -> Vec<StorageCookie> {
    cookies
        .iter()
        .map(|cookie| StorageCookie {
            name: cookie.name.clone(),
            value: cookie.value.clone(),
            domain: cookie.domain.clone(),
            path: cookie.path.clone(),
            expires: if cookie.session { -1.0 } else { cookie.expires },
            http_only: cookie.http_only,
            secure: cookie.secure,
            same_site: cookie
                .same_site
                .as_ref()
                .map(same_site_name)
                .map(str::to_string),
        })
        .collect()
}

pub async fn apply_storage_state(
    browser: &Browser,
    state: &StorageState,
) -> Result<(), BrowserError> {
    let params = state
        .cookies
        .iter()
        .map(cookie_to_param)
        .collect::<Result<Vec<_>, _>>()?;
    if !params.is_empty() {
        browser
            .set_cookies(params)
            .await
            .map_err(|err| BrowserError::Cdp(err.to_string()))?;
    }
    Ok(())
}

/// Capture `{origin, localStorage}` from the page currently on a normal web
/// origin. Returns `None` for `about:blank`/opaque origins.
pub async fn capture_local_storage(page: &Page) -> Result<Option<StorageOrigin>, BrowserError> {
    let value: serde_json::Value = page
        .evaluate(
            "() => { const o = location.origin; if (!o || o === 'null') return null; return {origin: o, localStorage: Object.entries(localStorage).map(([name, value]) => ({name, value}))}; }",
        )
        .await
        .map_err(|err| BrowserError::Cdp(err.to_string()))?
        .into_value()
        .map_err(|err| BrowserError::Cdp(err.to_string()))?;
    if value.is_null() {
        return Ok(None);
    }
    serde_json::from_value(value)
        .map(Some)
        .map_err(|err| BrowserError::Storage(format!("读取 localStorage 失败：{err}")))
}

/// Apply one saved origin's localStorage entries. Returns false when the page
/// is on a different origin, which is not an error (caller navigates first).
pub async fn apply_local_storage(
    page: &Page,
    origin: &StorageOrigin,
) -> Result<bool, BrowserError> {
    let payload = serde_json::to_string(origin)?;
    let expression = format!(
        "(() => {{ const data = {payload}; if (location.origin !== data.origin) return false; for (const item of data.localStorage || []) localStorage.setItem(item.name, item.value); return true; }})()"
    );
    page.evaluate_expression(expression)
        .await
        .map_err(|err| BrowserError::Cdp(err.to_string()))?
        .into_value::<bool>()
        .map_err(|err| BrowserError::Cdp(err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playwright_storage_state_round_trips() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(".auth_state.json");
        let state = StorageState {
            cookies: vec![StorageCookie {
                name: "session".to_string(),
                value: "abc".to_string(),
                domain: ".fanqienovel.com".to_string(),
                path: "/".to_string(),
                expires: 1_900_000_000.0,
                http_only: true,
                secure: true,
                same_site: Some("Lax".to_string()),
            }],
            origins: vec![StorageOrigin {
                origin: "https://fanqienovel.com".to_string(),
                local_storage: vec![StorageItem {
                    name: "k".to_string(),
                    value: "v".to_string(),
                }],
            }],
        };
        save_storage_state(&path, &state).expect("save");
        let loaded = load_storage_state(&path).expect("load");
        assert_eq!(loaded, state);
        let param = cookie_to_param(&state.cookies[0]).expect("param");
        assert_eq!(param.name, "session");
        assert_eq!(param.domain.as_deref(), Some(".fanqienovel.com"));
    }
}
