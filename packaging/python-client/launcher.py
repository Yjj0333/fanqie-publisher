"""Frozen entry point for the existing Python desktop client.

Used only by the PyInstaller build. The bundled Playwright browsers live next
to the frozen modules under ``_internal/ms-playwright``; setting the browser
path before importing Playwright keeps the installed app independent of any
Python or browser installation on the user's machine.
"""

from __future__ import annotations

import json
import os
import sys
import traceback
from pathlib import Path


def resource_dir() -> Path:
    if getattr(sys, "frozen", False):
        return Path(getattr(sys, "_MEIPASS", Path(sys.executable).parent))
    return Path(__file__).resolve().parent


base = resource_dir()
bundled_browsers = base / "ms-playwright"
if bundled_browsers.is_dir():
    os.environ.setdefault("PLAYWRIGHT_BROWSERS_PATH", str(bundled_browsers))
    os.environ.setdefault("PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD", "1")


def run_packaged_smoke() -> int:
    """Verify packaged Playwright + Chromium without opening a window."""
    result: dict[str, object] = {"ok": False}
    try:
        from playwright.sync_api import sync_playwright

        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(headless=True)
            page = browser.new_page()
            page.goto('data:text/html,<h1 id="t">ok</h1>')
            value = page.locator("#t").inner_text()
            browser.close()
        result = {
            "ok": value == "ok",
            "value": value,
            "browsersPath": os.environ.get("PLAYWRIGHT_BROWSERS_PATH"),
            "playwright": __import__("playwright").__file__,
        }
    except Exception as exc:  # noqa: BLE001 - smoke diagnostics must reach the file
        result = {
            "ok": False,
            "error": repr(exc),
            "trace": traceback.format_exc(),
            "browsersPath": os.environ.get("PLAYWRIGHT_BROWSERS_PATH"),
        }
    out = os.environ.get("FANQIE_SMOKE_OUT")
    if out:
        Path(out).write_text(
            json.dumps(result, ensure_ascii=False, indent=2),
            encoding="utf-8",
        )
    return 0 if result.get("ok") else 1


if os.environ.get("FANQIE_PACKAGED_SMOKE") == "1":
    raise SystemExit(run_packaged_smoke())


def main() -> int:
    import tkinter as tk
    from tkinter import messagebox

    import fanqie_gui

    fanqie_gui.setup_logging(fanqie_gui.UPLOAD_LOG_FILE)
    try:
        app = fanqie_gui.FanqieGUI()
        app.run()
    except Exception as exc:  # noqa: BLE001 - show a readable message in windowed mode
        try:
            root = tk.Tk()
            root.withdraw()
            messagebox.showerror(
                "启动异常",
                f"程序异常退出:\n{exc}\n\n详细日志: {fanqie_gui.UPLOAD_LOG_FILE}",
            )
            root.destroy()
        except Exception:
            pass
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
