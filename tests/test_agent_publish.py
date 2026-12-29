# -*- coding: utf-8 -*-
"""ANI 番茄发布桥接（fanqie_agent + agent 子命令）的零浏览器单测。

运行: python tests/test_agent_publish.py
只依赖标准库；Playwright 不可用时与 fu 相关的断言自动跳过。
"""
import hashlib
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
from datetime import datetime, timedelta, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import fanqie_agent as fa  # noqa: E402

HAS_PLAYWRIGHT = importlib.util.find_spec("playwright") is not None
if HAS_PLAYWRIGHT:
    import fanqie_upload as fu  # noqa: E402

FAILED = []


def check(label, cond, detail=""):
    print(("  [PASS] " if cond else "  [FAIL] ") + label
          + (f"  <- {detail}" if (detail and not cond) else ""))
    if not cond:
        FAILED.append(label)


def expect_error(label, code, fn, *args, **kwargs):
    try:
        fn(*args, **kwargs)
    except fa.AgentError as exc:
        check(label, exc.code == code, f"实际 {exc.code}: {exc.message}")
        return exc
    except Exception as exc:  # noqa: BLE001
        check(label, False, f"抛出非 AgentError: {type(exc).__name__}: {exc}")
        return None
    check(label, False, "没有抛出 AgentError")
    return None


TZ = timezone(timedelta(hours=8))
NOW = datetime(2026, 12, 25, 16, 0, 0, tzinfo=TZ)


def write_upload(upload_dir: Path, number: int, title: str, body: str,
                 volume: str = "第1卷 争命", *, raw: str | None = None) -> Path:
    d = upload_dir / volume
    d.mkdir(parents=True, exist_ok=True)
    p = d / f"第{number:03d}章_{title}.txt"
    text = raw if raw is not None else f"第{number}章 {title}\n\n{body}\n"
    p.write_bytes(text.encode("utf-8"))
    return p


def make_intent(tmp: Path, chapters, *, mode="draft", use_ai=True, schedule=None,
                book_id="123456", book_name=None, audit_passed=True,
                write_files=True) -> Path:
    novel_dir = tmp / "novel"
    upload_dir = novel_dir / "05_番茄上传版"
    upload_dir.mkdir(parents=True, exist_ok=True)
    entries = []
    for i, (number, title, body) in enumerate(chapters):
        volume = "第1卷 争命" if number <= 2 else "第2卷 归途"
        raw = None
        if write_files:
            p = write_upload(upload_dir, number, title, body, volume)
            raw = p.read_bytes()
        else:
            raw = f"第{number}章 {title}\n\n{body}\n".encode("utf-8")
        entries.append({
            "number": number,
            "title": title,
            "volumeDir": volume,
            "path": f"{volume}/第{number:03d}章_{title}.txt",
            "fileSha256": hashlib.sha256(raw).hexdigest(),
            "bytes": len(raw),
        })
    doc = {
        "schema": fa.INTENT_SCHEMA,
        "novelDir": str(novel_dir),
        "uploadDir": str(upload_dir),
        "bookId": book_id,
        "mode": mode,
        "useAi": use_ai,
        "final": False,
        "audit": {
            "passed": audit_passed,
            "platformRulesVersion": "2026-12-24",
            "checkedAt": "2026-12-25T15:00:00+08:00",
        },
        "chapters": entries,
    }
    if book_name:
        doc["bookName"] = book_name
    if mode == "schedule":
        doc["schedule"] = schedule or {"time": "12:00,20:00", "perDay": 2}
    p = novel_dir / "intent.json"
    p.write_text(json.dumps(doc, ensure_ascii=False, indent=2), encoding="utf-8")
    return p


def platform(chapters=(), drafts=(), volumes=(), book=None):
    out = {
        "chapters": [
            {
                "number": n,
                "title": t,
                "titleKey": fa.normalize_title_key(t, n),
                "displayStatus": status,
                "unpublished": status not in (1, 5),
                "timerTime": timer,
                "pos": i,
                "volumeName": "第一卷：争命",
            }
            for i, (n, t, status, timer) in enumerate(chapters)
        ],
        "drafts": [
            {"number": n, "title": t, "titleKey": fa.normalize_title_key(t, n)}
            for n, t in drafts
        ],
        "volumes": [{"id": str(i + 1), "name": name} for i, name in enumerate(volumes)],
    }
    if book is not None:
        out["book"] = book
    return out


