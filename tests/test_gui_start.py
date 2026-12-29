# -*- coding: utf-8 -*-
"""GUI 能不能起来：构造 FanqieGUI 不许崩（零依赖，不需要 pytest）。

守的是一类很难靠单测发现的回归：**初始化顺序**。

界面是分块建的，底部行动条最先建（先 pack 的先分到空间），作品下拉框
最后才建。而行动条上那个「检查缺口 ⚠」徽标在建它的时候就要算一次——
算徽标要看当前选中的是哪本书，于是碰到了还没建出来的下拉框：
`AttributeError: 'FanqieGUI' object has no attribute 'cmb_book'`，
程序连窗口都开不出来。

这一条在审阅中真的发生过（2026-10-30 复审轮，父代理自己复审时抓到的），
所以钉在这里：任何「构造期就要读还没建出来的控件」的改动都会在这里红。

没有显示环境（headless CI）时跳过，不算失败。

运行:  python tests/test_gui_start.py
"""
import asyncio
from unittest import mock
import sys
import tempfile
import traceback
from pathlib import Path

for _s in (sys.stdout, sys.stderr):
    try:
        _s.reconfigure(encoding="utf-8", errors="replace")
    except Exception:
        pass

REPO = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO))

import tkinter as tk  # noqa: E402
import fanqie_gui  # noqa: E402

PASS = FAIL = 0


def check(name, cond, detail=""):
    global PASS, FAIL
    if cond:
        PASS += 1
        print(f"  PASS  {name}")
    else:
        FAIL += 1
        print(f"  FAIL  {name}  {detail}")


