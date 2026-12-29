"""目录、过滤、按选择删除的离线回归。所有平台读写均使用模拟对象。"""
import io
import sys
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, MagicMock, Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import fanqie_ext as ext
import fanqie_gui as gui
import fanqie_upload as core


def chapter(n, volume=1, **fields):
    row = dict(volume_id=str(volume), volume_name=f"第{volume}卷", item_id=f"id{n}",
               title=f"第{n}章 标题{n}", display_status=1, pos=n, index=n)
    return {**row, **fields}


def inventory(*items):
    vols = [dict(volume_id=str(n), volume_name=f"第{n}卷",
                 item_count=sum(x["volume_id"] == str(n) for x in items)) for n in (1, 2)]
    return list(items), "seed", vols


def catalog(*items, drafts=None):
    rows, _, volumes = inventory(*items)
    return core.ChapterCatalog("book", rows, volumes, drafts)


def local(*nums):
    return [(str(n), f"标题{n}", f"正文{n}") for n in nums]


class CatalogTests(unittest.TestCase):
    def test_reader_order_and_search(self):
        data = catalog(chapter(3, 2, title="番外"), chapter(1, display_status=5),
                       chapter(2, 2, title="第1章 同号"))
        self.assertEqual([r["pos"] for r in data.rows], [1, 2, 3])
        self.assertEqual(data.rows[0]["status"], "修改审核中")
        self.assertEqual([r["item_id"] for r in data.select("2", "1")], ["id2"])
        self.assertEqual(data.select(search="番")[0]["title"], "番外")
        self.assertIn("空卷", list(catalog().volume_labels())[1][1])
        self.assertIsNotNone(catalog().snapshot)

    def test_all_statuses_and_normalized_title(self):
        rows = [chapter(n, volume=2 if n > 2 else 1, display_status=status)
                for n, status in enumerate((1, 4, 5, 7, 10, 99), 1)]
        rows[0]["title"] = "第 1 章 标 题1（1）"
        kept, note = core.filter_existing_chapters(catalog(*rows), local(*range(1, 9)), is_draft=False)
        self.assertEqual(kept, [6, 7])
        self.assertIn("1-6", note)

    def test_drafts_are_separate_from_published_inventory(self):
        drafts = [dict(item_id="d2", title="第2章 标题2")]
        data = catalog(chapter(1), drafts=drafts)
        kept, note = core.filter_existing_chapters(data, local(1, 2, 5), is_draft=True)
        self.assertEqual(kept, [2])
        self.assertIn("草稿箱", note)
        self.assertEqual(core.filter_existing_chapters(data, local(1, 2), is_draft=False)[0], [1])
        with self.assertRaisesRegex(ValueError, "草稿箱"):
            core.filter_existing_chapters(catalog(), local(2), is_draft=True)
        with self.assertRaisesRegex(RuntimeError, "草稿箱"):
            catalog(drafts=drafts * 2)

    def test_fail_closed(self):
        partial = core.ChapterCatalog("book", [chapter(1)], [dict(volume_id="1", item_count=2)])
        self.assertIn("不完整", partial.summary())
        cases = [
            (partial, local(1, 2)), (catalog(chapter(1, item_id="")), local(2)),
            (catalog(chapter(1), chapter(2, 2, title="第1章 标题1")), local(1, 2)),
            (catalog(chapter(1, title="第1章 另一部作品")), local(1, 2)),
            (catalog(chapter(1), chapter(3)), local(2, 4)),
            (catalog(chapter(1), chapter(3)), local(4)),
            (catalog(chapter(1)), local(3)), (catalog(), local(1, 1)),
            (catalog(), [(None, "无章号", "")]), (catalog(), local(2, 1)),
        ]
        for data, parsed in cases:
            with self.subTest(parsed=parsed, rows=data.rows), self.assertRaises(ValueError):
                core.filter_existing_chapters(data, parsed, is_draft=False)

    def test_counts_alone_do_not_prove_reader_order(self):
        for pos in (0, 1, 3):
            data = catalog(chapter(1), chapter(2, pos=pos))
            self.assertEqual(len(data.select()), 2)
            self.assertIsNone(data.snapshot)
            with self.assertRaisesRegex(ValueError, "不完整"):
                core.filter_existing_chapters(data, local(1, 2, 3), is_draft=False)

    def test_invalid_timer_allows_viewing_but_not_scheduling(self):
        data = catalog(chapter(1, display_status=10, timer_time=10**30))
        self.assertEqual(core.catalog_row_values(data.rows[0])[-1], "—")
        with self.assertRaisesRegex(ValueError, "排期时间"):
            data.require_for_upload(scheduled=True)

    def test_autocont_uses_the_confirmed_catalog_even_without_skip(self):
        app = gui.FanqieGUI.__new__(gui.FanqieGUI)
        app.mode_var, app.autocont_var, app.skip_existing_var = Mock(), Mock(), Mock()
        app.mode_var.get.return_value = "schedule"
        app.autocont_var.get.return_value = True
        app.skip_existing_var.get.return_value = False
        app._current_book_id = lambda: "book"
        app._filter_by_chapter_num = lambda indices, key: (indices, False)
        app._autocont_plan = Mock(return_value=({2}, None, [], None, {}))
        app.parsed_chapters = local(1, 2)
        app._catalog = core.ChapterCatalog("book", [chapter(1)], [])
        with self.assertRaisesRegex(ValueError, "不完整"):
            app._creation_selection()
        app._autocont_plan.assert_not_called()
        app._catalog = catalog(chapter(1))
        kept, _, _, _, expected = app._creation_selection()
        self.assertEqual(kept, [1])
        self.assertIs(expected, app._catalog)

    def test_creation_preview_keeps_local_list_while_platform_catalog_loads(self):
        app = gui.FanqieGUI.__new__(gui.FanqieGUI)
        app.files = ["a", "b"]
        app.parsed_chapters = local(1, 2)
        app._word_counts = [10, 20]
        app.mode_var = Mock()
        app.mode_var.get.return_value = "publish"
        app.skip_existing_var = Mock()
        app.skip_existing_var.get.return_value = True
        app._catalog_request = object()
        app._catalog = None
        app._current_book_id = lambda: "book"
        app._filter_by_chapter_num = lambda indices, key: (indices, False)
        app._set_preview = Mock()
        app._show_progress_total = Mock()
        app._render_local_import_preview()
        shown = app._set_preview.call_args.args[0]
        self.assertIn("待导入预览：2/2 章", shown)
        self.assertIn("第1章 标题", shown)
        self.assertIn("平台目录读取中", shown)

    def test_creation_preview_keeps_local_list_after_catalog_error(self):
        app = gui.FanqieGUI.__new__(gui.FanqieGUI)
        app.files = ["a", "b"]
        app.parsed_chapters = local(1, 2)
        app._word_counts = [10, 20]
        app.mode_var = Mock()
        app.mode_var.get.return_value = "publish"
        app.skip_existing_var = Mock()
        app.skip_existing_var.get.return_value = True
        app._catalog_request = None
        app._catalog = None
        app._catalog_error = "平台连接中断"
        app._catalog_request = None
        app._current_book_id = lambda: "book"
        app._filter_by_chapter_num = lambda indices, key: (indices, False)
        app._set_preview = Mock()
        app._show_progress_total = Mock()
        app._render_local_import_preview()
        shown = app._set_preview.call_args.args[0]
        self.assertIn("待导入预览：2/2 章", shown)
        self.assertIn("第1章 标题", shown)
        self.assertIn("平台目录尚未核实", shown)

    def test_empty_platform_with_local_chapter_129_shows_block_reason_and_keeps_preview(self):
        app = gui.FanqieGUI.__new__(gui.FanqieGUI)
        app.files = ["129.txt"]
        app.parsed_chapters = [("129", "标题129", "正文")]
        app._word_counts = [20]
        app.mode_var = Mock()
        app.mode_var.get.return_value = "publish"
        app.skip_existing_var = Mock()
        app.skip_existing_var.get.return_value = True
        app._catalog_request = None
        app._catalog = catalog()
        app._catalog_error = ""
        app._current_book_id = lambda: "book"
        app._filter_by_chapter_num = lambda indices, key: (indices, False)
        app._creation_catalog = lambda: app._catalog
        app._creation_selection = Mock(side_effect=ValueError(
            "应接着发布第1章，当前却是第129章。请核对文件顺序和筛选范围，以免跳章。"))
        app._set_preview = Mock()
        app._show_progress_total = Mock()
        app._render_local_import_preview()
        shown = app._set_preview.call_args.args[0]
        self.assertIn("待导入预览：1/1 章", shown)
        self.assertIn("第129章 标题129", shown)
        self.assertIn("应接着发布第1章，当前却是第129章", shown)

    def test_refresh_preview_falls_back_to_local_import_list_when_catalog_loading(self):
        app = gui.FanqieGUI.__new__(gui.FanqieGUI)
        app._update_guidance = Mock()
        app.uploading = False
        app.mode_var = Mock()
        app.mode_var.get.return_value = "publish"
        app.files = ["a"]
        app.parsed_chapters = local(1)
        app._creation_selection = Mock(side_effect=ValueError("正在读取平台章节，请稍候。"))
        app._render_local_import_preview = Mock()
        app._refresh_preview()
        app._render_local_import_preview.assert_called_once_with()

    def test_delete_success_clears_stale_chapter_range_filter(self):
        class Var:
            def __init__(self, value):
                self.value = value

            def get(self):
                return self.value

            def set(self, value):
                self.value = value

        app = gui.FanqieGUI.__new__(gui.FanqieGUI)
        app.resched_filter_var = Var(True)
        app.resched_filter_op_var = Var("≥")
        app.resched_filter_num_var = Var("129")
        app._set_resched_filter_info = Mock()
        self.assertTrue(app._reset_chapter_range_filter_after_delete())
        self.assertFalse(app.resched_filter_var.get())
        self.assertEqual(app.resched_filter_op_var.get(), "≥")
        self.assertEqual(app.resched_filter_num_var.get(), "1")
        app._set_resched_filter_info.assert_called_once_with("")

    def test_finish_delete_chapters_resets_filter_only_when_chapters_deleted(self):
        app = gui.FanqieGUI.__new__(gui.FanqieGUI)
        app._last_tool_cancelled = False
        app._current_book_id = lambda: "book"
        app._on_book_changed = Mock()
        app._notify = Mock()
        app._refresh_preview = Mock()
        app._reset_chapter_range_filter_after_delete = Mock(return_value=True)
        deleted = dict(cancelled=False, stop_reason=None, failed=[], unconfirmed=[],
                       deleted=[{"title": "第1章"}], unprocessed=0)
        app._finish_delete_chapters("book", deleted)
        app._reset_chapter_range_filter_after_delete.assert_called_once_with()
        app._on_book_changed.assert_called_once_with()
        app._refresh_preview.assert_called_once_with()

        app._reset_chapter_range_filter_after_delete.reset_mock()
        cancelled = dict(cancelled=True, stop_reason=None, failed=[], unconfirmed=[],
                         deleted=[], unprocessed=5)
        app._finish_delete_chapters("book", cancelled)
        app._reset_chapter_range_filter_after_delete.assert_not_called()

    def test_resetting_stale_filter_restores_full_local_list_on_empty_platform(self):
        class Var:
            def __init__(self, value):
                self.value = value

            def get(self):
                return self.value

            def set(self, value):
                self.value = value

        app = gui.FanqieGUI.__new__(gui.FanqieGUI)
        app.mode_var = Mock()
        app.mode_var.get.return_value = "publish"
        app.skip_existing_var = Mock()
        app.skip_existing_var.get.return_value = True
        app.resched_filter_var = Var(True)
        app.resched_filter_op_var = Var("≥")
        app.resched_filter_num_var = Var("129")
        app._set_resched_filter_info = Mock()
        app.parsed_chapters = local(*range(1, 161))
        app._catalog = catalog()
        app._catalog_request = None
        app._current_book_id = lambda: "book"

        def _filter(indices, key):
            if not app.resched_filter_var.get():
                return indices, False
            raw = app.resched_filter_num_var.get().strip()
            spec = (app.resched_filter_op_var.get() + raw) if raw.isdigit() else raw
            return core.filter_by_chapter_spec(indices, spec, key=key)

        app._filter_by_chapter_num = _filter
        with self.assertRaisesRegex(ValueError, "当前却是第129章"):
            app._creation_selection()
        self.assertTrue(app._reset_chapter_range_filter_after_delete())
        kept, active, note, plan, _catalog = app._creation_selection()
        self.assertEqual(kept, list(range(160)))
        self.assertTrue(active)
        self.assertEqual(note, "")
        self.assertIsNone(plan)

    def test_refresh_preview_after_reset_lists_all_local_chapters(self):
        class Var:
            def __init__(self, value):
                self.value = value

            def get(self):
                return self.value

            def set(self, value):
                self.value = value

        app = gui.FanqieGUI.__new__(gui.FanqieGUI)
        app._update_guidance = Mock()
        app.uploading = False
        app.mode_var = Mock()
        app.mode_var.get.return_value = "publish"
        app.skip_existing_var = Mock()
        app.skip_existing_var.get.return_value = True
        app.auto_vol_var = Mock()
        app.auto_vol_var.get.return_value = False
        app.resched_filter_var = Var(True)
        app.resched_filter_op_var = Var("≥")
        app.resched_filter_num_var = Var("129")
        app._set_resched_filter_info = Mock()
        parsed = local(*range(1, 161))
        app.files = [f"ch{i}.txt" for i in range(1, 161)]
        app.parsed_chapters = parsed
        app._word_counts = [2] * 160
        app._catalog = catalog()
        app._catalog_request = None
        app._current_book_id = lambda: "book"

        def _filter(indices, key):
            if not app.resched_filter_var.get():
                return indices, False
            raw = app.resched_filter_num_var.get().strip()
            spec = (app.resched_filter_op_var.get() + raw) if raw.isdigit() else raw
            return core.filter_by_chapter_spec(indices, spec, key=key)

        app._filter_by_chapter_num = _filter
        app._set_preview = Mock()
        app._show_progress_total = Mock()
        app._log_creation_preview = Mock()
        app._refresh_preview()
        shown = app._set_preview.call_args.args[0]
        # 旧筛选还在时会触发空平台首章不连续拦截（前面已有测试）；清掉后
        # 原版待导入预览应列出本地第 1 章到第 160 章。
        app._reset_chapter_range_filter_after_delete()
        app._refresh_preview()
        shown = app._set_preview.call_args.args[0]
        self.assertIn("总计: 160/160 章", shown)
        self.assertIn("第1章 标题1", shown)
        self.assertIn("第160章 标题160", shown)
        self.assertNotIn("应接着发布第1章", shown)

    def test_gui_preview_cancel_and_wrong_book(self):
        app = gui.FanqieGUI.__new__(gui.FanqieGUI)
        app._current_book_id = lambda: "book"
        app._filter_by_chapter_num = lambda indices, key: (indices[1:], True)
        app.mode_var = Mock()
        app.mode_var.get.return_value = "publish"
        app.skip_existing_var = Mock()
        app.skip_existing_var.get.return_value = True
        app.parsed_chapters = local(1, 2, 3)
        app._catalog = catalog(chapter(1), chapter(2, 2))
        self.assertEqual(app._creation_selection()[0], [2])
        self.assertEqual(app.parsed_chapters, local(1, 2, 3))
        app._current_book_id = lambda: "another"
        app._catalog_request, app._catalog_error = None, ""
        with self.assertRaisesRegex(ValueError, "平台章节"):
            app._creation_selection()