def codes(plan):
    return [b["code"] for b in plan["blockingIssues"]]


# ---------------------------------------------------------------------------
print("== 上传版纯文本解析 ==")
r = fa.parse_plain_upload_text("\ufeff第1章 开端\r\n\r\n**他说**：“#不是标题”\r\n\r\n> 也不是引用\n- 列表保持原样\n")
check("BOM/CRLF 归一后正文保留 Markdown 字符", r["body"] == "**他说**：“#不是标题”\n> 也不是引用\n- 列表保持原样", r["body"])
check("首行被剥离", r["firstLine"] == "第1章 开端")
check("bodySha256 与正文一致", r["bodySha256"] == hashlib.sha256(r["body"].encode("utf-8")).hexdigest())
check("章号/标题正确", (r["number"], r["title"]) == (1, "开端"))
expect_error("缺首行标题", "INVALID_UPLOAD_FIRST_LINE", fa.parse_plain_upload_text, "正文第一行\n第二行")
expect_error("首行带 # 不被接受", "INVALID_UPLOAD_FIRST_LINE", fa.parse_plain_upload_text, "# 第1章 开端\n正文")
expect_error("正文为空", "UPLOAD_BODY_EMPTY", fa.parse_plain_upload_text, "第1章 开端\n\n   \n")
expect_error("文件名章号不一致", "UPLOAD_CHAPTER_MISMATCH", fa.parse_plain_upload_text, "第1章 开端\n正文", filename="第002章_开端.txt")
expect_error("文件名标题不一致", "UPLOAD_TITLE_MISMATCH", fa.parse_plain_upload_text, "第1章 开端\n正文", filename="第001章_别的.txt")
expect_error("文件名格式非法", "INVALID_UPLOAD_FILENAME", fa.parse_plain_upload_text, "第1章 开端\n正文", filename="1.txt")
check("合法文件名通过", fa.parse_plain_upload_text("第1章 开端\n正文", filename="第001章_开端.txt")["number"] == 1)

if HAS_PLAYWRIGHT:
    print("== plain_text 不运行 Markdown 清洗（默认行为不变） ==")
    raw = "**他说**：“#不是标题”\n> 也不是引用\n- 列表保持原样"
    plain = fu._prepare_body(raw, plain_text=True)
    md = fu._prepare_body(raw)
    check("plain_text 保留星号/井号/引用/列表", plain == raw, plain)
    check("默认仍走 strip_md_formatting", md != raw and "**" not in md and "#不是标题" in md, md)
    check("plain_text 去空行但保留正文", fu._prepare_body("甲\n\n\n乙", plain_text=True) == "甲\n乙")
    check("plain_text 去空行", fu._prepare_body("甲\n\n乙", plain_text=True) == "甲\n乙")
    check("默认去空行", fu._prepare_body("甲\n\n乙") == "甲\n乙")
else:
    print("== SKIP plain_text 测试（Playwright 不可用） ==")

