const invoke = window.__TAURI__?.core?.invoke;
const output = document.getElementById("output");
const statusButton = document.getElementById("btn-status");
const smokeButton = document.getElementById("btn-smoke");
const clearButton = document.getElementById("btn-clear");

const fields = {
  version: document.getElementById("s-version"),
  target: document.getElementById("s-target"),
  data: document.getElementById("s-data"),
  config: document.getElementById("s-config"),
  browser: document.getElementById("s-browser"),
  profile: document.getElementById("s-profile"),
};

function setOutput(value) {
  output.textContent = typeof value === "string" ? value : JSON.stringify(value, null, 2);
}

function setField(element, value, className = "") {
  element.textContent = value || "—";
  element.className = className;
}

async function checkStatus() {
  if (!invoke) {
    setOutput("未检测到 Tauri IPC（请通过 Tauri 客户端运行，而不是直接打开 HTML）。");
    return;
  }
  statusButton.disabled = true;
  try {
    const status = await invoke("get_app_status");
    document.getElementById("version-pill").textContent = `v${status.appVersion}`;
    setField(fields.version, `v${status.appVersion}`);
    setField(fields.target, status.installerTarget);
    setField(fields.data, status.dataRoot);
    setField(fields.config, status.configPath);
    if (status.browserExecutable) {
      setField(fields.browser, status.browserExecutable, "ok");
    } else {
      setField(fields.browser, status.browserError || "未找到浏览器", "error");
    }
    setField(fields.profile, status.browserProfilesDir);
    setOutput(status);
  } catch (error) {
    setOutput(`检查运行环境失败：${error}`);
  } finally {
    statusButton.disabled = false;
  }
}

async function runSmoke() {
  if (!invoke) {
    setOutput("未检测到 Tauri IPC（请通过 Tauri 客户端运行，而不是直接打开 HTML）。");
    return;
  }
  smokeButton.disabled = true;
  setOutput("正在启动无头浏览器并执行 CDP/JS 检查…");
  try {
    const result = await invoke("browser_smoke");
    setOutput(result);
  } catch (error) {
    setOutput(`浏览器冒烟失败：${error}`);
  } finally {
    smokeButton.disabled = false;
  }
}

statusButton.addEventListener("click", checkStatus);
smokeButton.addEventListener("click", runSmoke);
clearButton.addEventListener("click", () => setOutput("点击「重新检查」或「运行浏览器冒烟」查看结果。"));

window.addEventListener("DOMContentLoaded", checkStatus);
