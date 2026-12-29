use std::fs;
use std::time::Duration;

use fanqie_browser::{read_book_list, read_book_page_state, BrowserOptions, BrowserSession};

#[tokio::test]
#[ignore = "requires a local Chromium/Edge browser"]
async fn launches_headless_evaluates_js_and_closes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let options = BrowserOptions {
        user_data_dir: Some(dir.path().join("profile")),
        ..Default::default()
    };
    let session = BrowserSession::launch(&options)
        .await
        .expect("launch browser");
    let page = session
        .new_page("data:text/html,<html><body><h1 id='title'>ready</h1></body></html>")
        .await
        .expect("new page");
    let value: String = page
        .evaluate("() => document.querySelector('#title').textContent")
        .await
        .expect("evaluate")
        .into_value()
        .expect("value");
    assert_eq!(value, "ready");

    let probe = session.probe(&page).await.expect("probe page");
    assert!(probe.url.starts_with("data:text/html"), "{probe:?}");
    assert_eq!(probe.ready_state, "complete");

    let html_path = dir.path().join("book-list.html");
    fs::write(
        &html_path,
        "<html><body><div><a href=\"/main/writer/chapter-manage/123456&%E4%B9%A6%E5%90%8D\">封面</a><p>这是一段足够长的作品简介用来让容器文本长度超过三十个字符 连载中 已签约 共 10章 2.5万字</p></div><a href=\"/main/writer/1234567890\">作品管理</a></body></html>",
    )
    .expect("write fixture");
    let url = url::Url::from_file_path(&html_path)
        .expect("file url")
        .to_string();
    session
        .navigate(&page, &url)
        .await
        .expect("navigate fixture");
    let books = read_book_list(&page).await.expect("read books");
    assert_eq!(books.len(), 1);
    assert_eq!(books[0].book_id, "123456");
    assert_eq!(books[0].name, "书名");
    assert_eq!(books[0].chapters, "10");
    assert_eq!(books[0].words, "2.5万");
    assert_eq!(books[0].status, "连载中 · 已签约");
    let state = read_book_page_state(&page).await.expect("page state");
    assert!(state.shell, "{state:?}");
    assert!(!state.spinning);
    assert_eq!(state.cards, 1);
    assert_eq!(state.ids, vec!["1234567890".to_string()]);

    let login_html = dir.path().join("login.html");
    fs::write(
        &login_html,
        "<html><body><div id='app'>请登录</div><script>setTimeout(() => { document.getElementById('app').innerHTML = '<a href=\"/main/writer/chapter-manage/123456\">作品管理</a>'; }, 250);</script></body></html>",
    )
    .expect("write login fixture");
    let login_url = url::Url::from_file_path(&login_html)
        .expect("login file url")
        .to_string();
    session
        .navigate(&page, &login_url)
        .await
        .expect("navigate login fixture");
    let waited = session
        .wait_for_login(&page, Duration::from_secs(5), Duration::from_millis(100))
        .await
        .expect("wait for login");
    assert!(waited.logged_in, "{waited:?}");
    assert_eq!(waited.state, "logged_in");
    assert!(waited.probe.has_workspace_hint);

    let logged_out_html = dir.path().join("logged-out.html");
    fs::write(&logged_out_html, "<html><body>请登录</body></html>")
        .expect("write logged-out fixture");
    let logged_out_url = url::Url::from_file_path(&logged_out_html)
        .expect("logged-out file url")
        .to_string();
    session
        .navigate(&page, &logged_out_url)
        .await
        .expect("navigate logout fixture");
    let waited = session
        .wait_for_login(&page, Duration::from_millis(200), Duration::from_millis(50))
        .await
        .expect("wait timeout");
    assert!(!waited.logged_in, "{waited:?}");
    assert_eq!(waited.state, "logged_out");

    session.close().await.expect("close browser");
}