class CatalogIOTests(unittest.IsolatedAsyncioTestCase):
    async def test_captured_requests_belong_to_current_book(self):
        page = Mock(wait_for_timeout=AsyncMock(), evaluate=AsyncMock())
        ch = "https://x/api/chapter/chapter_list?book_id=book&volume_id=1"
        vol = "https://x/api/volume/volume_list?book_id=book"

        async def goto(*_):
            callback = page.on.call_args.args[1]
            for url in (ch, vol, ch + "2&book_id=other", vol + "2"):
                callback(SimpleNamespace(url=url))
            return True

        page.evaluate.side_effect = [
            {"code": 0, "data": {"volume_list": inventory(chapter(1))[2], "total_count": 2}},
            {"items": [chapter(1)]}, {"items": []}]
        with patch.object(core, "goto_with_login_retry", side_effect=goto):
            data = await core.read_chapter_catalog(page, "book")
        self.assertIsNotNone(data.snapshot)
        self.assertEqual([call.args[1] for call in page.evaluate.await_args_list],
                         [vol, ch, ch.replace("volume_id=1", "volume_id=2")])
        page.remove_listener.assert_called_once()

    async def test_partial_volume_response_is_not_a_full_catalog(self):
        page = AsyncMock()
        page.evaluate.return_value = {"code": 0, "data": {
            "volume_list": [dict(volume_id="1", item_count=1)], "total_count": 2}}
        with self.assertRaisesRegex(RuntimeError, "分卷列表不完整"):
            await core.fetch_volume_list(page, "url")

    async def test_cli_autocont_blocks_partial_inventory_before_confirming(self):
        args = SimpleNamespace(auto_continue=True, skip_existing=False)
        partial = core.ChapterCatalog("book", [chapter(1)], [])
        with patch.object(core, "require_login_cli", return_value=True), \
                patch.object(core, "load_local_chapters", return_value=(
                    {}, True, 0, [Path("2.md")], local(2))), \
                patch.object(core, "load_catalog_cli", return_value=partial), \
                patch("builtins.input") as ask, patch.object(core, "run_creation_batch") as write:
            self.assertEqual(await core.cmd_upload(Path("chapters"), "book", False, args), 1)
            ask.assert_not_called()
            write.assert_not_awaited()

    async def test_cli_list_and_filter(self):
        data = catalog(chapter(1), chapter(2, 2))
        out = io.StringIO()
        with patch.object(core, "load_catalog_cli", return_value=data), \
                patch.object(core, "require_login_cli", return_value=True), redirect_stdout(out):
            code = await core.cmd_chapters(SimpleNamespace(book_id="book", volume="2", search="标题"))
        self.assertEqual(code, 0)
        self.assertIn("标题2", out.getvalue())
        self.assertNotIn("标题1", out.getvalue())

    async def test_cli_filters_before_scheduling(self):
        files = [Path(f"chapters/0{n}_卷{n}_归途/{n}.md") for n in (1, 2)]
        parsed = local(1, 2)
        args = SimpleNamespace(skip_existing=True, auto_volume=True, schedule="2035-01-02")
        with patch.object(core, "require_login_cli", return_value=True), \
                patch.object(core, "load_local_chapters", return_value=({}, True, 0, files, parsed)), \
                patch.object(core, "load_catalog_cli") as read, patch("builtins.input", return_value="y") as ask, \
                patch.object(core, "async_playwright"), patch.object(core, "save_auth"), \
                patch.object(core, "create_context", return_value=(AsyncMock(), AsyncMock())), \
                patch.object(core, "close_browser_safely"), \
                patch.object(core, "run_creation_batch", return_value=(1, 0, [])) as write:
            read.return_value = catalog(chapter(1), chapter(2))
            await core.cmd_upload(Path("chapters"), "book", False, args)
            write.assert_not_awaited()
            ask.assert_not_called()
            read.side_effect = RuntimeError("目录超时")
            self.assertEqual(await core.cmd_upload(Path("chapters"), "book", False, args), 1)
            write.assert_not_awaited()
            ask.assert_not_called()
            read.side_effect = None
            read.return_value = catalog(chapter(1))
            await core.cmd_upload(Path("chapters"), "book", False, args)
            self.assertEqual(write.await_args.args[1], local(2))
            kw = write.await_args.kwargs
            self.assertIs(kw["expected_catalog"], read.return_value)
            self.assertEqual(kw["schedule"], [("2035-01-02", "08:00")])
            self.assertEqual(kw["target_volumes"], ["第2卷：归途"])
            self.assertEqual(kw["directory_chapters"], parsed)

            args.schedule = None
            args.auto_continue = True
            for skip in (True, False):
                args.skip_existing = skip
                read.reset_mock()
                write.reset_mock()
                await core.cmd_upload(Path("chapters"), "book", False, args)
                read.assert_awaited_once()
                write.assert_awaited_once()
                self.assertEqual(write.await_args.args[1], local(2))
                self.assertIs(write.await_args.kwargs["expected_catalog"], read.return_value)

    async def test_changed_catalog_stops_before_any_write(self):
        data = catalog(chapter(1), drafts=[])
        with patch.object(core, "fetch_chapter_items") as fetch, \
                patch.object(core, "fetch_draft_list", return_value=([dict(item_id="d", title="第2章 标题2")], 1)), \
                patch.object(core, "watch_chapter_list_url", return_value=([], Mock())), \
                patch.object(core, "publish_one_chapter") as pub, patch.object(core, "draft_one_chapter") as draft:
            for draft_mode, result in [
                    (False, inventory(chapter(1), chapter(2))),
                    (False, inventory(chapter(1, display_status=4))),
                    (False, RuntimeError("超时")), (True, inventory(chapter(1)))]:
                fetch.side_effect = [result]
                success, failed, _ = await core.run_creation_batch(
                    AsyncMock(), local(2), "url", book_id="book", is_draft=draft_mode,
                    expected_catalog=data)
                self.assertEqual((success, failed), (0, 1))
            pub.assert_not_awaited()
            draft.assert_not_awaited()

    async def test_unchanged_catalog_still_checks_submission(self):
        data = catalog(chapter(1))
        with patch.object(core, "fetch_chapter_items", return_value=inventory(chapter(1))), \
                patch.object(core, "watch_chapter_list_url", return_value=([], Mock())), \
                patch.object(core, "publish_one_chapter", return_value=(True, "")) as pub, \
                patch.object(core, "confirm_chapter_on_platform", return_value=False) as confirm, \
                patch.object(core, "reconcile_batch_auto", return_value=[]) as reconcile:
            result = await core.run_creation_batch(AsyncMock(), local(2, 3), "url",
                                                    book_id="book", expected_catalog=data)
            self.assertEqual(result[:2], (0, 2))
            pub.assert_awaited_once()
            self.assertFalse(pub.await_args.kwargs["skip_first_goto"])
            confirm.assert_awaited_once()
            reconcile.assert_awaited_once()

    async def test_draft_read_failure_keeps_view_but_blocks_writes(self):
        with patch.object(core, "fetch_chapter_items", return_value=inventory(chapter(1))), \
                patch.object(core, "fetch_draft_list", side_effect=RuntimeError("超时")):
            data = await core.read_chapter_catalog(None, "book", with_drafts=True)
        self.assertEqual(len(data.rows), 1)
        with self.assertRaisesRegex(ValueError, "超时"):
            core.filter_existing_chapters(data, local(2), is_draft=True)

    async def test_stale_gui_result_not_displayed(self):
        app = gui.FanqieGUI.__new__(gui.FanqieGUI)
        app.mode_var = Mock()
        app.mode_var.get.return_value = "publish"
        app._fetch_gen, app.uploading = 1, False
        app._current_book_id = lambda: "book"
        app._refresh_preview, app._log = Mock(), Mock()
        app._show_platform_chapters, app.lbl_last_publish = Mock(), Mock()
        app.worker = Mock()
        app._after = Mock()
        app._ensure_browser = AsyncMock()
        with patch.object(gui, "AUTH_FILE", Path(__file__)), \
                patch.object(gui, "read_chapter_catalog", return_value=catalog(chapter(1))):
            app._fetch_last_publish("book", show_list=True)
            await app.worker.submit.call_args.args[0]
            app._fetch_gen += 1
            _, callback, *args = app._after.call_args.args
            callback(*args)
        self.assertIsNone(app._catalog)
        app._show_platform_chapters.assert_not_called()


class ExactDeleteTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.items = [chapter(1), chapter(2, 2, title="第1章 同号"), chapter(3, 2, title="番外")]
        self.data = catalog(*self.items)
        self.page = AsyncMock()

    def test_confirmation_distinguishes_identical_titles(self):
        first = chapter(1)
        last = chapter(3, 2, title=first["title"])
        message = core.delete_confirmation("示例作品", [last, first], 3)
        self.assertIn("位置 3  ·  第2卷", message)
        self.assertIn("位置 1  ·  第1卷", message)
        self.assertNotIn("位置 2", message)
        self.assertNotIn("全书全部", message)

    async def test_cli_all_never_runs_without_confirmed_selection(self):
        args = SimpleNamespace(book_id="book", chapters=None, all_chapters=True,
                               item_ids=None, volume="第2卷", run=True, headless=True, delay=0)
        survey = dict(matched=self.items[:0:-1], snapshot=self.data.snapshot,
                      total_fetched=3, target_volume_id="2")
        with patch.object(core, "load_config", return_value={}), \
                patch.object(ext, "run_delete_chapters_session", return_value=survey) as session, \
                patch("builtins.input", return_value="") as ask:
            await core.cmd_delete_chapters_cli(args)
            session.assert_awaited_once()
            self.assertTrue(session.await_args.kwargs["dry_run"])
            ask.return_value = "y"
            session.reset_mock()
            session.side_effect = [survey, ext.DeleteTargetDriftError("目录已变化")]
            with self.assertRaises(ext.DeleteTargetDriftError):
                await core.cmd_delete_chapters_cli(args)
            self.assertEqual(session.await_count, 2)
            kw = session.await_args.kwargs
            self.assertFalse(kw["dry_run"])
            self.assertEqual(kw["confirmed_volume_id"], "2")
            self.assertEqual(kw["confirmed_items"], survey["matched"])
            self.assertEqual(kw["expected_snapshot"], self.data.snapshot)

    async def test_exact_selection_does_not_expand_to_same_number(self):
        ids = {"id2", "id3"}
        with patch.object(core, "fetch_chapter_items", side_effect=[
                inventory(*self.items), inventory(*self.items), inventory(self.items[0])]), \
                patch.object(core, "goto_with_login_retry", return_value=True), \
                patch.object(core, "select_volume", return_value=True), \
                patch.object(ext, "_find_and_delete_row_in_current_volume",
                             side_effect=[("ready", ""), ("ok", ""), ("ok", "")]) as delete:
            args = dict(item_ids=ids, expected_snapshot=self.data.snapshot)
            survey = await ext.delete_chapters_on_manage_page(self.page, "book", dry_run=True, **args)
            self.assertTrue(delete.await_args.kwargs["preview_only"])
            self.assertEqual([r["item_id"] for r in survey["matched"]], ["id3", "id2"])
            result = await ext.delete_chapters_on_manage_page(
                self.page, "book", confirmed_items=survey["matched"], delay=0, **args)
            self.assertEqual([r["item_id"] for r in result["deleted"]], ["id3", "id2"])
            self.assertEqual([call.args[1] for call in delete.await_args_list], ["id3", "id3", "id2"])

    async def test_all_and_empty(self):
        with patch.object(core, "fetch_chapter_items", return_value=inventory(*self.items)), \
                patch.object(core, "select_volume", return_value=True), \
                patch.object(ext, "_find_and_delete_row_in_current_volume", return_value=("ready", "")) as probe:
            for options in [dict(item_ids=set()), dict(item_ids={""}), dict(),
                            dict(item_ids={"id2"}, all_chapters=True), dict(all_chapters=True),
                            dict(all_chapters=True, volume_name="", dry_run=True)]:
                with self.assertRaises(ValueError):
                    await ext.delete_chapters_on_manage_page(self.page, "book", **options)
            probe.assert_not_awaited()
            for volume, expected in [(None, 3), ("第2卷", 2)]:
                res = await ext.delete_chapters_on_manage_page(self.page, "book", all_chapters=True,
                                                               volume_name=volume, dry_run=True)
                self.assertEqual(len(res["matched"]), expected)
                self.assertTrue(probe.await_args.kwargs["preview_only"])

    async def test_selection_drift_never_probes_or_deletes(self):
        with patch.object(core, "fetch_chapter_items") as fetch, \
                patch.object(ext, "_find_and_delete_row_in_current_volume") as delete:
            for altered in [chapter(1, title="改过"), chapter(1, 2), chapter(1, item_id="new")]:
                fetch.return_value = inventory(altered, *self.items[1:])
                for dry in [True, False]:
                    with self.assertRaises(ext.DeleteTargetDriftError):
                        await ext.delete_chapters_on_manage_page(
                            self.page, "book", dry_run=dry, item_ids={"id1"},
                            expected_snapshot=self.data.snapshot, confirmed_items=[self.items[0]])
            delete.assert_not_awaited()

    async def test_gui_cancel_never_runs_delete(self):
        app = MagicMock(uploading=False, _login_in_progress=False, _fetch_gen=1)
        app._current_book_id.return_value = "book"
        with patch.object(gui.messagebox, "askyesno", return_value=False) as ask, \
                patch.object(ext, "run_delete_chapters_session", return_value={
                    "matched": [self.items[1]], "total_fetched": 3}) as session:
            gui.FanqieGUI._preview_delete_chapters(app, self.data, {"id2"})
            survey, done = app._run_tool_task.call_args.args
            done(await survey())
            self.assertTrue(session.await_args.kwargs["dry_run"])
            self.assertEqual(session.await_args.kwargs["item_ids"], {"id2"})
            self.assertEqual(ask.call_args.kwargs["default"], gui.messagebox.NO)
            app._run_tool_task.assert_called_once()


if __name__ == "__main__":
    unittest.main()