def main():
    # 有没有显示环境？Tk 起不来就跳过，别把 headless 机器判成失败。
    probe = None
    try:
        probe = tk.Tk()
    except tk.TclError as e:
        print(f"  SKIP  没有显示环境（{e}），跳过 GUI 启动测试")
        return
    probe.destroy()

    # 状态文件/配置指到临时目录：这次测试不许碰用户自己的那两份。
    tmp = Path(tempfile.mkdtemp())
    fanqie_gui.GUI_STATE_FILE = tmp / ".gui_state.json"
    fanqie_gui.CONFIG_FILE = tmp / "config.json"

    app = None
    try:
        with mock.patch.object(fanqie_gui, "load_config", return_value=fanqie_gui.DEFAULT_CONFIG.copy()):
            app = fanqie_gui.FanqieGUI()
        check("新配置默认关闭自动建卷", not app.auto_vol_var.get())
        app.root.update_idletasks()
        check("GUI 构造成功（初始化不崩）", True)
        txt = app.btn_audit.cget("text")
        check("审计按钮文案是预期的两种之一",
              txt in (fanqie_gui.BTN_AUDIT, f"{fanqie_gui.BTN_AUDIT} ⚠"), repr(txt))
        # 引导栏那颗「下一步」按钮：展开态和收起态两个入口都得建出来，
        # 而且都注册进了同步列表——漏一个，矮屏上就没有能点的下一步了。
        check("引导栏「下一步」按钮（展开态）建出来了",
              hasattr(app, "btn_guide_cta"))
        check("引导栏「下一步」按钮（收起态）建出来了",
              hasattr(app, "btn_guide_cta_stub"))
        check("两个入口都注册进同步列表",
              len(getattr(app, "_guide_ctas", [])) == 2,
              str(getattr(app, "_guide_ctas", None)))
        # 引导栏按钮要跟「当前这一步指向的那颗按钮」说同一件事——不是恒等于
        # 主按钮：第 ① ② ③ 步指向的是登录/刷新/选文件夹，只有第 ④ 步才指主按钮。
        _step = app._compute_onboarding_step(*app._onboarding_state())
        _spec = fanqie_gui.GUIDE_CTA.get(_step)
        _target = getattr(app, _spec[0], None) if _spec else None
        _expect = (_spec[1] if (_spec and _spec[1])
                   else (_target.cget("text") if _target else ""))
        check(f"引导栏按钮跟第 {_step} 步指向的那颗按钮说同一件事",
              app.btn_guide_cta.cget("text") == _expect,
              f"{app.btn_guide_cta.cget('text')!r} vs {_expect!r}")
        # 目录和删章独立读全书，编辑入口的分卷缓存应仍然能读 text。
        original = [{"text": "第一卷：初遇", "isActive": True}]
        app._volumes_cache["demo"] = original

        def widgets(parent):
            for child in parent.winfo_children():
                yield child
                yield from widgets(child)

        from fanqie_upload import ChapterCatalog

        app.books = [{"bookId": "demo", "name": "演示作品"}]
        app.cmb_book["values"] = ["演示作品"]
        app.cmb_book.current(0)
        volumes = [
            dict(volume_name="第一卷：初遇", volume_id="1", item_count=1),
            dict(volume_name="第二卷：远行", volume_id="2", item_count=2)]
        items = [dict(item_id=str(i), title=title, display_status=1, pos=i,
                      volume_id=v["volume_id"], volume_name=v["volume_name"])
                 for i, (title, v) in enumerate([
                     ("第1章 开始", volumes[0]), ("第1章 重逢", volumes[1]),
                     ("番外", volumes[1])], 1)]
        catalog = ChapterCatalog("demo", items, volumes)
        ctx = mock.AsyncMock()
        with mock.patch.object(app, "_tool_precheck", return_value="demo"), \
                mock.patch.object(app.worker, "submit", side_effect=asyncio.run), \
                mock.patch.object(app, "_after", side_effect=lambda delay, cb, *args: cb(*args)), \
                mock.patch.object(app, "_ensure_browser", return_value=ctx), \
                mock.patch.object(fanqie_gui, "AUTH_FILE", Path(__file__)), \
                mock.patch.object(fanqie_gui, "read_chapter_catalog", return_value=catalog) as read, \
                mock.patch.object(app, "_preview_delete_chapters") as preview:
            app._on_tool_delete_chapters()
            dialog = next(w for w in app.root.winfo_children()
                          if isinstance(w, tk.Toplevel) and w.title() == "批量删除章节")
            read.assert_awaited_once()
            ctx.new_page.return_value.close.assert_awaited_once()
            combo = next(w for w in widgets(dialog) if isinstance(w, fanqie_gui.ttk.Combobox))
            tree = next(w for w in widgets(dialog) if isinstance(w, fanqie_gui.ttk.Treeview))
            entry = next(w for w in widgets(dialog) if type(w) is fanqie_gui.ttk.Entry)

            def button(label):
                return next(w for w in widgets(dialog) if isinstance(w, fanqie_gui.ttk.Button)
                            and w.cget("text") == label)

            check("自动载入平台目录和分卷，不用手输范围", len(tree.get_children()) == 3
                  and "第二卷：远行" in combo["values"][2])
            check("初始为空，禁止提交", button("预览所选章节").instate(["disabled"]))
            button("全选全书").invoke()
            check("全书含无章号番外", all(tree.set(k, "check") == "☑" for k in tree.get_children()))
            button("清空搜索").invoke()
            check("清空搜索只重置筛选，不取消已选章节",
                  len(tree.get_children()) == 3
                  and all(tree.set(k, "check") == "☑" for k in tree.get_children()))
            button("清空已选章节").invoke()
            check("明确清空已选章节后才取消勾选",
                  all(tree.set(k, "check") == "☐" for k in tree.get_children()))
            combo.current(2)
            combo.event_generate("<<ComboboxSelected>>")
            dialog.update()
            check("按分卷筛选", tree.get_children() == ("2", "3"))
            button("全选本卷").invoke()
            check("限定卷全选", all(tree.set(k, "check") == "☑" for k in tree.get_children()))
            entry.insert(0, "重逢")
            dialog.update()
            check("搜标题后仍保留隐藏的选择", tree.get_children() == ("2",)
                  and tree.set("2", "check") == "☑")
            x, y, w, h = tree.bbox("2", "check")
            tree.event_generate("<Button-1>", x=x + w // 2, y=y + h // 2)
            check("单击取消其中一章", tree.set("2", "check") == "☐")
            review = next(w for w in widgets(dialog) if isinstance(w, fanqie_gui.ttk.Checkbutton)
                          and w.cget("text") == "只看已选")
            review.invoke()
            dialog.update()
            check("只看已选可以找回筛选外的番外", tree.get_children() == ("3",)
                  and combo.current() == 0 and not entry.get())
            button("预览所选章节").invoke()
            preview.assert_called_once_with(catalog, {"3"})
            check("编辑和排期仍能使用原缓存", app._volumes_cache["demo"] == original)
            app._on_view_platform_chapters()
            view = next(w for w in app.root.winfo_children()
                        if isinstance(w, tk.Toplevel) and w.title().startswith("平台章节列表"))
            check("有正文但没有待发布章时仍显示卷章数量",
                  app.lbl_last_publish.cget("text") == catalog.summary())
            search = next(w for w in widgets(view) if type(w) is fanqie_gui.ttk.Entry)
            listing = next(w for w in widgets(view) if isinstance(w, fanqie_gui.ttk.Treeview))
            search.insert(0, "1")
            check("只读列表能找到跨卷同号的两章",
                  [listing.set(k, "volume") for k in listing.get_children()] ==
                  ["第一卷：初遇", "第二卷：远行"])
            check("只读列表没有删除操作",
                  not any(isinstance(w, fanqie_gui.ttk.Button) and "预览所选" in w.cget("text")
                          for w in widgets(view)))
            view.destroy()
        check("构造完没有把状态写进用户目录",
              not (REPO / ".gui_state.json.tmp").exists())
    except Exception as e:
        print("    " + traceback.format_exc().replace("\n", "\n    "))
        check("GUI 构造成功（初始化不崩）", False, f"{type(e).__name__}: {e}")
    finally:
        if app is not None:
            try:
                app.root.destroy()
            except Exception:
                pass

    print(f"\n{PASS} passed, {FAIL} failed")
    sys.exit(1 if FAIL else 0)


if __name__ == "__main__":
    main()
