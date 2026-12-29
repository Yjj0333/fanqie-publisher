# -*- coding: utf-8 -*-
"""机器调用接口（skill/agent）的纯逻辑层。

这里不做任何浏览器操作，也不读取登录态：只负责
  1. 读取并校验 ANI 小说 skill 产出的「番茄上传版」纯文本；
  2. 校验 intent / plan 的结构、hash 与确认号；
  3. 根据平台章节/草稿/分卷快照计算 append-only 发布计划。

真正开浏览器、写平台仍在 fanqie_upload.py 里，复用既有发布原语。
这样计划与幂等规则可以零浏览器单测。
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import unicodedata
import uuid
from datetime import datetime
from pathlib import Path
from typing import Any, Callable

INTENT_SCHEMA = "ani-fanqie-publish-intent/v1"
PLAN_SCHEMA = "fanqie-agent-plan/v1"
RESULT_SCHEMA = "fanqie-agent-result/v1"
PLAN_TOOL_VERSION = "1"

MODES = ("draft", "schedule", "publish")
MODE_LABELS = {"draft": "存草稿", "schedule": "定时发布", "publish": "立即发布"}

EXIT_OK = 0
EXIT_INTERNAL = 1
EXIT_INPUT = 2
EXIT_NEEDS_AUTHOR = 3
EXIT_UNVERIFIED = 4

VOLUME_DIR_RE = re.compile(r"^第(\d+)卷(?:\s+(.+))?$")
UPLOAD_FILE_RE = re.compile(r"^第(\d{3})章_(.+)\.txt$")
FIRST_LINE_RE = re.compile(r"^第(\d+)章\s+(.+)$")


class AgentError(RuntimeError):
    """带稳定 code 与退出码的机器接口错误。"""

    def __init__(self, code: str, message: str, *, exit_code: int = EXIT_NEEDS_AUTHOR,
                 details: dict | None = None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.exit_code = exit_code
        self.details = details or {}


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def canonical_json(obj: Any) -> str:
    return json.dumps(obj, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def sha256_bytes(raw: bytes) -> str:
    return hashlib.sha256(raw).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def normalize_title_key(title: str, number: int | None = None) -> str:
    """与 fanqie_upload._title_key 同口径：NFKC、去空白、忽略大小写与末尾 (N)。"""
    text = unicodedata.normalize("NFKC", title or "")
    if number is not None:
        text = re.sub(rf"\({number}\)$", "", text)
    return re.sub(r"\s+", "", text).casefold()


def strip_plain_body(text: str) -> str:
    """上传版纯正文的最终入框形态：只归一换行、去空行，不改任何正文字符。"""
    normalized = (text or "").replace("\r\n", "\n").replace("\r", "\n")
    return "\n".join(line for line in normalized.splitlines() if line.strip())


def parse_plain_upload_text(text: str, *, filename: str = "") -> dict:
    """解析 ANI 上传版 TXT：首行「第N章 短标题」+ 空行 + 纯正文。

    这是独立于 parse_md_file 的格式：上传版是已经清洗好的成品，首行不带 #，
    且不能把首行当正文再发一遍。文件名若给出则同时校验章号与短标题一致。
    """
    if text.startswith("\ufeff"):
        text = text[1:]
    lines = text.replace("\r\n", "\n").replace("\r", "\n").split("\n")
    if not lines or not lines[0].strip():
        raise AgentError("INVALID_UPLOAD_FIRST_LINE", "上传版 TXT 首行为空。", exit_code=EXIT_INPUT)
    first = lines[0].strip()
    m = FIRST_LINE_RE.match(first)
    if not m:
        raise AgentError(
            "INVALID_UPLOAD_FIRST_LINE",
            f"上传版 TXT 首行必须是「第N章 短标题」：实际为「{first[:40]}」",
            exit_code=EXIT_INPUT,
        )
    number = int(m.group(1))
    title = m.group(2).strip()
    if number < 1 or not title:
        raise AgentError("INVALID_UPLOAD_FIRST_LINE", f"上传版首行章号/标题非法：{first}", exit_code=EXIT_INPUT)

    if filename:
        fm = UPLOAD_FILE_RE.match(filename)
        if not fm:
            raise AgentError(
                "INVALID_UPLOAD_FILENAME",
                f"上传版文件名必须是「第NNN章_短标题.txt」：实际为 {filename}",
                exit_code=EXIT_INPUT,
            )
        file_num = int(fm.group(1))
        file_title = fm.group(2)
        if file_num != number:
            raise AgentError(
                "UPLOAD_CHAPTER_MISMATCH",
                f"文件名章号（第{file_num}章）与首行章号（第{number}章）不一致：{filename}",
                exit_code=EXIT_INPUT,
            )
        if file_title != title:
            raise AgentError(
                "UPLOAD_TITLE_MISMATCH",
                f"文件名短标题「{file_title}」与首行短标题「{title}」不一致：{filename}",
                exit_code=EXIT_INPUT,
            )

    raw_body = "\n".join(lines[1:]).strip()
    body = strip_plain_body(raw_body)
    if not body:
        raise AgentError("UPLOAD_BODY_EMPTY", f"第{number}章上传版正文为空。", exit_code=EXIT_INPUT)
    return {
        "number": number,
        "title": title,
        "firstLine": f"第{number}章 {title}",
        "body": body,
        "bodySha256": sha256_text(body),
        "chars": len(re.sub(r"\s+", "", body)),
    }


def read_plain_upload_file(path: Path) -> dict:
    try:
        raw = path.read_bytes()
    except OSError as exc:
        raise AgentError("UPLOAD_FILE_UNREADABLE", f"读取上传版失败：{path}：{exc}", exit_code=EXIT_INPUT) from exc
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise AgentError("UPLOAD_NOT_UTF8", f"上传版不是 UTF-8：{path}", exit_code=EXIT_INPUT) from exc
    parsed = parse_plain_upload_text(text, filename=path.name)
    parsed["fileSha256"] = sha256_bytes(raw)
    parsed["bytes"] = len(raw)
    return parsed


def _require_dict(value: Any, label: str) -> dict:
    if not isinstance(value, dict):
        raise AgentError("INVALID_INTENT", f"{label} 必须是 JSON 对象。", exit_code=EXIT_INPUT)
    return value


def _require_str(value: Any, label: str, *, pattern: str | None = None) -> str:
    if not isinstance(value, str) or not value.strip():
        raise AgentError("INVALID_INTENT", f"{label} 必须是非空字符串。", exit_code=EXIT_INPUT)
    text = value.strip()
    if pattern and not re.fullmatch(pattern, text):
        raise AgentError("INVALID_INTENT", f"{label} 格式非法：{text}", exit_code=EXIT_INPUT)
    return text


def _is_within(child: Path, parent: Path) -> bool:
    try:
        child.resolve().relative_to(parent.resolve())
        return True
    except ValueError:
        return False


def load_intent(path: Path) -> dict:
    """读取并完整校验 skill 写的 intent；返回带正文的标准 chapter 列表。"""
    try:
        raw = path.read_bytes()
    except OSError as exc:
        raise AgentError("INTENT_NOT_FOUND", f"无法读取发布 intent：{path}：{exc}", exit_code=EXIT_INPUT) from exc
    try:
        doc = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise AgentError("INVALID_INTENT", f"intent 不是合法 UTF-8 JSON：{exc}", exit_code=EXIT_INPUT) from exc
    doc = _require_dict(doc, "intent")
    if doc.get("schema") != INTENT_SCHEMA:
        raise AgentError("INVALID_INTENT", f"intent schema 必须是 {INTENT_SCHEMA}", exit_code=EXIT_INPUT)

    book_id = _require_str(doc.get("bookId"), "bookId", pattern=r"\d+")
    mode = _require_str(doc.get("mode"), "mode")
    if mode not in MODES:
        raise AgentError("INVALID_INTENT", f"mode 仅支持 {'/'.join(MODES)}，收到：{mode}", exit_code=EXIT_INPUT)
    use_ai = doc.get("useAi")
    if not isinstance(use_ai, bool):
        raise AgentError("INVALID_INTENT", "useAi 必须是布尔值（必须由作者明确申报）。", exit_code=EXIT_INPUT)
    final = doc.get("final", False)
    if not isinstance(final, bool):
        raise AgentError("INVALID_INTENT", "final 必须是布尔值。", exit_code=EXIT_INPUT)
    # 书名可选：skill 能从 novel-state 读到就带上，plan 阶段用来确认
    # 「这本本地稿」确实对应「这个 Book ID」，避免把 A 书发进 B 书。
    book_name = doc.get("bookName")
    if book_name is not None and (not isinstance(book_name, str) or not book_name.strip()):
        raise AgentError("INVALID_INTENT", "bookName 若提供必须是非空字符串。", exit_code=EXIT_INPUT)

    schedule = doc.get("schedule")
    if mode == "schedule":
        schedule = _require_dict(schedule, "schedule")
        time_spec = _require_str(schedule.get("time"), "schedule.time")
        per_day = schedule.get("perDay")
        if not isinstance(per_day, int) or isinstance(per_day, bool) or not 1 <= per_day <= 20:
            raise AgentError("INVALID_INTENT", "schedule.perDay 必须是 1–20 的整数。", exit_code=EXIT_INPUT)
        schedule = {"time": time_spec, "perDay": per_day}
    else:
        schedule = None

    audit = _require_dict(doc.get("audit"), "audit")
    if audit.get("passed") is not True:
        raise AgentError("UPLOAD_AUDIT_NOT_PASSED", "未经 audit-upload 通过的上传版不能生成发布计划。", exit_code=EXIT_NEEDS_AUTHOR)
    _require_str(audit.get("platformRulesVersion"), "audit.platformRulesVersion")
    _require_str(audit.get("checkedAt"), "audit.checkedAt")

    novel_dir = Path(_require_str(doc.get("novelDir"), "novelDir")).expanduser().resolve()
    upload_dir = Path(_require_str(doc.get("uploadDir"), "uploadDir")).expanduser().resolve()
    if not upload_dir.is_dir():
        raise AgentError("UPLOAD_DIR_MISSING", f"上传目录不存在：{upload_dir}", exit_code=EXIT_INPUT)

    raw_chapters = doc.get("chapters")
    if not isinstance(raw_chapters, list) or not raw_chapters:
        raise AgentError("INVALID_INTENT", "intent.chapters 必须是非空数组。", exit_code=EXIT_INPUT)

    chapters = []
    seen_numbers = set()
    for index, entry in enumerate(raw_chapters):
        item = _require_dict(entry, f"chapters[{index}]")
        number = item.get("number")
        if not isinstance(number, int) or isinstance(number, bool) or number < 1:
            raise AgentError("INVALID_INTENT", f"chapters[{index}].number 必须是正整数。", exit_code=EXIT_INPUT)
        if number in seen_numbers:
            raise AgentError("LOCAL_DUPLICATE_CHAPTER", f"intent 中第{number}章重复。", exit_code=EXIT_INPUT)
        seen_numbers.add(number)
        title = _require_str(item.get("title"), f"chapters[{index}].title")
        volume_dir = _require_str(item.get("volumeDir"), f"chapters[{index}].volumeDir")
        vm = VOLUME_DIR_RE.match(volume_dir)
        if not vm:
            raise AgentError("INVALID_VOLUME_DIR", f"卷目录名不符合「第N卷 卷名」：{volume_dir}", exit_code=EXIT_INPUT)
        rel = _require_str(item.get("path"), f"chapters[{index}].path")
        rel_path = Path(rel)
        if rel_path.is_absolute() or ".." in rel_path.parts:
            raise AgentError("INVALID_INTENT", f"章节路径必须是上传目录内的相对路径：{rel}", exit_code=EXIT_INPUT)
        abs_path = (upload_dir / rel_path).resolve()
        if not _is_within(abs_path, upload_dir):
            raise AgentError("INVALID_INTENT", f"章节路径越出上传目录：{rel}", exit_code=EXIT_INPUT)
        if len(rel_path.parts) != 2 or rel_path.parts[0] != volume_dir:
            raise AgentError("UPLOAD_VOLUME_PATH_MISMATCH", f"章节路径与 volumeDir 不一致：{rel}", exit_code=EXIT_INPUT)
        if not abs_path.is_file():
            raise AgentError("UPLOAD_FILE_MISSING", f"上传版文件不存在：{abs_path}", exit_code=EXIT_INPUT)
        parsed = read_plain_upload_file(abs_path)
        expected_hash = _require_str(item.get("fileSha256"), f"chapters[{index}].fileSha256")
        if parsed["fileSha256"] != expected_hash:
            raise AgentError("UPLOAD_FILE_HASH_MISMATCH", f"上传版在审计后被改动：{rel}", exit_code=EXIT_INPUT)
        expected_bytes = item.get("bytes")
        if not isinstance(expected_bytes, int) or isinstance(expected_bytes, bool) or expected_bytes != parsed["bytes"]:
            raise AgentError("UPLOAD_FILE_HASH_MISMATCH", f"上传版字节数与 intent 不一致：{rel}", exit_code=EXIT_INPUT)
        if parsed["number"] != number:
            raise AgentError("UPLOAD_CHAPTER_MISMATCH", f"{rel} 的章号与 intent 不一致。", exit_code=EXIT_INPUT)
        if parsed["title"] != title:
            raise AgentError("UPLOAD_TITLE_MISMATCH", f"{rel} 的短标题与 intent 不一致。", exit_code=EXIT_INPUT)

        target_volume = ""
        try:
            from fanqie_ext import volume_target
            target_volume = volume_target(volume_dir) or volume_dir
        except Exception:
            target_volume = volume_dir
        chapters.append({
            "number": number,
            "title": title,
            "titleKey": normalize_title_key(title, number),
            "volumeDir": volume_dir,
            "targetVolume": target_volume,
            "path": rel,
            "absPath": str(abs_path),
            "fileSha256": parsed["fileSha256"],
            "bytes": parsed["bytes"],
            "body": parsed["body"],
            "bodySha256": parsed["bodySha256"],
            "chars": parsed["chars"],
        })

    chapters.sort(key=lambda c: c["number"])
    numbers = [c["number"] for c in chapters]
    if numbers != list(range(1, len(numbers) + 1)):
        raise AgentError("LOCAL_CHAPTER_GAP", f"上传版章号必须从 1 连续递增：实际为 {numbers[:5]}…", exit_code=EXIT_INPUT)

    return {
        "schema": INTENT_SCHEMA,
        "rawSha256": sha256_bytes(raw),
        "novelDir": str(novel_dir),
        "uploadDir": str(upload_dir),
        "bookId": book_id,
        "bookName": book_name.strip() if isinstance(book_name, str) else None,
        "mode": mode,
        "useAi": use_ai,
        "final": final,
        "schedule": schedule,
        "audit": audit,
        "chapters": chapters,
    }


def title_matches(local_title_key: str, remote_title_key: str | None) -> bool:
    return bool(remote_title_key) and local_title_key == remote_title_key


def _issue(code: str, message: str, **extra: Any) -> dict:
    return {"code": code, "message": message, **extra}


def plan_volumes(existing_names: list[str], targets: list[str]) -> tuple[list[dict], list[dict]]:
    """按现有分卷创建规则生成 action；返回 (actions, blockingIssues)。"""
    from fanqie_ext import plan_volume_creation, volume_names_match

    actions: list[dict] = []
    blocks: list[dict] = []
    current = [str(n) for n in existing_names if str(n).strip()]
    for target in targets:
        hits = [n for n in existing_names if volume_names_match(n or "", target)]
        if len(hits) > 1:
            blocks.append(_issue("VOLUME_AMBIGUOUS", f"目标卷「{target}」同时匹配多个平台分卷：{'、'.join(hits)}"))
            continue
        if hits:
            actions.append({"target": target, "action": "reuse", "existingName": hits[0]})
            continue
        try:
            plan_volume_creation(current, [target])
        except ValueError as exc:
            blocks.append(_issue("VOLUME_AMBIGUOUS", f"目标卷「{target}」无法安全创建：{exc}"))
            continue
        current.append(target)
        actions.append({"target": target, "action": "will_create", "existingName": None})
    return actions, blocks


def build_plan(
    intent: dict,
    platform: dict,
    *,
    now: datetime | None = None,
    schedule_fn: Callable[[int], list[tuple[str, str]]] | None = None,
    intent_path: str | None = None,
) -> dict:
    """根据已校验 intent 与归一化的平台快照计算 append-only 计划。

    platform 结构（由 fanqie_upload 归一化，测试可直接构造）：
      chapters: [{number, title, titleKey, displayStatus, unpublished, timerTime, pos, volumeName}]
      drafts:   [{number, title, titleKey, wordNumber}]
      volumes:  [{id, name}]
    """
    now = now or datetime.now().astimezone()
    chapters = intent["chapters"]
    local_by_num = {c["number"]: c for c in chapters}
    local_max = len(chapters)
    mode = intent["mode"]
    blocks: list[dict] = []
    warnings: list[dict] = []

    raw_chapters = list(platform.get("chapters") or [])
    raw_drafts = list(platform.get("drafts") or [])
    volumes = list(platform.get("volumes") or [])
    book = platform.get("book") if isinstance(platform.get("book"), dict) else None

    # 书名核对：平台书名与 intent 声明的书名必须一致（忽略空白与大小写）。
    # 只在两边都有书名时比较；平台为空书也照样核对。
    local_book_name = intent.get("bookName")
    if book and local_book_name:
        norm = lambda s: re.sub(r"\s+", "", unicodedata.normalize("NFKC", str(s or ""))).casefold()
        if norm(book.get("name")) != norm(local_book_name):
            blocks.append(_issue(
                "BOOK_MISMATCH",
                f"平台 Book ID {intent['bookId']} 的书名是「{book.get('name')}」，"
                f"与本地作品名「{local_book_name}」不一致；疑似配错 Book ID。",
                platformName=book.get("name"),
                localName=local_book_name,
            ))

    by_num: dict[int, list[dict]] = {}
    for it in raw_chapters:
        num = it.get("number")
        if not isinstance(num, int) or num < 1:
            blocks.append(_issue(
                "REMOTE_UNPARSED_CHAPTER",
                f"平台存在无法解析章号的章节：{(it.get('titleRaw') or it.get('title') or '')[:30]}",
            ))
            continue
        by_num.setdefault(num, []).append(it)
    for num, rows in sorted(by_num.items()):
        if len(rows) > 1:
            blocks.append(_issue("REMOTE_DUPLICATE", f"平台第{num}章出现 {len(rows)} 次，无法确定平台状态。", chapter=num))

    present = sorted(by_num)
    platform_max = max(present) if present else 0
    missing = [n for n in range(1, platform_max + 1) if n not in by_num]
    if missing:
        preview = "、".join(f"第{n}章" for n in missing[:12])
        more = f" 等 {len(missing)} 章" if len(missing) > 12 else ""
        blocks.append(_issue("REMOTE_GAP", f"平台已有章号存在缺口：{preview}{more}；不能继续往后追加，请先人工处理。", chapters=missing))
    ahead = sorted(n for n in present if n > local_max)
    if ahead:
        blocks.append(_issue(
            "REMOTE_AHEAD",
            f"平台已存在本地上传版没有的章节（{'、'.join(f'第{n}章' for n in ahead[:12])}），本地稿可能落后或传错书。",
            chapters=ahead,
        ))
    title_conflicts = []
    for num in present:
        local = local_by_num.get(num)
        if not local:
            continue
        for remote in by_num[num]:
            if not title_matches(local["titleKey"], remote.get("titleKey")):
                title_conflicts.append({
                    "chapter": num,
                    "localTitle": local["title"],
                    "remoteTitle": remote.get("title"),
                })
    if title_conflicts:
        preview = "；".join(
            f"第{c['chapter']}章 本地「{c['localTitle']}」≠ 平台「{c['remoteTitle']}」"
            for c in title_conflicts[:4]
        )
        blocks.append(_issue("REMOTE_TITLE_CONFLICT", f"平台已有章的标题与本地不一致：{preview}", conflicts=title_conflicts))

    already_on_platform = []
    for num in range(1, min(platform_max, local_max) + 1):
        if num in by_num and num in local_by_num:
            already_on_platform.append({"number": num, "title": local_by_num[num]["title"], "source": "platform"})

    already_in_drafts: list[dict] = []
    draft_blocks: dict[int, dict] = {}
    if platform_max <= local_max and not blocks:
        for d in sorted(raw_drafts, key=lambda x: (x.get("number") is None, x.get("number") or 0, x.get("title") or "")):
            num = d.get("number")
            if not isinstance(num, int) or num < 1:
                warnings.append(_issue("DRAFT_UNRECOGNIZED", f"草稿箱中有无法解析章号的条目：{(d.get('titleRaw') or d.get('title') or '')[:30]}"))
                continue
            if num < 1 or num > local_max:
                warnings.append(_issue("DRAFT_OUT_OF_RANGE", f"草稿箱第{num}章不在本地已提交章号范围内，未处理。", chapter=num))
                continue
            local = local_by_num[num]
            if num in by_num:
                warnings.append(_issue("DRAFT_FOR_CHAPTER_ON_PLATFORM", f"平台已有第{num}章，草稿箱里还留有同章号草稿；不自动处理。", chapter=num))
                continue
            if not title_matches(local["titleKey"], d.get("titleKey")):
                draft_blocks[num] = _issue(
                    "DRAFT_CONFLICT",
                    f"草稿箱第{num}章标题「{d.get('title')}」与本地「{local['title']}」不一致，无法判断是否同一章。",
                    chapter=num,
                )
                continue
            if mode == "draft":
                already_in_drafts.append({"number": num, "title": local["title"], "source": "draft"})
            else:
                draft_blocks[num] = _issue(
                    "DRAFT_CONFLICT",
                    f"草稿箱里已有第{num}章「{d.get('title')}」，{MODE_LABELS.get(mode, mode)}前需先人工处理该草稿。",
                    chapter=num,
                )
        for issue in draft_blocks.values():
            blocks.append(issue)

    already_numbers = {a["number"] for a in already_on_platform} | {a["number"] for a in already_in_drafts}
    todo = [local_by_num[n] for n in range(1, local_max + 1) if n not in already_numbers]

    if mode == "publish":
        unpublished = [it for it in raw_chapters if it.get("unpublished")]
        if unpublished:
            nums = "、".join(f"第{it.get('number')}章" for it in unpublished[:12])
            blocks.append(_issue(
                "PENDING_QUEUE",
                f"平台仍有未公开/排期中的章节（{nums}）；立即发布会打乱队列顺序，请改用定时发布或处理后重试。",
                chapters=[it.get("number") for it in unpublished],
            ))

    actions: list[dict] = []
    targets: list[str] = []
    for local in todo:
        target = local["targetVolume"]
        if target not in targets:
            targets.append(target)
    if targets and not blocks:
        actions, volume_blocks = plan_volumes([str(v.get("name") or "") for v in volumes], targets)
        blocks.extend(volume_blocks)

    schedule_slots: list[tuple[str, str]] = []
    if mode == "schedule" and todo and not blocks:
        if schedule_fn is None:
            blocks.append(_issue("SCHEDULE_UNAVAILABLE", "缺少排期计算器，无法生成定时发布计划。"))
        else:
            try:
                schedule_slots = list(schedule_fn(len(todo)))
            except Exception as exc:
                blocks.append(_issue("SCHEDULE_INVALID", f"定时发布排期无法生成：{exc}"))
                schedule_slots = []
            if not blocks and len(schedule_slots) != len(todo):
                blocks.append(_issue("SCHEDULE_INVALID", "排期数量与待发章节数不一致。"))

    items: list[dict] = []
    for idx, local in enumerate(todo):
        item = {
            "number": local["number"],
            "title": local["title"],
            "titleKey": local["titleKey"],
            "volumeDir": local["volumeDir"],
            "volumeTarget": local["targetVolume"],
            "path": local["path"],
            "fileSha256": local["fileSha256"],
            "bodySha256": local["bodySha256"],
            "chars": local["chars"],
        }
        if mode == "schedule" and idx < len(schedule_slots):
            item["schedule"] = {"date": schedule_slots[idx][0], "time": schedule_slots[idx][1]}
        items.append(item)

    status = "blocked" if blocks else ("ready" if items else "nothing_to_do")
    book_id = intent["bookId"]
    if status == "blocked":
        summary = f"不能发布到 Book ID {book_id}：" + "；".join(b["message"] for b in blocks[:3])
    elif status == "nothing_to_do":
        summary = f"Book ID {book_id} 已包含本地全部 {local_max} 章，无需新建。"
    else:
        sched_text = ""
        if mode == "schedule" and items:
            first = items[0]["schedule"]
            last = items[-1]["schedule"]
            sched_text = f"；排期 {first['date']} {first['time']} → {last['date']} {last['time']}"
        summary = (
            f"将向 Book ID {book_id} 新建 {len(items)} 章（第{items[0]['number']}–{items[-1]['number']}章）；"
            f"模式：{MODE_LABELS[mode]}{sched_text}；AI 申报：{'是' if intent['useAi'] else '否'}。"
        )

    plan_body = {
        "schema": PLAN_SCHEMA,
        "toolVersion": PLAN_TOOL_VERSION,
        "createdAt": now.isoformat(timespec="seconds"),
        "intentSha256": intent["rawSha256"],
        "audit": {
            "passed": True,
            "platformRulesVersion": intent["audit"]["platformRulesVersion"],
            "checkedAt": intent["audit"]["checkedAt"],
        },
        "bookId": book_id,
        "bookName": intent.get("bookName"),
        "novelDir": intent["novelDir"],
        "uploadDir": intent["uploadDir"],
        "intentPath": str(intent_path) if intent_path else None,
        "mode": mode,
        "useAi": intent["useAi"],
        "final": intent.get("final", False),
        "schedule": intent.get("schedule"),
        "status": status,
        "summary": summary,
        "local": {
            "chapterCount": local_max,
            "chapters": [
                {
                    "number": c["number"],
                    "title": c["title"],
                    "titleKey": c["titleKey"],
                }
                for c in chapters
            ],
        },
        "items": items,
        "alreadyOnPlatform": already_on_platform,
        "alreadyInDrafts": already_in_drafts,
        "volumeActions": actions,
        "platformSnapshot": platform,
        "warnings": warnings,
        "blockingIssues": blocks,
    }
    plan_id = sha256_text(canonical_json(plan_body))
    plan = {"schema": PLAN_SCHEMA, "planId": plan_id, **plan_body}
    return plan


def compute_plan_id(plan: dict) -> str:
    body = {k: v for k, v in plan.items() if k != "planId"}
    return sha256_text(canonical_json(body))


def verify_plan(plan: Any, confirm_plan: str) -> dict:
    """apply 前的计划自校验：schema、内容 hash、确认号、状态。"""
    plan = _require_dict(plan, "plan")
    if plan.get("schema") != PLAN_SCHEMA:
        raise AgentError("INVALID_PLAN", f"plan schema 必须是 {PLAN_SCHEMA}", exit_code=EXIT_INPUT)
    actual = compute_plan_id(plan)
    if not plan.get("planId") or plan.get("planId") != actual:
        raise AgentError("PLAN_TAMPERED", "计划文件内容与 planId 不匹配（文件被改动或损坏）。", exit_code=EXIT_NEEDS_AUTHOR)
    if not confirm_plan or confirm_plan != actual:
        raise AgentError("CONFIRMATION_MISMATCH", "确认的 planId 与计划不一致；请重新查看计划后再确认。", exit_code=EXIT_NEEDS_AUTHOR)
    if plan.get("status") != "ready":
        raise AgentError(
            "PLAN_NOT_READY",
            f"该计划状态为 {plan.get('status')}，只有 ready 计划可以执行。",
            exit_code=EXIT_NEEDS_AUTHOR,
            details={"blockingIssues": plan.get("blockingIssues") or []},
        )
    if not isinstance(plan.get("items"), list) or not plan["items"]:
        raise AgentError("INVALID_PLAN", "ready 计划没有待发章节。", exit_code=EXIT_INPUT)
    return plan


def verify_plan_local(plan: dict) -> dict[int, dict]:
    """apply 时再次从磁盘读上传文件，确保计划所列内容没有在确认后变化。

    返回 {章号: 解析后的正文记录}，供执行器使用；不是只返回布尔值。
    """
    upload_dir = Path(str(plan.get("uploadDir") or "")).resolve()
    parsed_by_number: dict[int, dict] = {}
    for item in plan.get("items") or []:
        rel = str(item.get("path") or "")
        abs_path = (upload_dir / rel).resolve()
        if not _is_within(abs_path, upload_dir):
            raise AgentError("PLAN_STALE", f"计划中的章节路径非法：{rel}", exit_code=EXIT_NEEDS_AUTHOR)
        if not abs_path.is_file():
            raise AgentError("PLAN_STALE", f"计划确认后上传版被删除：{rel}", exit_code=EXIT_NEEDS_AUTHOR)
        try:
            parsed = read_plain_upload_file(abs_path)
        except AgentError as exc:
            raise AgentError("PLAN_STALE", f"计划确认后上传版失效：{rel}：{exc.message}", exit_code=EXIT_NEEDS_AUTHOR) from exc
        if parsed["fileSha256"] != item.get("fileSha256") or parsed["bodySha256"] != item.get("bodySha256"):
            raise AgentError("PLAN_STALE", f"计划确认后上传版内容发生变化：{rel}", exit_code=EXIT_NEEDS_AUTHOR)
        if parsed["number"] != item.get("number") or parsed["title"] != item.get("title"):
            raise AgentError("PLAN_STALE", f"计划确认后上传版章号/标题变化：{rel}", exit_code=EXIT_NEEDS_AUTHOR)
        parsed_by_number[parsed["number"]] = parsed
    return parsed_by_number


def read_plan_file(path: Path) -> dict:
    try:
        raw = path.read_bytes()
    except OSError as exc:
        raise AgentError("PLAN_NOT_FOUND", f"无法读取计划文件：{path}：{exc}", exit_code=EXIT_NEEDS_AUTHOR) from exc
    try:
        return json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise AgentError("INVALID_PLAN", f"计划文件不是合法 UTF-8 JSON：{exc}", exit_code=EXIT_INPUT) from exc


def atomic_write_text(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp-" + uuid.uuid4().hex[:8])
    try:
        with open(tmp, "w", encoding="utf-8", newline="\n") as fh:
            fh.write(text)
        os.replace(tmp, path)
    finally:
        try:
            if tmp.exists():
                tmp.unlink()
        except OSError:
            pass


def write_plan(path: Path, plan: dict, *, upload_dir: Path | None = None) -> None:
    path = path.expanduser().resolve()
    if upload_dir is not None and _is_within(path, upload_dir):
        raise AgentError(
            "INVALID_PLAN_PATH",
            f"计划文件不能写进上传扫描目录 {upload_dir}；请放到 06_发布辅助/ 等非扫描目录。",
            exit_code=EXIT_INPUT,
        )
    atomic_write_text(path, json.dumps(plan, ensure_ascii=False, indent=2) + "\n")


class PlanLock:
    """每份计划旁边的独占锁文件；不自动抢占疑似陈旧锁。"""

    def __init__(self, path: Path):
        self.path = path

    def __enter__(self):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        try:
            fd = os.open(str(self.path), os.O_CREAT | os.O_EXCL | os.O_WRONLY)
        except FileExistsError as exc:
            raise AgentError(
                "PLAN_LOCKED",
                f"已有发布任务正在使用该计划（锁文件 {self.path}）。确认没有进程运行后可人工删除陈旧锁。",
                exit_code=EXIT_NEEDS_AUTHOR,
            ) from exc
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(json.dumps({"pid": os.getpid(), "startedAt": now_iso()}, ensure_ascii=False))
        return self

    def __exit__(self, exc_type, exc, tb):
        try:
            self.path.unlink()
        except OSError:
            pass
        return False


def response(command: str, ok: bool, *, code: str | None = None, message: str = "", **extra: Any) -> dict:
    payload = {"schema": "fanqie-agent-response/v1", "ok": ok, "command": command}
    if code:
        payload["code"] = code
    if message:
        payload["message"] = message
    payload.update(extra)
    return payload
