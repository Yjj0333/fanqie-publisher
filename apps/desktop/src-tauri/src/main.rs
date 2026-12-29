#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use fanqie_browser::{
    find_browser_executable, profile_dir, BrowserOptions, BrowserSession, PageProbe,
};
use fanqie_core::{default_data_root, ConfigStore};
use serde::Serialize;
use std::fs;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppStatus {
    app_version: String,
    data_root: String,
    config_path: String,
    browser_profiles_dir: String,
    browser_executable: Option<String>,
    browser_error: Option<String>,
    installer_target: &'static str,
}

#[tauri::command]
fn get_app_status() -> AppStatus {
    let root = default_data_root("fanqie-publisher");
    let store = ConfigStore::new(&root);
    let (browser_executable, browser_error) = match find_browser_executable(None) {
        Ok(path) => (Some(path.to_string_lossy().into_owned()), None),
        Err(err) => (None, Some(err.to_string())),
    };
    AppStatus {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        data_root: root.to_string_lossy().into_owned(),
        config_path: store.config_path().to_string_lossy().into_owned(),
        browser_profiles_dir: profile_dir(&root, "default").to_string_lossy().into_owned(),
        browser_executable,
        browser_error,
        installer_target: "Windows x64 · NSIS",
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SmokeResult {
    ok: bool,
    executable: String,
    value: String,
    probe: PageProbe,
}

#[tauri::command]
async fn browser_smoke() -> Result<SmokeResult, String> {
    let profile = std::env::temp_dir().join(format!(
        "fanqie-desktop-smoke-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    let options = BrowserOptions {
        user_data_dir: Some(profile.clone()),
        ..Default::default()
    };
    let session = BrowserSession::launch(&options)
        .await
        .map_err(|err| err.to_string())?;
    let executable = session.executable().to_string_lossy().into_owned();
    let result = async {
        let page = session
            .new_page("data:text/html,<html><head><title>fanqie-desktop-smoke</title></head><body><h1 id='title'>ready</h1></body></html>")
            .await
            .map_err(|err| err.to_string())?;
        let value: String = page
            .evaluate("() => document.querySelector('#title').textContent")
            .await
            .map_err(|err| err.to_string())?
            .into_value()
            .map_err(|err| err.to_string())?;
        let probe = session.probe(&page).await.map_err(|err| err.to_string())?;
        Ok::<_, String>((value, probe))
    }
    .await;
    let close_result = session.close().await;
    let _ = fs::remove_dir_all(&profile);
    close_result.map_err(|err| err.to_string())?;
    let (value, probe) = result?;
    Ok(SmokeResult {
        ok: true,
        executable,
        value,
        probe,
    })
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![get_app_status, browser_smoke])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