# ---------------------------------------------------------------------------
with tempfile.TemporaryDirectory() as td:
    tmp = Path(td)
    print("== load_intent ==")
    ip = make_intent(tmp, [(1, "开端", "正文一"), (2, "异变", "正文二"), (3, "归途", "正文三")])
    intent = fa.load_intent(ip)
    check("章号排序", [c["number"] for c in intent["chapters"]] == [1, 2, 3])
    check("targetVolume 保留卷号", intent["chapters"][0]["targetVolume"] == "第1卷：争命", intent["chapters"][0]["targetVolume"])
    check("targetVolume 第2卷", intent["chapters"][2]["targetVolume"] == "第2卷：归途", intent["chapters"][2]["targetVolume"])
    check("bodySha256 存在", len(intent["chapters"][0]["bodySha256"]) == 64)
    check("rawSha256 是 intent 文件 hash", intent["rawSha256"] == hashlib.sha256(ip.read_bytes()).hexdigest())
    check("bookName 缺省为 None", intent["bookName"] is None)

    ip_fail = make_intent(tmp / "fail", [(1, "开端", "正文")], audit_passed=False)
    expect_error("audit.passed=false 拒绝", "UPLOAD_AUDIT_NOT_PASSED", fa.load_intent, ip_fail)

    ip_ai = make_intent(tmp / "ai", [(1, "开端", "正文")])
    doc = json.loads(ip_ai.read_text(encoding="utf-8"))
    doc["useAi"] = "true"
    ip_ai.write_text(json.dumps(doc, ensure_ascii=False), encoding="utf-8")
    expect_error("useAi 必须是布尔值", "INVALID_INTENT", fa.load_intent, ip_ai)

    # hash 不匹配
    tmp_h = tmp / "hash"
    ip_h = make_intent(tmp_h, [(1, "开端", "正文")])
    doc = json.loads(ip_h.read_text(encoding="utf-8"))
    doc["chapters"][0]["fileSha256"] = "0" * 64
    ip_h.write_text(json.dumps(doc, ensure_ascii=False), encoding="utf-8")
    expect_error("文件 hash 不匹配", "UPLOAD_FILE_HASH_MISMATCH", fa.load_intent, ip_h)

    # 路径越界
    tmp_p = tmp / "path"
    ip_p = make_intent(tmp_p, [(1, "开端", "正文")])
    doc = json.loads(ip_p.read_text(encoding="utf-8"))
    doc["chapters"][0]["path"] = "../outside.txt"
    ip_p.write_text(json.dumps(doc, ensure_ascii=False), encoding="utf-8")
    expect_error("路径越出上传目录", "INVALID_INTENT", fa.load_intent, ip_p)

    # 卷目录与 path 不一致
    tmp_v = tmp / "vol"
    ip_v = make_intent(tmp_v, [(1, "开端", "正文")])
    doc = json.loads(ip_v.read_text(encoding="utf-8"))
    doc["chapters"][0]["volumeDir"] = "第9卷 别处"
    ip_v.write_text(json.dumps(doc, ensure_ascii=False), encoding="utf-8")
    expect_error("卷目录与路径不一致", "UPLOAD_VOLUME_PATH_MISMATCH", fa.load_intent, ip_v)

    # 章号不连续
    tmp_g = tmp / "gap"
    ip_g = make_intent(tmp_g, [(1, "开端", "正文"), (3, "归途", "正文")])
    expect_error("本地章号缺口", "LOCAL_CHAPTER_GAP", fa.load_intent, ip_g)

    # 重复章号
    tmp_d = tmp / "dup"
    ip_d = make_intent(tmp_d, [(1, "开端", "正文")])
    doc = json.loads(ip_d.read_text(encoding="utf-8"))
    doc["chapters"].append(dict(doc["chapters"][0]))
    ip_d.write_text(json.dumps(doc, ensure_ascii=False), encoding="utf-8")
    expect_error("本地重复章号", "LOCAL_DUPLICATE_CHAPTER", fa.load_intent, ip_d)

    # 正文为空
    tmp_e = tmp / "empty"
    ip_e = make_intent(tmp_e, [(1, "开端", "正文")])
    doc = json.loads(ip_e.read_text(encoding="utf-8"))
    target = Path(doc["uploadDir"]) / doc["chapters"][0]["path"]
    target.write_bytes("第1章 开端\n\n".encode("utf-8"))
    doc["chapters"][0]["fileSha256"] = hashlib.sha256(target.read_bytes()).hexdigest()
    doc["chapters"][0]["bytes"] = len(target.read_bytes())
    ip_e.write_text(json.dumps(doc, ensure_ascii=False), encoding="utf-8")
    expect_error("上传版正文为空", "UPLOAD_BODY_EMPTY", fa.load_intent, ip_e)

    # -----------------------------------------------------------------------
    print("== build_plan: 基础 append-only ==")
    ip3 = make_intent(tmp / "p3", [(1, "开端", "甲"), (2, "异变", "乙"), (3, "归途", "丙")])
    intent3 = fa.load_intent(ip3)

    p_empty = fa.build_plan(intent3, platform(), now=NOW, intent_path=str(ip3))
    check("空平台 → ready", p_empty["status"] == "ready", p_empty["summary"])
    check("空平台 → 全部 1..3", [i["number"] for i in p_empty["items"]] == [1, 2, 3])
    check("空平台 → 两卷都新建", [a["action"] for a in p_empty["volumeActions"]] == ["will_create", "will_create"], p_empty["volumeActions"])
    check("空平台 → already 为空", p_empty["alreadyOnPlatform"] == [])
    check("plan 带 intentPath", p_empty["intentPath"] == str(ip3))
    check("plan 带 bookName 字段", "bookName" in p_empty)

    p_tail = fa.build_plan(
        intent3,
        platform(chapters=[(1, "开端", 1, None), (2, "异变", 1, None)], volumes=["第一卷：争命"]),
        now=NOW,
    )
    check("已有 1..2 → 只发 3", [i["number"] for i in p_tail["items"]] == [3])
    check("已有 1..2 → already 两条", [a["number"] for a in p_tail["alreadyOnPlatform"]] == [1, 2])
    check("只待发第2卷 → 只规划第2卷新建", [a["action"] for a in p_tail["volumeActions"]] == ["will_create"], p_tail["volumeActions"])
    check("第3章排期为空", "schedule" not in p_tail["items"][0])

    p_tail2 = fa.build_plan(
        intent3,
        platform(chapters=[(1, "开端", 1, None)], volumes=["第一卷：争命"]),
        now=NOW,
    )
    check("第1卷复用、第2卷新建", [a["action"] for a in p_tail2["volumeActions"]] == ["reuse", "will_create"], p_tail2["volumeActions"])
    check("reuse 命中平台卷名", p_tail2["volumeActions"][0]["existingName"] == "第一卷：争命")

    p_done = fa.build_plan(
        intent3,
        platform(chapters=[(1, "开端", 1, None), (2, "异变", 1, None), (3, "归途", 1, None)]),
        now=NOW,
    )
    check("全部已有 → nothing_to_do", p_done["status"] == "nothing_to_do", p_done["summary"])
    check("nothing_to_do items 为空", p_done["items"] == [])

    # 平台章号连续但标题匹配忽略空白/大小写/全角
    p_norm = fa.build_plan(
        intent3,
        platform(chapters=[(1, "开 端", 1, None), (2, "异变", 1, None)], volumes=["第一卷：争命"]),
        now=NOW,
    )
    check("标题匹配忽略空白", p_norm["status"] == "ready" and [i["number"] for i in p_norm["items"]] == [3])

    # planId 稳定与敏感
    p_a = fa.build_plan(intent3, platform(), now=NOW)
    p_b = fa.build_plan(intent3, platform(), now=NOW)
    check("同输入 planId 相同", p_a["planId"] == p_b["planId"])
    p_c = fa.build_plan(intent3, platform(chapters=[(1, "开端", 1, None)]), now=NOW)
    check("平台快照变化 → planId 变化", p_a["planId"] != p_c["planId"])
    p_d = fa.build_plan(intent3, platform(), now=NOW + timedelta(seconds=1))
    check("生成时间变化 → planId 变化", p_a["planId"] != p_d["planId"])

    print("== build_plan: 阻断项 ==")
    p_gap = fa.build_plan(intent3, platform(chapters=[(1, "开端", 1, None), (3, "归途", 1, None)]), now=NOW)
    check("平台缺第2章 → REMOTE_GAP", "REMOTE_GAP" in codes(p_gap) and p_gap["status"] == "blocked", codes(p_gap))
    p_dup = fa.build_plan(intent3, platform(chapters=[(1, "开端", 1, None), (1, "开端", 1, None)]), now=NOW)
    check("平台重号 → REMOTE_DUPLICATE", "REMOTE_DUPLICATE" in codes(p_dup), codes(p_dup))
    p_ahead = fa.build_plan(intent3, platform(chapters=[(1, "开端", 1, None), (2, "异变", 1, None), (3, "归途", 1, None), (4, "多余", 1, None)]), now=NOW)
    check("平台多出第4章 → REMOTE_AHEAD", "REMOTE_AHEAD" in codes(p_ahead), codes(p_ahead))
    p_conf = fa.build_plan(intent3, platform(chapters=[(1, "完全不同的标题", 1, None)]), now=NOW)
    check("平台同号不同题 → REMOTE_TITLE_CONFLICT", "REMOTE_TITLE_CONFLICT" in codes(p_conf), codes(p_conf))
    p_book = fa.build_plan(
        fa.load_intent(make_intent(tmp / "book", [(1, "开端", "甲")], book_name="我的小说")),
        platform(book={"id": "123456", "name": "别的书"}), now=NOW,
    )
    check("书名不一致 → BOOK_MISMATCH", "BOOK_MISMATCH" in codes(p_book), codes(p_book))
    p_book_ok = fa.build_plan(
        fa.load_intent(make_intent(tmp / "book2", [(1, "开端", "甲")], book_name="我的小说")),
        platform(book={"id": "123456", "name": "我的 小说"}), now=NOW,
    )
    check("书名忽略空白一致 → 通过", "BOOK_MISMATCH" not in codes(p_book_ok), codes(p_book_ok))

    print("== build_plan: 草稿箱 ==")
    p_draft_skip = fa.build_plan(
        fa.load_intent(make_intent(tmp / "dr1", [(1, "开端", "甲"), (2, "异变", "乙")], mode="draft")),
        platform(drafts=[(1, "开端")]), now=NOW,
    )
    check("draft 模式同号同题草稿 → 跳过", [i["number"] for i in p_draft_skip["items"]] == [2])
    check("draft 模式 alreadyInDrafts 记录", [a["number"] for a in p_draft_skip["alreadyInDrafts"]] == [1])
    check("draft 模式状态 ready", p_draft_skip["status"] == "ready", p_draft_skip["status"])
    p_draft_all = fa.build_plan(
        fa.load_intent(make_intent(tmp / "dr2", [(1, "开端", "甲")], mode="draft")),
        platform(drafts=[(1, "开端")]), now=NOW,
    )
    check("draft 模式全部已在草稿箱 → nothing_to_do", p_draft_all["status"] == "nothing_to_do", p_draft_all["status"])
    p_draft_conf = fa.build_plan(
        fa.load_intent(make_intent(tmp / "dr3", [(1, "开端", "甲")], mode="draft")),
        platform(drafts=[(1, "别的标题")]), now=NOW,
    )
    check("draft 模式同号不同题 → DRAFT_CONFLICT", "DRAFT_CONFLICT" in codes(p_draft_conf), codes(p_draft_conf))
    for m in ("publish", "schedule"):
        p_other = fa.build_plan(
            fa.load_intent(make_intent(tmp / ("dr_" + m), [(1, "开端", "甲")], mode=m)),
            platform(drafts=[(1, "开端")]), now=NOW,
        )
        check(f"{m} 模式草稿占用 → DRAFT_CONFLICT", "DRAFT_CONFLICT" in codes(p_other), codes(p_other))

    print("== build_plan: 模式 ==")
    p_pub_pending = fa.build_plan(
        fa.load_intent(make_intent(tmp / "pub1", [(1, "开端", "甲"), (2, "异变", "乙")], mode="publish")),
        platform(chapters=[(1, "开端", 10, 1793000000)], volumes=["第一卷：争命"]), now=NOW,
    )
    check("publish 模式有未公开章 → PENDING_QUEUE", "PENDING_QUEUE" in codes(p_pub_pending), codes(p_pub_pending))
    p_pub_ok = fa.build_plan(
        fa.load_intent(make_intent(tmp / "pub2", [(1, "开端", "甲"), (2, "异变", "乙")], mode="publish")),
        platform(chapters=[(1, "开端", 1, None)], volumes=["第一卷：争命"]), now=NOW,
    )
    check("publish 模式已公开可追加 → ready", p_pub_ok["status"] == "ready", p_pub_ok["summary"])
    p_pub_empty = fa.build_plan(
        fa.load_intent(make_intent(tmp / "pub3", [(1, "开端", "甲")], mode="publish")),
        platform(), now=NOW,
    )
    check("publish 模式空书 → ready", p_pub_empty["status"] == "ready", p_pub_empty["status"])

    slots = [("2026-12-26", "12:00"), ("2026-12-26", "20:00"), ("2026-12-27", "12:00")]
    p_sched = fa.build_plan(
        fa.load_intent(make_intent(tmp / "sc1", [(1, "开端", "甲"), (2, "异变", "乙"), (3, "归途", "丙")], mode="schedule")),
        platform(), now=NOW, schedule_fn=lambda n: slots[:n],
    )
    check("schedule 模式 → 每章带精确日期时间", [i.get("schedule") for i in p_sched["items"]] == [
        {"date": "2026-12-26", "time": "12:00"},
        {"date": "2026-12-26", "time": "20:00"},
        {"date": "2026-12-27", "time": "12:00"},
    ], [i.get("schedule") for i in p_sched["items"]])
    check("schedule 模式 ready", p_sched["status"] == "ready", p_sched["summary"])
    check("schedule 摘要含排期", "2026-12-26 12:00" in p_sched["summary"], p_sched["summary"])
    p_sched_bad = fa.build_plan(
        fa.load_intent(make_intent(tmp / "sc2", [(1, "开端", "甲")], mode="schedule")),
        platform(), now=NOW, schedule_fn=lambda n: [],
    )
    check("schedule 槽位数量不符 → SCHEDULE_INVALID", "SCHEDULE_INVALID" in codes(p_sched_bad), codes(p_sched_bad))
    p_sched_none = fa.build_plan(
        fa.load_intent(make_intent(tmp / "sc3", [(1, "开端", "甲")], mode="schedule")),
        platform(), now=NOW,
    )
    check("schedule 无排期函数 → SCHEDULE_UNAVAILABLE", "SCHEDULE_UNAVAILABLE" in codes(p_sched_none), codes(p_sched_none))

    print("== build_plan: 分卷歧义 ==")
    p_vol_amb = fa.build_plan(
        fa.load_intent(make_intent(tmp / "v1", [(1, "开端", "甲")], mode="draft")),
        platform(volumes=["第一卷：争命", "第1卷 争命"]), now=NOW,
    )
    check("两卷同时匹配 → VOLUME_AMBIGUOUS", "VOLUME_AMBIGUOUS" in codes(p_vol_amb), codes(p_vol_amb))
    p_vol_pure = fa.build_plan(
        fa.load_intent(make_intent(tmp / "v2", [(1, "开端", "甲")], mode="draft")),
        platform(), now=NOW,
    )
    check("纯卷序号目标不自动新建", p_vol_pure["status"] == "ready" and p_vol_pure["volumeActions"][0]["action"] == "will_create", p_vol_pure["volumeActions"])
    # 目标卷为纯序号（无卷名）应被拒绝
    tmp_pure = tmp / "v3"
    ip_pure = make_intent(tmp_pure, [(1, "开端", "甲")], mode="draft")
    doc = json.loads(ip_pure.read_text(encoding="utf-8"))
    vol = "第1卷"
    d = Path(doc["uploadDir"]) / vol
    d.mkdir(parents=True, exist_ok=True)
    p = d / "第001章_开端.txt"
    raw = "第1章 开端\n\n甲\n".encode("utf-8")
    p.write_bytes(raw)
    doc["chapters"][0].update({"volumeDir": vol, "path": f"{vol}/第001章_开端.txt",
                               "fileSha256": hashlib.sha256(raw).hexdigest(), "bytes": len(raw)})
    ip_pure.write_text(json.dumps(doc, ensure_ascii=False), encoding="utf-8")
    p_pure = fa.build_plan(fa.load_intent(ip_pure), platform(), now=NOW)
    check("纯卷序号目标新建 → VOLUME_AMBIGUOUS", "VOLUME_AMBIGUOUS" in codes(p_pure), codes(p_pure))

    # -----------------------------------------------------------------------
    print("== verify_plan / verify_plan_local ==")
    plan = fa.build_plan(intent3, platform(), now=NOW)
    ok_plan = fa.verify_plan(plan, plan["planId"])
    check("正确确认号通过", ok_plan["planId"] == plan["planId"])
    tampered = json.loads(json.dumps(plan))
    tampered["items"][0]["title"] = "被篡改"
    expect_error("计划被改 → PLAN_TAMPERED", "PLAN_TAMPERED", fa.verify_plan, tampered, tampered["planId"])
    expect_error("确认号不匹配 → CONFIRMATION_MISMATCH", "CONFIRMATION_MISMATCH", fa.verify_plan, plan, "0" * 64)
    blocked = fa.build_plan(intent3, platform(chapters=[(1, "开端", 1, None), (3, "归途", 1, None)]), now=NOW)
    expect_error("blocked 计划不可执行 → PLAN_NOT_READY", "PLAN_NOT_READY", fa.verify_plan, blocked, blocked["planId"])

    parsed = fa.verify_plan_local(plan)
    check("verify_plan_local 返回章号→正文", set(parsed) == {1, 2, 3} and parsed[1]["body"] == "甲", parsed.get(1, {}).get("body"))
    upload_dir = Path(intent3["uploadDir"])
    target = upload_dir / plan["items"][0]["path"]
    original = target.read_bytes()
    target.write_bytes(original + b"\n" + "新增一行".encode("utf-8"))
    expect_error("计划确认后文件变化 → PLAN_STALE", "PLAN_STALE", fa.verify_plan_local, plan)
    target.write_bytes(original)

    print("== PlanLock ==")
    lock_path = tmp / "plans" / "p.lock"
    with fa.PlanLock(lock_path):
        expect_error("重入锁 → PLAN_LOCKED", "PLAN_LOCKED", fa.PlanLock(lock_path).__enter__)
    check("锁退出后文件清理", not lock_path.exists())
    with fa.PlanLock(lock_path):
        check("锁释放后可重新获取", lock_path.exists())
    check("第二次退出后清理", not lock_path.exists())

    print("== write_plan 路径保护 ==")
    expect_error("计划不能写进上传目录", "INVALID_PLAN_PATH", fa.write_plan, upload_dir / "plan.json", plan, upload_dir=upload_dir)
    out = tmp / "06_发布辅助" / "fanqie-publish" / "plans" / "p.json"
    fa.write_plan(out, plan)
    check("正常写出并回读", fa.read_plan_file(out)["planId"] == plan["planId"])

