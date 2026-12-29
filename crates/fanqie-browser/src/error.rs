use thiserror::Error;

#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("找不到可用的 Chromium/Edge 浏览器：{0}")]
    BrowserNotFound(String),
    #[error("浏览器启动失败：{0}")]
    Launch(String),
    #[error("浏览器操作失败：{0}")]
    Cdp(String),
    #[error("浏览器操作超时：{0}")]
    Timeout(String),
    #[error("登录态文件错误：{0}")]
    Storage(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
