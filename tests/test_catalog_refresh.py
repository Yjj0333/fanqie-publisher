"""离线复现刷新作品空列表、卷内排序键和扫描日志。"""
import asyncio
import io
import logging
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import AsyncMock, Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import fanqie_ext as ext
import fanqie_gui as gui
import fanqie_upload as core


def row(number, index, vid="1"):
    return dict(item_id=f"item{number}", index=index, title=f"第{number}章 测试",
                display_status=1, volume_id=vid)


def volume(vid, slot, count):
    return dict(volume_id=vid, volume_name=f"卷{vid}", index=slot, item_count=count)


class RefreshTests(unittest.IsolatedAsyncioTestCase):
    async def test_long_numeric_volume_id_does_not_round(self):
        page = AsyncMock()
        page.evaluate.return_value = (
            '{"data":{"volume_list":[{"volume_id":7612345678912345678,"index":"3"}]}}')
        volumes = await core.fetch_volume_list(page, "url")
        self.assertEqual(volumes[0]["volume_id"], "7612345678912345678")
        self.assertEqual(volumes[0]["index"], 3)

    async def test_invalid_volume_list_does_not_qualify_as_a_full_book(self):
        page = AsyncMock()
        for vols in [
            [volume("1", 1, 0), volume("2", 1, 0)],
            [volume("1", 1, 0), volume("1", 2, 0)],
            [volume("1", 1, 0), dict(volume_id="2", item_count=0)],
            [volume("1", False, 0)], [None],
        ]:
            page.evaluate.return_value = {"data": {"volume_list": vols}}
            with self.subTest(volumes=vols), self.assertRaises(RuntimeError):
                await core.fetch_volume_list(page, "url")

    def test_log_masks_signed_urls_and_cookie_headers(self):
        record = core.logger.makeRecord(
            "fanqie", logging.ERROR, "", 0,
            "读取失败 https://x/api/list?token=secret\nCookie: session=secret\nAuthorization: secret",
            (), None)
        output = core.OperationFormatter().format(record)
        self.assertIn("https://x/api/list", output)
        self.assertNotIn("secret", output)
        record.msg = "Cookie: session=secret\n  - set-cookie: other=secret\n  Authorization: Bearer secret"
        output = core.OperationFormatter("%(asctime)s [%(levelname)s] %(message)s").format(record)
        self.assertEqual(output.count("[已隐藏]"), 3)
        self.assertNotIn("secret", output)

    async def test_slow_book_cards(self):
        books = [dict(bookId="book", name="示例")]
        page = AsyncMock()
        page.evaluate.side_effect = [{"shell": True}, [], {"shell": True}, books]
        result, ready, _ = await core.read_book_list(page)
        self.assertTrue(ready)
        self.assertEqual(result, books)
        page.wait_for_timeout.assert_awaited_once()

    async def test_spinner_returning_during_grace_period_is_not_an_empty_account(self):
        page = AsyncMock()
        page.evaluate.side_effect = [{"shell": True}, []] + [{"shell": True, "spinning": True}, []] * 4
        books, ready, _ = await core.read_book_list(page)
        self.assertFalse(ready)
        self.assertFalse(books)
        self.assertEqual(page.wait_for_timeout.await_count, 4)

    async def test_empty_book_list_captures_screenshot_without_awaiting_a_string(self):
        app = gui.FanqieGUI.__new__(gui.FanqieGUI)
        app._login_in_progress = False
        app._require_login = lambda: True
        app.btn_books, app.btn_login, app.cmb_account = Mock(), Mock(), Mock()
        app._after, app.worker, app._ensure_browser = Mock(), Mock(), AsyncMock()
        page = app._ensure_browser.return_value.new_page.return_value
        page.url = "https://example.invalid"
        for ready, error, shot_error in [(True, "__EMPTY__", None),
                                         (False, "__PAGE_TIMEOUT__", OSError("只读"))]:
            app._books_loading = False
            page.screenshot.reset_mock()
            page.screenshot.side_effect = shot_error
            with patch.object(gui, "read_book_list", return_value=([], ready, {"cards": 1})), \
                    patch.object(gui, "goto_with_login_retry", return_value=True), \
                    patch.object(gui, "get_browser_timeout", return_value=1000):
                app._on_refresh_books()
                await app.worker.submit.call_args.args[0]
            page.screenshot.assert_awaited_once()
            callback = app._after.call_args.args
            self.assertEqual(callback[3], error)
            self.assertEqual("error_booklist_empty_" in callback[4], shot_error is None)

    async def test_real_reader_multi_volume_filter_and_delete_preview(self):
        # 第一卷从零起，第二卷在删卷后占槽位 2 且键有空洞。接口按位置倒序。
        page = Mock(wait_for_timeout=AsyncMock(), evaluate=AsyncMock())
        url = "https://x/api/chapter/chapter_list?book_id=b&volume_id=1"
        volumes = [volume("1", 1, None), volume("3", 3, 2)]
        first = [row(2, "1"), row(1, "0")]
        last = [row(4, 20009, "3"), row(3, 20004, "3")]

        async def navigate(*_):
            for path in (url, "https://x/api/volume/volume_list?book_id=b"):
                page.on.call_args.args[1](Mock(url=path))
            return True

        async def evaluate(script, addr):
            if script == core._FETCH_ITEMS_JS:
                items = first if "volume_id=1" in addr else last
                return {"items": [dict(x) for x in items], "total": 2}
            return {"data": {"volume_list": [dict(v) for v in volumes]}}

        page.evaluate.side_effect = evaluate
        with patch.object(core, "goto_with_login_retry", side_effect=navigate), \
                patch.object(core, "select_volume", return_value=True), \
                patch.object(ext, "_find_and_delete_row_in_current_volume",
                             return_value=("ready", "")) as probe:
            data = await core.read_chapter_catalog(page, "b")
            self.assertEqual([r["pos"] for r in data.rows], [1, 2, 3, 4])
            self.assertEqual([r["index"] for r in data.items], [0, 1, 20004, 20009])
            self.assertIsNotNone(data.snapshot)
            kept, _ = core.filter_existing_chapters(
                data, [(str(i), "测试", "") for i in range(1, 6)], is_draft=False)
            self.assertEqual(kept, [4])
            result = await ext.delete_chapters_on_manage_page(
                page, "b", all_chapters=True, expected_snapshot=data.snapshot, dry_run=True)
            self.assertEqual([r["pos"] for r in result["matched"]], [4, 3, 2, 1])
            probe.assert_awaited_once()
            self.assertTrue(probe.await_args.kwargs["preview_only"])

    async def test_refresh_replaces_incomplete_result_without_merging(self):
        partial = ([dict(row(1, 1), item_id="stale")], "", [volume("1", 1, 2)])
        complete = ([row(1, 1), row(2, 2)], "", [volume("1", 1, 2)])
        for second in (partial, complete):
            with patch.object(core, "fetch_chapter_items", side_effect=[partial, second]) as read:
                catalog = await core.read_chapter_catalog(AsyncMock(), "b")
            self.assertEqual(read.await_count, 2)
            if second is partial:
                self.assertIn("报告 2 章，实际读到 1 章", catalog.summary())
                self.assertIsNone(catalog.snapshot)
            else:
                self.assertEqual([r["item_id"] for r in catalog.rows], ["item1", "item2"])
                self.assertIsNotNone(catalog.snapshot)

    async def test_deleted_prefix_and_non_adjacent_volumes(self):
        # 2026-12-26 只读核验的目录结构。仅保留卷序号、章数与排序值，替换所有标题和 ID。
        layout = [(1, 30, 46), (11, 35, 100001), (12, 35, 110001),
                  (13, 35, 120001), (14, 21, 130001)]
        vols, responses = [], []
        offset = 0
        for slot, count, start in layout:
            vid = str(slot)
            vols.append(volume(vid, str(slot), str(count)))
            rows = [dict(row(offset + i + 1, start + i, vid), display_status=core.DISPLAY_PENDING)
                    for i in reversed(range(count))]
            responses.append({"items": rows, "total": count})
            offset += count
        page = Mock(wait_for_timeout=AsyncMock(), evaluate=AsyncMock())
        page.evaluate.side_effect = [{"data": {"volume_list": vols}}, *responses]

        async def navigate(*_):
            callback = page.on.call_args.args[1]
            callback(Mock(url="https://x/api/chapter/chapter_list?book_id=b&volume_id=14"))
            callback(Mock(url="https://x/api/volume/volume_list?book_id=b"))
            return True

        with patch.object(core, "goto_with_login_retry", side_effect=navigate), \
                self.assertLogs(core.logger, "INFO") as logs:
            data = await core.read_chapter_catalog(page, "b")
        self.assertIsNotNone(data.snapshot)
        self.assertEqual([r["pos"] for r in data.rows], list(range(1, 157)))
        self.assertEqual([r["chapterNum"] for r in data.rows], list(range(1, 157)))
        self.assertEqual(data.items[0]["index"], 46)
        self.assertEqual(data.items[30]["index"], 100001)
        self.assertIn("待发布 156 章", "\n".join(logs.output))
        keep, _ = core.filter_existing_chapters(
            data, [(str(i), "测试", "") for i in range(1, 161)], is_draft=False)
        self.assertEqual(keep, [156, 157, 158, 159])

    async def test_volume_from_another_book_is_rejected_before_reading_chapters(self):
        page = Mock(wait_for_timeout=AsyncMock(), evaluate=AsyncMock())

        async def navigate(*_):
            callback = page.on.call_args.args[1]
            callback(Mock(url="https://x/api/chapter/chapter_list?volume_id=1"))
            callback(Mock(url="https://x/api/volume/volume_list"))
            return True

        page.evaluate.return_value = {"data": {"volume_list": [
            dict(volume("1", 1, 0), book_id="other")]}}
        with patch.object(core, "goto_with_login_retry", side_effect=navigate), \
                self.assertRaisesRegex(RuntimeError, "其他作品"):
            await core.read_chapter_catalog(page, "b")
        self.assertEqual(page.evaluate.await_count, 2)
        self.assertEqual(page.remove_listener.call_count, 2)

    def test_inconsistent_keys_or_counts_cannot_be_ranked(self):
        for entries, total in [([row(1, 1), row(2, 3)], None),
                               ([row(1, 46, ""), row(2, 47)], 2),
                               ([row(1, 46), row(1, 47)], 2),
                               ([row(1, 46)], True),
                               ([row(1, 0), row(2, 0)], 2),
                               ([row(1, 0), row(2, 1, "other")], 2),
                               ([row(1, 1), row(2, 2)], 3),
                               ([row(1, 0), row(2, 2), row(3, 1)], 3)]:
            with self.subTest(entries=entries), self.assertRaises(RuntimeError):
                core._verified_volume_positions(volume("1", 1, len(entries)),
                    [dict(r, pos=r["index"]) for r in entries], total, 0)

    def test_specific_failure_details(self):
        for rows, vols, reason in [
            ([row(1, 1)], [], "未取得分卷清单"),
            ([row(1, 1)], [volume("1", 1, None)], "没有返回本卷总数"),
            ([dict(row(1, 1), item_id="")], [volume("1", 1, 1)], "缺少章节 ID"),
            ([row(1, 1), row(1, 2)], [volume("1", 1, 2)], "不同的章节 ID"),
            ([row(1, 1), row(2, 3)], [volume("1", 1, 2)], "预期位置 2")]:
            catalog = core.ChapterCatalog("b", rows, vols)
            with self.subTest(reason=reason), self.assertRaisesRegex(ValueError, reason):
                catalog.require_for_upload()

    async def test_log_covers_manual_scan_and_worker_without_duplicates(self):
        app = gui.FanqieGUI.__new__(gui.FanqieGUI)
        app.root, app.txt_log = Mock(), Mock()
        app._log_handler = None
        app._login_in_progress = app.uploading = False
        app._catalog_request = None
        app._needs_chapter_list = lambda: True
        app.mode_var, app.dir_var = Mock(), Mock()
        app.mode_var.get.return_value = "publish"
        app._current_book_id = lambda: "b"
        app._fetch_last_publish, app._apply_date_filter = Mock(), Mock()
        file_log = io.StringIO()
        sink = logging.StreamHandler(file_log)
        core.logger.addHandler(sink)
        old_level = core.logger.level
        try:
            app._install_log_handler()
            app._install_log_handler()
            with TemporaryDirectory() as tmp:
                app.dir_var.get.return_value = tmp
                (Path(tmp) / "1.md").write_text("# 第1章 示例\n不应记录的正文", encoding="utf-8")
                app._reload_chapters(refresh_platform=True)
            app._fetch_last_publish.assert_called_once_with("b", suggest_date=False)
            await asyncio.to_thread(core.logger.warning, "工作线程诊断")
            app._log("手动刷新")
            app._append_preview = Mock()
            app._on_tool_line(None, "工具执行进度\n")
            app._log_handler.flush_pending()
            for output in [file_log.getvalue(), app.txt_log.insert.call_args.args[1]]:
                for phrase in ("成功解析 1/1", "工作线程诊断", "手动刷新", "工具执行进度"):
                    self.assertEqual(output.count(phrase), 1)
                self.assertNotIn("不应记录的正文", output)
        finally:
            app._remove_log_handler()
            core.logger.removeHandler(sink)
            core.logger.setLevel(old_level)


if __name__ == "__main__":
    unittest.main()