# ---------------------------------------------------------------------------
if HAS_PLAYWRIGHT:
    print("== _agent_normalize_platform ==")
    raw_items = [
        {"title": "第1章 开端", "display_status": 1, "index": 10000, "pos": 0, "volume_name": "第一卷：争命"},
        {"title": "第2章 异变", "display_status": 10, "timer_time": 1793000000, "index": 10001, "pos": 1, "volume_name": "第一卷：争命"},
        {"title": "第3章 归途", "display_status": 4, "index": 10002, "pos": 2, "volume_name": "第一卷：争命"},
    ]
    snap = fu._agent_normalize_platform(
        raw_items,
        [{"title": "第4章 草稿", "word_number": 100}, {"title": "第5章 草稿", "word_number": 200}],
        [{"volume_id": 11, "volume_name": "第一卷：争命"}],
        book={"id": "123456", "name": "我的小说"},
    )
    check("章节号解析", [c["number"] for c in snap["chapters"]] == [1, 2, 3])
    check("短标题剥离前缀", [c["title"] for c in snap["chapters"]] == ["开端", "异变", "归途"], [c["title"] for c in snap["chapters"]])
    check("unpublished 标记", [c["unpublished"] for c in snap["chapters"]] == [False, True, True], [c["unpublished"] for c in snap["chapters"]])
    check("草稿号解析", [d["number"] for d in snap["drafts"]] == [4, 5])
    check("草稿短标题", [d["title"] for d in snap["drafts"]] == ["草稿", "草稿"])
    check("卷列表归一", snap["volumes"] == [{"id": "11", "name": "第一卷：争命"}], snap["volumes"])
    check("book 归一", snap["book"] == {"id": "123456", "name": "我的小说"}, snap.get("book"))
    check("titleKey 与 fa.normalize_title_key 同口径", snap["chapters"][0]["titleKey"] == fa.normalize_title_key("开端", 1))

    print("== _agent_fail_reasons / _agent_item_statuses ==")
    reasons = fu._agent_fail_reasons([("第2章 异变", "提交后平台查不到该章"), ("第3章 归途", "前方中止，未处理"), ("第4章 草稿", "用户取消，未处理")])
    check("失败清单按章号归并", set(reasons) == {2, 3, 4}, reasons)

    mk_plan = {
        "mode": "publish",
        "items": [
            {"number": n, "title": t, "titleKey": fa.normalize_title_key(t, n)}
            for n, t in [(1, "开端"), (2, "异变"), (3, "归途")]
        ],
    }
    verification = [
        {"number": 1, "titleKey": fa.normalize_title_key("开端", 1)},
    ]
    st = fu._agent_item_statuses(mk_plan, verification, None, [("第2章 异变", "提交后平台查不到该章"), ("第3章 归途", "前方中止，未处理")])
    check("部分核实 → partial", st["status"] == "partial", st["status"])
    check("逐章状态", [(x["number"], x["status"]) for x in st["items"]] == [(1, "verified"), (2, "failed"), (3, "not_attempted")], st["items"])
    check("counts 正确", st["counts"] == {"verified": 1, "failed": 1, "not_attempted": 1, "unverified": 0}, st["counts"])
    st_ok = fu._agent_item_statuses(mk_plan, [{"number": i["number"], "titleKey": i["titleKey"]} for i in mk_plan["items"]], None, [])
    check("全部核实 → completed", st_ok["status"] == "completed" and st_ok["counts"]["verified"] == 3)
    st_none = fu._agent_item_statuses(mk_plan, None, "网络超时", [])
    check("无法复核 → unverified", st_none["status"] == "unverified" and all(x["status"] == "unverified" for x in st_none["items"]), st_none)
    st_none2 = fu._agent_item_statuses(mk_plan, None, "网络超时", [("第1章 开端", "提交失败")])
    check("无法复核且有失败原因 → unverified", st_none2["status"] == "unverified" and st_none2["items"][0]["status"] == "unverified")
    st_none3 = fu._agent_item_statuses(mk_plan, None, "网络超时", [("第1章 开端", "前方中止，未处理")])
    check("无法复核且仅未尝试 → not_attempted", st_none3["items"][0]["status"] == "not_attempted", st_none3["items"][0])
    st_fail = fu._agent_item_statuses(mk_plan, [], None, [("第1章 开端", "提交失败")])
    check("平台复核为空且全失败 → failed", st_fail["status"] == "failed" and all(x["status"] == "failed" for x in st_fail["items"]), st_fail)
    st_draft = fu._agent_item_statuses({"mode": "draft", "items": mk_plan["items"][:1]}, [], None, [])
    check("草稿复核缺失提示草稿箱", "草稿箱" in st_draft["items"][0]["error"], st_draft["items"][0]["error"])
