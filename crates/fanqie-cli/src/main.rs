use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone};
use clap::{Parser, Subcommand};
use fanqie_browser::{
    classify_login_probe, profile_dir, read_book_list, wait_book_list_ready, BrowserOptions,
    BrowserSession, FANQIE_BOOK_MANAGE_URL, FANQIE_LOGIN_URL,
};
use fanqie_core::{
    audit_chapter_positions, audit_position_counts, build_chapter_holders, build_plan,
    check_platform_continuity, compute_remap, compute_schedule, deduplicate_titles,
    default_data_root, format_ts, load_intent, local_title_map, migrate_legacy_store,
    normalize_path, order_break_line, queue_state, read_plan_file, resolve_write_plan,
    review_block_headline, sanitize_account_name, scan_chapters, schedule_repair_plan,
    strip_md_formatting, validate_times, verify_content_matches_book_default, verify_plan,
    verify_plan_local, write_plan, ParsedChapter, PlatformItem, ScheduleSlots, MOVE_WINDOW_H,
    SAFETY_MINUTES,
};

#[derive(Parser, Debug)]
#[command(
    name = "fanqie-cli",
    version,
    about = "番茄作家批量上传工具的 Rust 核心命令行（当前为只读预览）"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 扫描章节目录并输出章节预览
    Preview {
        /// 章节目录
        directory: PathBuf,
        /// 输出 JSON（便于与 Python 版逐项对比）
        #[arg(long)]
        json: bool,
        /// 同时清洗 Markdown 格式
        #[arg(long)]
        strip_markdown: bool,
        /// 对重复标题追加章节号后缀
        #[arg(long)]
        dedupe: bool,
    },
    /// 计算定时发布排期（只读预览）
    Schedule {
        /// 起始日期 YYYY-MM-DD
        #[arg(long)]
        start: String,
        /// 发布时间点，逗号分隔，如 08:00,12:00,20:00
        #[arg(long, default_value = "08:00")]
        times: String,
        /// 每天章数
        #[arg(long, default_value_t = 2)]
        per_day: usize,
        /// 要排的章节数
        #[arg(long)]
        count: usize,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 根据平台章节 JSON 做缺口体检（只读）
    Audit {
        /// 平台章节数组 JSON 文件
        #[arg(long)]
        items: PathBuf,
        /// 当前时间戳；不传则用本机当前时间
        #[arg(long)]
        now: Option<i64>,
        /// 已发布章可申请移动的窗口小时数
        #[arg(long, default_value_t = MOVE_WINDOW_H)]
        window_h: i64,
        /// 输出完整 JSON 报告
        #[arg(long)]
        json: bool,
    },
    /// 生成「一键修复排期」方案（只读，不写平台）
    Repair {
        /// 平台章节数组 JSON 文件
        #[arg(long)]
        items: PathBuf,
        /// 发布时间点
        #[arg(long, default_value = "08:00,12:00,20:00")]
        times: String,
        /// 每天章数
        #[arg(long, default_value_t = 2)]
        per_day: usize,
        /// 当前时间戳；不传则用本机当前时间
        #[arg(long)]
        now: Option<i64>,
        /// 输出 JSON 方案
        #[arg(long)]
        json: bool,
    },
    /// 计算重排计划与写入顺序（只读，不写平台）
    Remap {
        /// 平台章节数组 JSON 文件
        #[arg(long)]
        items: PathBuf,
        /// 当前时间戳；不传则用本机当前时间
        #[arg(long)]
        now: Option<i64>,
        /// 发布前安全余量（分钟）
        #[arg(long, default_value_t = SAFETY_MINUTES)]
        safety_minutes: i64,
        /// 把已公开章也纳入改写（代价高，默认关闭）
        #[arg(long)]
        include_published: bool,
        /// 真正排写入顺序：同时解析闭环
        #[arg(long)]
        resolve: bool,
        /// 真实正文缓冲章号，逗号分隔，如 99,100
        #[arg(long, default_value = "")]
        buffers: String,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 发布前核查平台章节目录连续性与错位（只读）
    Check {
        /// 平台章节数组 JSON 文件
        #[arg(long)]
        items: PathBuf,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 抽查本地书稿与平台作品标题是否属于同一本书（只读）
    Titles {
        /// 平台章节数组 JSON 文件
        #[arg(long)]
        items: PathBuf,
        /// 本地章节目录
        #[arg(long)]
        chapters: PathBuf,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 根据上传版 intent 与平台快照生成 append-only 发布计划（不写平台）
    AgentPlan {
        /// 上传版 intent JSON 文件
        #[arg(long)]
        intent: PathBuf,
        /// 归一化后的平台快照 JSON 文件
        #[arg(long)]
        platform: PathBuf,
        /// 当前时间，RFC3339；不传则用本机当前时间
        #[arg(long)]
        now: Option<String>,
        /// 可选：把生成的计划写入该文件
        #[arg(long)]
        plan_out: Option<PathBuf>,
        /// 输出完整计划 JSON
        #[arg(long)]
        json: bool,
    },
    /// 校验计划 hash、确认号，并可再次核对本地上传版是否变化
    AgentVerify {
        /// 计划 JSON 文件
        #[arg(long)]
        plan: PathBuf,
        /// 作者确认的 planId
        #[arg(long)]
        confirm: String,
        /// 同时重新读取并核对 plan 中的上传版文件
        #[arg(long)]
        local: bool,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 把旧版脚本目录的配置、状态和账号会话迁移到新的数据目录
    Migrate {
        /// 旧版脚本目录（含 config.json / .auth_*.json）
        #[arg(long)]
        legacy: PathBuf,
        /// 新的应用数据目录
        #[arg(long)]
        target: PathBuf,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 启动无头浏览器做一次 CDP/JS 冒烟（不访问番茄）
    BrowserSmoke {
        /// 指定 Chromium/Edge 可执行文件
        #[arg(long)]
        executable: Option<PathBuf>,
    },
    /// 只读打开番茄作家后台并检查登录页/会话状态
    BrowserProbe {
        /// 要打开的 URL
        #[arg(long, default_value = "https://fanqienovel.com/writer/zone/")]
        url: String,
        /// 指定 Chromium/Edge 可执行文件
        #[arg(long)]
        executable: Option<PathBuf>,
        /// 浏览器用户数据目录；不传则用临时目录
        #[arg(long)]
        profile: Option<PathBuf>,
        /// 旧版 Playwright storage state（.auth_*.json）
        #[arg(long)]
        storage_state: Option<PathBuf>,
        /// 显示浏览器窗口
        #[arg(long)]
        headed: bool,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 只读打开作品管理页，读取作品列表与页面就绪状态
    BrowserBooks {
        /// 指定 Chromium/Edge 可执行文件
        #[arg(long)]
        executable: Option<PathBuf>,
        /// 浏览器用户数据目录；不传则用临时目录
        #[arg(long)]
        profile: Option<PathBuf>,
        /// 旧版 Playwright storage state（.auth_*.json）
        #[arg(long)]
        storage_state: Option<PathBuf>,
        /// 显示浏览器窗口
        #[arg(long)]
        headed: bool,
        /// 等待作品列表渲染的秒数
        #[arg(long, default_value_t = 15)]
        timeout_s: u64,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 打开有头浏览器登录番茄，检测成功后自动保存账号 storage state
    BrowserLogin {
        /// 本地账号名（用于区分多个账号，不是番茄笔名）
        #[arg(long, default_value = "default")]
        name: String,
        /// 保存的 storage state 路径；默认放在应用数据目录
        #[arg(long)]
        out: Option<PathBuf>,
        /// 浏览器用户数据目录；默认按账号放在应用数据目录
        #[arg(long)]
        profile: Option<PathBuf>,
        /// 指定 Chromium/Edge 可执行文件
        #[arg(long)]
        executable: Option<PathBuf>,
        /// 等待登录完成的秒数
        #[arg(long, default_value_t = 300)]
        timeout_s: u64,
        /// 无头模式（通常仅用于已有会话的自动测试）
        #[arg(long)]
        headless: bool,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Preview {
            directory,
            json,
            strip_markdown,
            dedupe,
        } => {
            let mut scan = scan_chapters(&directory)?;
            if dedupe {
                deduplicate_titles(&mut scan.chapters);
            }
            if strip_markdown {
                for chapter in scan.chapters.iter_mut() {
                    chapter.content = strip_md_formatting(&chapter.content);
                }
            }

            if json {
                println!("{}", serde_json::to_string_pretty(&scan.chapters)?);
            } else {
                print_preview(&scan.chapters);
            }

            if !scan.skipped.is_empty() {
                eprintln!("跳过 {} 个无法读取的文件：", scan.skipped.len());
                for (path, reason) in &scan.skipped {
                    eprintln!("  {}: {}", path.display(), reason);
                }
            }
        }
        Commands::Schedule {
            start,
            times,
            per_day,
            count,
            json,
        } => {
            let outcome = compute_schedule(count, &start, &times, per_day)
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&outcome.slots)?);
            } else {
                for (index, (date, time)) in outcome.slots.iter().enumerate() {
                    println!("{}\t{}\t{}", index + 1, date, time);
                }
                println!("\n共 {} 章", outcome.slots.len());
            }
            if outcome.adjusted {
                eprintln!("排期：个别时刻冲突/临近午夜，已自动微调以保证同日时刻唯一且顺序不乱。");
            }
            if outcome.saturated {
                eprintln!(
                    "排期：当天章节过多，一天 24 小时排不下唯一时刻，部分章节时刻可能重复，平台可能拒绝。"
                );
            }
        }
        Commands::Audit {
            items,
            now,
            window_h,
            json,
        } => {
            let items = read_items(&items)?;
            let report = audit_chapter_positions(&items, now, window_h);
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let (unpublished, in_window, expired) = audit_position_counts(&report);
                println!("A 未公开段错位: {unpublished} 章");
                println!("B 已公开·窗口内可移动: {in_window} 章");
                println!("C 已公开·超窗口: {expired} 章");
                println!(
                    "已发布段错位（位置 != 章号）: {} 章",
                    report.misplaced_pub.len()
                );
                if let Some(block) = &report.review_block {
                    println!("{}", review_block_headline(block));
                }
                if let Some(order_break) = &report.order_break {
                    println!("{}", order_break_line(order_break));
                }
                for inverted in &report.sched_inverted {
                    println!(
                        "未公开段排期倒挂：位置{} 排在 {}，前面位置{}在 {}",
                        inverted.slot.pos,
                        format_ts(inverted.slot.timer),
                        inverted.after_pos.unwrap_or(0),
                        format_ts(inverted.after_timer)
                    );
                }
                for (timer, positions) in &report.sched_clash {
                    println!(
                        "未公开段撞时刻：{} -> 位置 {}",
                        format_ts(*timer),
                        positions
                            .iter()
                            .map(|value| value.to_string())
                            .collect::<Vec<_>>()
                            .join("、")
                    );
                }
            }
        }
        Commands::Repair {
            items,
            times,
            per_day,
            now,
            json,
        } => {
            let items = read_items(&items)?;
            let now = now.and_then(|ts| {
                chrono::Local
                    .timestamp_opt(ts, 0)
                    .single()
                    .map(|dt| dt.naive_local())
            });
            let (plan, lines) = schedule_repair_plan(&items, &times, per_day, now);
            if json {
                println!("{}", serde_json::to_string_pretty(&plan)?);
            } else if plan.is_empty() {
                println!("没有需要修复的排期。");
            } else {
                for line in lines {
                    println!("{line}");
                }
            }
        }
        Commands::Remap {
            items,
            now,
            safety_minutes,
            include_published,
            resolve,
            buffers,
            json,
        } => {
            let items = read_items(&items)?;
            let (plan, skipped) = compute_remap(&items, now, safety_minutes, include_published);
            let write_plan = if resolve {
                let holders = build_chapter_holders(&items);
                let buffer_nums: Vec<i64> = buffers
                    .split(',')
                    .filter_map(|part| part.trim().parse::<i64>().ok())
                    .collect();
                Some(
                    resolve_write_plan(&plan, &holders, &buffer_nums).map_err(|err| {
                        std::io::Error::new(std::io::ErrorKind::InvalidInput, err)
                    })?,
                )
            } else {
                None
            };
            if json {
                let mut value = serde_json::json!({
                    "plan": plan,
                    "skipped": skipped,
                });
                if let Some(write_plan) = write_plan {
                    value["write_plan"] = serde_json::to_value(write_plan)?;
                }
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!("待改写 {} 章，跳过 {} 项", plan.len(), skipped.len());
                for entry in &plan {
                    println!(
                        "位置{}\t现在「{}」\twant={}\ttimer={}",
                        entry.index, entry.now_title, entry.want_num, entry.timer
                    );
                }
                for (position, reason) in &skipped {
                    println!("跳过位置{position}: {reason}");
                }
                if let Some(write_plan) = write_plan {
                    println!(
                        "写入步骤 {}，skipped={}，cycles={}",
                        write_plan.steps.len(),
                        write_plan.dropped.len(),
                        write_plan.cycles.len()
                    );
                    for step in &write_plan.steps {
                        println!(
                            "  {}{} -> buffer={:?}",
                            if step.placeholder {
                                "缓冲 "
                            } else {
                                "改写 "
                            },
                            step.entry.index,
                            step.buffer_num
                        );
                    }
                    println!(
                        "  dropped={:?}",
                        write_plan
                            .dropped
                            .iter()
                            .map(|e| e.index)
                            .collect::<Vec<_>>()
                    );
                    println!("  cycles={:?}", write_plan.cycles);
                }
            }
        }
        Commands::Check { items, json } => {
            let items = read_items(&items)?;
            let (max_num, issues) = check_platform_continuity(&items);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "max_num": max_num,
                        "issues": issues,
                    }))?
                );
            } else {
                println!("平台最大章号: {max_num}");
                if issues.is_empty() {
                    println!("没有发现问题。");
                } else {
                    for issue in issues {
                        println!("- {issue}");
                    }
                }
            }
        }
        Commands::Titles {
            items,
            chapters,
            json,
        } => {
            let items = read_items(&items)?;
            let scan = scan_chapters(&chapters)?;
            let local = local_title_map(&scan.chapters);
            let (ok, detail) = verify_content_matches_book_default(&items, &local);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": ok,
                        "detail": detail,
                    }))?
                );
            } else {
                println!("{}", if ok { "✓" } else { "✗" });
                println!("{detail}");
            }
        }
        Commands::AgentPlan {
            intent,
            platform,
            now,
            plan_out,
            json,
        } => {
            let intent_path = normalize_path(&intent);
            let intent = load_intent(&intent_path)?;
            let platform_text = fs::read_to_string(&platform)?;
            let platform: serde_json::Value = serde_json::from_str(&platform_text)?;
            let now = match now {
                Some(value) => DateTime::parse_from_rfc3339(&value)?,
                None => Local::now().fixed_offset(),
            };
            let schedule_slots = if intent.mode == "schedule" {
                let schedule = intent.schedule.as_ref().ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "schedule 模式缺少 schedule 配置",
                    )
                })?;
                if validate_times(&schedule.time).is_empty() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("schedule.time 没有合法的时间点：{}", schedule.time),
                    )
                    .into());
                }
                let mut items = Vec::new();
                if let Some(chapters) = platform
                    .get("chapters")
                    .and_then(serde_json::Value::as_array)
                {
                    for chapter in chapters {
                        let status = chapter
                            .get("displayStatus")
                            .and_then(serde_json::Value::as_i64)
                            .map(|value| value as i32);
                        items.push(PlatformItem {
                            pos: chapter.get("pos").and_then(serde_json::Value::as_i64),
                            display_status: status,
                            timer_time: chapter
                                .get("timerTime")
                                .and_then(serde_json::Value::as_i64)
                                .unwrap_or(0),
                            ..Default::default()
                        });
                    }
                }
                let state = queue_state(&items);
                let tail_dt = state
                    .tail_timer
                    .and_then(|ts| Local.timestamp_opt(ts, 0).single())
                    .map(|dt| dt.naive_local());
                ScheduleSlots::AfterQueue {
                    tail_dt,
                    pub_time: schedule.time.clone(),
                    per_day: schedule.per_day as usize,
                    now: Some(now.naive_local()),
                }
            } else {
                ScheduleSlots::Unavailable
            };
            let plan = build_plan(
                &intent,
                &platform,
                now,
                schedule_slots,
                Some(intent_path.as_path()),
            )?;
            if let Some(out) = plan_out {
                write_plan(&out, &plan, Some(std::path::Path::new(&intent.upload_dir)))?;
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&plan)?);
            } else {
                println!("status: {}", plan["status"].as_str().unwrap_or(""));
                println!("planId: {}", plan["planId"].as_str().unwrap_or(""));
                println!("{}", plan["summary"].as_str().unwrap_or(""));
            }
        }
        Commands::AgentVerify {
            plan,
            confirm,
            local,
            json,
        } => {
            let plan = read_plan_file(&plan)?;
            let verified = verify_plan(&plan, &confirm)?;
            let local_count = if local {
                Some(verify_plan_local(&verified)?.len())
            } else {
                None
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "planId": verified["planId"],
                        "status": verified["status"],
                        "localChapters": local_count,
                    }))?
                );
            } else {
                println!(
                    "planId 校验通过：{}",
                    verified["planId"].as_str().unwrap_or("")
                );
                if let Some(count) = local_count {
                    println!("本地复核通过：{count} 章上传版未变化");
                }
            }
        }
        Commands::Migrate {
            legacy,
            target,
            json,
        } => {
            let report = migrate_legacy_store(&legacy, &target);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "copied": report.copied,
                        "skipped_existing": report.skipped_existing,
                        "missing": report.missing,
                        "errors": report.errors,
                    }))?
                );
            } else {
                println!(
                    "已复制 {} 个文件，跳过已存在 {} 个，缺失 {} 个，失败 {} 个",
                    report.copied.len(),
                    report.skipped_existing.len(),
                    report.missing.len(),
                    report.errors.len()
                );
                for file in &report.copied {
                    println!("  copied: {file}");
                }
                for file in &report.skipped_existing {
                    println!("  keep existing: {file}");
                }
                for (file, error) in &report.errors {
                    println!("  failed: {file}: {error}");
                }
            }
        }
        Commands::BrowserSmoke { executable } => {
            let temp = tempfile::tempdir()?;
            let options = BrowserOptions {
                executable,
                user_data_dir: Some(temp.path().join("profile")),
                ..Default::default()
            };
            let session = BrowserSession::launch(&options).await?;
            let page = session
                .new_page(
                    "data:text/html,<html><head><title>fanqie-smoke</title></head><body><h1 id='title'>ready</h1></body></html>",
                )
                .await?;
            let value: String = page
                .evaluate("() => document.querySelector('#title').textContent")
                .await?
                .into_value()?;
            let probe = session.probe(&page).await?;
            let executable = session.executable().to_string_lossy().into_owned();
            session.close().await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "executable": executable,
                    "value": value,
                    "probe": probe,
                }))?
            );
        }
        Commands::BrowserProbe {
            url,
            executable,
            profile,
            storage_state,
            headed,
            json,
        } => {
            let temp_profile = if profile.is_none() {
                Some(tempfile::tempdir()?)
            } else {
                None
            };
            let profile_dir = profile.unwrap_or_else(|| {
                temp_profile
                    .as_ref()
                    .expect("temporary profile exists")
                    .path()
                    .join("profile")
            });
            let options = BrowserOptions {
                executable,
                headless: !headed,
                user_data_dir: Some(profile_dir),
                ..Default::default()
            };
            let session = BrowserSession::launch(&options).await?;
            let state = if let Some(path) = storage_state {
                Some(session.load_storage_state(&path).await?)
            } else {
                None
            };
            let page = session.new_page("about:blank").await?;
            session.navigate(&page, &url).await?;
            let local_origins = state.as_ref().map(|value| value.origins.len()).unwrap_or(0);
            if let Some(state) = &state {
                let _ = session.apply_local_storage(&page, state).await?;
            }
            let probe = session.probe(&page).await?;
            let login_state = classify_login_probe(&probe);
            let logged_in = match login_state {
                "logged_in" => Some(true),
                "logged_out" => Some(false),
                _ => None,
            };
            let executable = session.executable().to_string_lossy().into_owned();
            session.close().await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "executable": executable,
                        "probe": probe,
                        "loggedIn": logged_in,
                        "loginState": login_state,
                        "storageOrigins": local_origins,
                    }))?
                );
            } else {
                println!("browser: {executable}");
                println!("url: {}", probe.url);
                println!("title: {}", probe.title);
                println!("readyState: {}", probe.ready_state);
                println!("loginState: {login_state}");
            }
        }
        Commands::BrowserBooks {
            executable,
            profile,
            storage_state,
            headed,
            timeout_s,
            json,
        } => {
            let temp_profile = if profile.is_none() {
                Some(tempfile::tempdir()?)
            } else {
                None
            };
            let profile_dir = profile.unwrap_or_else(|| {
                temp_profile
                    .as_ref()
                    .expect("temporary profile exists")
                    .path()
                    .join("profile")
            });
            let options = BrowserOptions {
                executable,
                headless: !headed,
                user_data_dir: Some(profile_dir),
                ..Default::default()
            };
            let session = BrowserSession::launch(&options).await?;
            let state = if let Some(path) = storage_state {
                Some(session.load_storage_state(&path).await?)
            } else {
                None
            };
            let page = session.new_page("about:blank").await?;
            session.navigate(&page, FANQIE_BOOK_MANAGE_URL).await?;
            if let Some(state) = &state {
                let _ = session.apply_local_storage(&page, state).await?;
            }
            let (ready, page_state) = wait_book_list_ready(
                &page,
                Duration::from_secs(timeout_s),
                Duration::from_millis(500),
            )
            .await?;
            let books = read_book_list(&page).await?;
            let probe = session.probe(&page).await?;
            let login_state = classify_login_probe(&probe);
            let logged_in = match login_state {
                "logged_in" => Some(true),
                "logged_out" => Some(false),
                _ => None,
            };
            let executable = session.executable().to_string_lossy().into_owned();
            session.close().await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "executable": executable,
                        "ready": ready,
                        "books": books,
                        "pageState": page_state,
                        "probe": probe,
                        "loginState": login_state,
                        "loggedIn": logged_in,
                    }))?
                );
            } else {
                println!("browser: {executable}");
                println!("ready: {ready}");
                println!("loginState: {login_state}");
                println!("books: {}", books.len());
                for book in books {
                    println!(
                        "  {} {} ({}章, {}字, {})",
                        book.book_id, book.name, book.chapters, book.words, book.status
                    );
                }
            }
        }
        Commands::BrowserLogin {
            name,
            out,
            profile,
            executable,
            timeout_s,
            headless,
            json,
        } => {
            let account = sanitize_account_name(&name);
            if account.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "账号名称不能为空，且不能使用保留名 state",
                )
                .into());
            }
            let root = default_data_root("fanqie-publisher");
            let profile = profile.unwrap_or_else(|| profile_dir(&root, &account));
            let out = out.unwrap_or_else(|| root.join(format!(".auth_{account}.json")));
            if !json {
                eprintln!(
                    "请在打开的浏览器中完成登录（账号：{account}）；检测到登录成功后会自动保存并关闭，最多等待 {timeout_s} 秒。"
                );
            }
            let options = BrowserOptions {
                executable,
                headless,
                user_data_dir: Some(profile.clone()),
                ..Default::default()
            };
            let session = BrowserSession::launch(&options).await?;
            let page = session.new_page("about:blank").await?;
            session.navigate(&page, FANQIE_LOGIN_URL).await?;
            let waited = session
                .wait_for_login(
                    &page,
                    Duration::from_secs(timeout_s),
                    Duration::from_secs(1),
                )
                .await?;
            let mut saved_path: Option<String> = None;
            let mut cookie_count = 0usize;
            let mut origin_count = 0usize;
            if waited.logged_in {
                tokio::time::sleep(Duration::from_millis(800)).await;
                let state = session.save_storage_state(&out, Some(&page)).await?;
                cookie_count = state.cookies.len();
                origin_count = state.origins.len();
                saved_path = Some(out.to_string_lossy().into_owned());
            }
            let executable = session.executable().to_string_lossy().into_owned();
            session.close().await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "loggedIn": waited.logged_in,
                        "loginState": waited.state,
                        "probe": waited.probe,
                        "saved": waited.logged_in,
                        "storagePath": saved_path,
                        "cookies": cookie_count,
                        "origins": origin_count,
                        "profileDir": profile.to_string_lossy(),
                        "executable": executable,
                    }))?
                );
            } else if waited.logged_in {
                println!("登录成功，已保存 {cookie_count} 个 Cookie、{origin_count} 个 localStorage 源。");
                println!("storage state: {}", out.display());
                println!("browser profile: {}", profile.display());
            } else {
                eprintln!("等待登录超时（{timeout_s} 秒），未保存登录态。");
            }
            if !waited.logged_in {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("等待登录超时（{timeout_s} 秒）"),
                )
                .into());
            }
        }
    }
    Ok(())
}

fn read_items(path: &PathBuf) -> Result<Vec<PlatformItem>, Box<dyn Error>> {
    let raw = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&raw)?)
}

fn print_preview(chapters: &[ParsedChapter]) {
    println!("位置\t章节号\t标题\t文件");
    for (index, chapter) in chapters.iter().enumerate() {
        let file = chapter
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        println!(
            "{}\t{}\t{}\t{}",
            index + 1,
            chapter.chapter_num.as_deref().unwrap_or("-"),
            chapter.title,
            file
        );
        for warning in &chapter.warnings {
            eprintln!("  ⚠ {}: {}", file, warning);
        }
    }
    println!("\n共 {} 章", chapters.len());
}