else:
    print("== SKIP fu 相关测试（Playwright 不可用） ==")

# ---------------------------------------------------------------------------
print("== agent CLI 冒烟 ==")
env = dict(os.environ, PYTHONUTF8="1", PYTHONIOENCODING="utf-8")
for sub in ("agent", "agent books", "agent plan", "agent apply"):
    args = [sys.executable, str(ROOT / "fanqie_upload.py")] + sub.split() + ["-h"]
    r = subprocess.run(args, capture_output=True, text=True, encoding="utf-8", errors="replace", cwd=str(ROOT))
    check(f"{sub} -h 退出 0", r.returncode == 0, r.stderr[-200:] if r.returncode else "")

if HAS_PLAYWRIGHT:
    r = subprocess.run([sys.executable, str(ROOT / "fanqie_upload.py"), "agent"], capture_output=True, text=True,
                       encoding="utf-8", errors="replace", cwd=str(ROOT), env=env)
    payload = None
    try:
        payload = json.loads(r.stdout)
    except Exception:  # noqa: BLE001
        payload = None
    check("agent 无子命令 → stdout 单 JSON + exit 2", r.returncode == 2 and isinstance(payload, dict) and payload.get("ok") is False and payload.get("code") == "INVALID_ARGS",
          f"rc={r.returncode} stdout={r.stdout[:120]!r}")

    r = subprocess.run([sys.executable, str(ROOT / "fanqie_upload.py"), "agent", "apply", "--plan", str(ROOT / "no-such-plan.json"), "--confirm-plan", "x"],
                       capture_output=True, text=True, encoding="utf-8", errors="replace", cwd=str(ROOT), env=env)
    payload = None
    try:
        payload = json.loads(r.stdout)
    except Exception:  # noqa: BLE001
        payload = None
    check("apply 计划不存在 → exit 3 + PLAN_NOT_FOUND", r.returncode == 3 and isinstance(payload, dict) and payload.get("code") == "PLAN_NOT_FOUND",
          f"rc={r.returncode} stdout={r.stdout[:160]!r} stderr={r.stderr[-160:]!r}")

    # 仅在不存在真实登录态时验证「未登录」路径，避免测试去启动浏览器碰真实账号。
    if not (ROOT / ".auth_state.json").exists():
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            ip = make_intent(tmp, [(1, "开端", "甲")], mode="publish")
            r = subprocess.run([sys.executable, str(ROOT / "fanqie_upload.py"), "agent", "plan", "--intent", str(ip), "--plan-out", str(tmp / "plan.json")],
                               capture_output=True, text=True, encoding="utf-8", errors="replace", cwd=str(ROOT), env=env)
            payload = None
            try:
                payload = json.loads(r.stdout)
            except Exception:  # noqa: BLE001
                payload = None
            check("plan 未登录 → 单 JSON + exit 3 + AUTH_REQUIRED",
                  isinstance(payload, dict) and payload.get("ok") is False and payload.get("code") == "AUTH_REQUIRED"
                  and r.returncode == 3 and not (tmp / "plan.json").exists(),
                  f"rc={r.returncode} stdout={r.stdout[:200]!r} stderr={r.stderr[-200:]!r}")
    else:
        print("  [SKIP] plan 未登录路径（本机存在 .auth_state.json，避免触碰真实账号）")

print()
if FAILED:
    print(f"FAILED {len(FAILED)}:")
    for f in FAILED:
        print("  -", f)
    sys.exit(1)
print("全部通过")
