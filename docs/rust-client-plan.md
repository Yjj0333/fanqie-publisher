# Rust 重写与安装包客户端可行性评估

> 结论先行：**能重写，也能打包成安装包客户端；但不能把它理解成“纯 Rust + 十几 MB 安装包”。**
> 推荐路线是 **Tauri 2 桌面壳 + Rust 核心 + 独立 Chromium/Edge 自动化进程（CDP）**。
> Python 版在完整功能对齐前继续作为行为基准，不建议一次性推倒重写。

## 1. 现状盘点

以下数字来自当前工作树（包含尚未提交的 WIP）：

| 项目 | 现状 |
| ---- | ---- |
| 核心/工具源码 | 约 19,600 行：`fanqie_upload.py` 8,034 行、`fanqie_gui.py` 6,730 行、`fanqie_ext.py` 1,790 行、`fanqie_agent.py` 724 行，外加三个 `tools/` |
| 测试 | 52 个测试文件，约 12,500 行；当前工作树全量回归 **52/52 通过** |
| 运行依赖 | `playwright>=1.40.0` + Chromium；GUI 使用标准库 `tkinter` |
| 浏览器用法 | 33 处 `async_playwright`、41 处 `page.evaluate`、47 处 `page.locator`、92 处 `page.wait_for_*`，并且大量读取页面 DOM 与签名接口 |
| 发布流程 | `.github/workflows/release.yml` 目前只创建 GitHub Release，不构建安装包 |
| 系统支持 | Windows / macOS / Linux，入口分别是 `run.bat` 和 `run.sh` |
| 本机工具链 | Node.js v24.24.0、npm 可用；`rustc` / `cargo`、MSVC C++ 编译器、Windows SDK、NSIS/WiX 当前未就绪 |

项目不是“把请求换个语言发出去”的脚本。`fanqie_upload.py` 约 195 个函数，其中约 59 个直接和浏览器页面/上下文耦合；`fanqie_ext.py` 46 个函数中约 14 个耦合。其余大量是章节解析、排期计算、缺口体检、卷章核对、重排计划等可移植的纯逻辑。

## 2. 关键判断：浏览器自动化层不能省

当前实现的核心能力依赖浏览器环境：

- 登录由真实浏览器完成，之后保存 `storage_state`（cookie + localStorage）到 `.auth_*.json`。
- 章节管理页通过 `page.evaluate` 读取 DOM、翻页、等待表格就绪，并从 `performance.getEntriesByType('resource')` 里捞带签名的 `chapter/chapter_list` 接口 URL。
- 发布、改正文、改排期、删章、建卷都通过页面 DOM 操作完成，单章提交后还要等接口 `code=0` 或页面跳转，再在批末拉平台真实列表对账。
- 平台会限流、返回 `code=-100`、弹「服务器开小差了」；代码里大量超时、重试、观察窗和 DOM 夹具测试都是在记录这些真实行为。

因此：

1. **不建议用纯 `reqwest` 直接调用平台接口。** 签名 URL、cookie、风控和页面状态都不是稳定公开协议，重写成本高且容易造成“日志记成功、平台实际没发出去”的安全事故。
2. **Tauri 的 WebView2 不能直接替代自动化浏览器。** Tauri 自己的 WebView 是应用 UI 容器；平台登录和发布仍需要单独的可控浏览器进程，拥有独立用户数据目录、CDP 连接、页面等待和 JS 注入能力。
3. **真正的重写工作量在浏览器自动化层和发布安全不变量，不在 Rust 语法。** 章节顺序只能追加、失败即中止、逐章确认、批末对账、卷目录完整性校验，这些必须原样保留并用测试锁住。

## 3. 三条可行路线对比

| 路线 | 组成 | 安装包体积（量级） | 优点 | 风险/代价 |
| ---- | ---- | ---- | ---- | ---- |
| A. Tauri + Rust 核心 + Chromium CDP（推荐） | Tauri 2 / WebView2 UI；Rust 业务核心；`chromiumoxide` 或直接 CDP 驱动 Chromium/Edge | 仅壳约 10–30 MB；带 Chromium 约 150–300 MB | 真正去掉 Python；单一 Rust 核心；可做 CLI 与 GUI 共用；安装包可控 | 需要重写 Playwright 自动等待、弹窗、存储态、截图等能力；平台行为需重新实测 |
| B. Rust GUI + Python/Playwright 侧车 | Tauri/egui 外壳；Rust 管 UI/文件/排期；打包 Python + Playwright + Chromium 作为 sidecar | 约 250–450 MB | 最快拿到“安装包客户端”；浏览器行为与现在最接近 | 仍然带 Python 和 Playwright，没达到“完全 Rust 化”；打包、签名、升级更复杂 |
| C. 纯 Rust 直接 HTTP | `reqwest` + 手写签名/风控 | 最小 | 依赖最少 | 不推荐。签名、cookie、接口字段和反爬行为不可控，等于重做一套未经平台验证的客户端 |

另有一个看似省事但**不建议**的选项：使用 Rust 的 `playwright` crate。crates.io 上的 `playwright` 最新可见版本仍是 2022 年的 `0.0.20`，而当前 Python 端依赖的是持续维护的 Playwright 1.x；拿旧封装承接如此多页面行为，风险高于收益。

## 4. 推荐架构

```text
┌──────────────────────────────────────────────┐
│  Tauri 2 桌面壳（WebView2 / WebKit）          │
│  TypeScript + Svelte/Vanilla，复刻现有表单、   │
│  章节预览、日志、引导、定时器与状态展示        │
└──────────────────────┬───────────────────────┘
                       │ Tauri IPC（命令/事件）
┌──────────────────────▼───────────────────────┐
│  fanqie-core（纯 Rust，可单测）               │
│  文件扫描/解析、清洗、筛选、排期、队列、体检、  │
│  重排计划、卷章匹配、Agent plan/apply、配置     │
└──────────────┬──────────────────────┬────────┘
               │                      │
┌──────────────▼──────────┐  ┌────────▼─────────────────────┐
│  fanqie-cli（clap）      │  │  fanqie-browser（Rust）       │
│  与 GUI 共用同一核心      │  │  Chromium/Edge + CDP         │
└─────────────────────────┘  │  登录/存储态、DOM、JS 注入、  │
                             │  等待、弹窗、下载、截图、对账  │
                             └────────┬─────────────────────┘
                                      │ CDP（127.0.0.1 随机端口）
                             ┌────────▼─────────────────────┐
                             │  独立 Chromium / Edge 进程     │
                             │  每账号独立 user-data-dir      │
                             └──────────────────────────────┘
```

### 4.1 UI 选 Tauri 2 的理由

现有界面是密集表单：作品/分卷选择、五种模式、日期时间表、章节预览、日志、引导栏、定时执行、章节重排/删章弹窗。用 Web 前端复刻这类布局比 `egui`/`iced`/`slint` 快得多，也更容易做响应式与可访问性。

Tauri 2 官方支持 Windows 的 NSIS `-setup.exe` 与 WiX `.msi`，macOS 的 app/DMG，Linux 的 AppImage/deb/rpm；Windows 侧依赖 WebView2，可在安装器里选择下载引导器、离线安装器或固定运行时。参考：[Tauri Windows Installer](https://v2.tauri.app/distribute/windows-installer)、[Webview Versions](https://v2.tauri.app/reference/webview-versions)。

### 4.2 浏览器自动化选 CDP 的理由

- `chromiumoxide` 是当前较成熟的 Rust CDP 客户端（crates.io 可见 `0.9.1`），支持启动/连接 Chromium、异步事件流、页面导航、JS evaluate、网络与 cookie 操作。
- 可以直接复用当前页面里的 `fetch(..., {credentials:'include'})` 模式：Rust 通过 CDP 在页面上下文执行 JS，继续利用浏览器 cookie 与签名 URL，不必手写平台签名。
- 用独立 `user-data-dir` 保存每个账号的浏览器配置；登录时打开有头窗口，用户完成后由 Rust 导出 cookie/localStorage，写成与现有 `.auth_*.json` 兼容的 Playwright storage-state 结构，降低迁移成本。
- 需要自己补齐 Playwright 的便利能力：显式轮询等待、超时、定位器、弹窗处理（`Page.javascriptDialogOpening`）、权限授予、截图、观察窗与重试。不能假设 CDP 有 Playwright 那样的自动等待。

### 4.3 安装包形态建议

优先提供两个 Windows 渠道：

| 渠道 | 内容 | 适用 |
| ---- | ---- | ---- |
| Slim（默认） | Tauri 应用 + WebView2 引导 + 自动探测系统 Edge/Chrome | 体积小；Windows 10/11 基本都有 Edge；安装后仍需确认浏览器可用 |
| Full | 同上 + 随包附带固定版本 Chromium | 离线/受限环境；体积大，升级包也大 |

macOS/Linux 若系统浏览器不可靠，建议直接走 Full。无论哪个渠道，安装目录都应可升级，用户数据不要写在 Program Files：

- Windows：`%APPDATA%\<AppName>\`（配置、会话、日志）
- macOS：`~/Library/Application Support/<AppName>/`
- Linux：`~/.config/<AppName>/` 与 `~/.local/share/<AppName>/`

首次启动可扫描旧 Python 版的 `.auth_*.json`、`config.json`、`.gui_state.json` 并导入；会话文件应限制权限，长期可接入系统 keyring。注意：当前配置是放在脚本目录，打包后必须改成系统应用数据目录。

## 5. 代码拆分建议

```text
fanqie-publisher/
├─ Cargo.toml                 # workspace
├─ crates/
│  ├─ fanqie-core/            # 纯逻辑，不依赖 Tauri/浏览器
│  │  ├─ chapter.rs           # 文件名/标题/中文数字/自然排序/Markdown 清洗
│  │  ├─ schedule.rs          # 时间点、每天章数、队列尾、排期冲突
│  │  ├─ audit.rs             # 位置 vs 章号、移动窗口、错位段
│  │  ├─ catalog.rs           # 卷/章完整性、已有章节匹配、草稿对账
│  │  ├─ publish_plan.rs      # append-only 计划、hash/确认号、幂等
│  │  └─ config.rs            # 配置、状态、原子写
│  ├─ fanqie-browser/         # CDP 浏览器自动化
│  │  ├─ session.rs           # 启动/连接、storage state、账号目录
│  │  ├─ wait.rs              # 显式等待/重试/超时
│  │  ├─ pages/               # 登录、作品、目录、编辑、发布、删章、重排
│  │  └─ js/                  # 从现有 Python 迁出的 JS 常量与注入脚本
│  ├─ fanqie-cli/             # clap CLI，与 GUI 共用 fanqie-core
│  └─ fanqie-agent/           # 可选：机器调用接口
├─ apps/desktop/              # Tauri 2 应用（src-tauri + ui）
├─ tests/
│  ├─ fixtures/               # 页面 HTML 夹具、章节目录、平台快照
│  └─ golden/                 # 与 Python 版逐项对比的黄金用例
└─ docs/
```

核心 crate 不依赖 `tauri` 或 `chromiumoxide`，这样纯逻辑可以在没有浏览器的 CI 上高速测试；浏览器 crate 只负责“把页面变成结构化结果/执行确认过的动作”，发布策略仍在 core 里。

## 6. 迁移顺序与里程碑

### Phase 0：基线与契约（1–2 天）

- 给当前 Python 行为建立可重复基线：已有 52 个测试全绿，再补充平台 HTML 夹具与关键 JSON 快照。
- 把现有 `.auth_*.json`、`config.json`、`.gui_state.json`、`chapter_list` 返回样例、发布响应样例收集为 fixtures（脱敏，不提交真实 cookie）。
- 把安全不变量写成 Rust 侧验收清单：创建模式失败即中止、确认按钮消失不算成功、批末对账、卷/章完整性与位置换算、每日循环一致性校验。

### Phase 1：纯 Rust 核心（1.5–3 周）

- 移植章节文件扫描、自然排序、中文数字、标题清洗、Markdown 清洗、去重。
- 移植时间解析、排期生成、队列尾、顺序冲突检测、体检三段、错位报告。
- 移植卷/章目录核对、已有章节匹配、Agent plan/apply 的纯逻辑。
- 每个模块与 Python 结果做黄金对比；此阶段不启动浏览器。
- 产出 `fanqie-cli` 的只读命令：扫描、预览排期、体检计划、配置读写。

### Phase 2：浏览器自动化（3–6 周）

- 用 `chromiumoxide` 或直接 CDP 实现：启动/连接、独立 profile、登录、保存/加载会话、页面等待、JS evaluate、弹窗、截图。
- 只读优先：登录 → 作品列表 → 平台章节/分卷/草稿列表 → 缺口体检。
- 用真实账号做小规模冒烟，再跑 DOM 夹具回归；重点验证签名 URL 捕获、翻页、分卷切换、cookie 过期、限流重试。
- 写操作按风险从低到高接入：存草稿 → 修改内容 → 立即发布 → 定时发布 → 修改排期 → 删章/建卷/重排/每日循环。每一步都保留现有确认与对账防线。

### Phase 3：Tauri 界面（2–4 周）

- 复刻主界面：作品/分卷、模式、章节筛选、排期、预览、日志、引导、定时执行。
- GUI 与 CLI 只调用同一套 Rust core；不要出现两套排期或两套失败策略。
- 把 `fanqie_gui.py` 里“子进程调用工具模块”的做法改成直接调用 core，减少重复逻辑和进程通信。

### Phase 4：安装包与发布（1–2 周）

- Windows：Tauri 打包 NSIS `.exe`，可选 MSI；Slim/Full 两个渠道；配置 WebView2 安装模式。
- macOS：`.app`/`.dmg`，准备 Developer ID 签名与 notarization。
- Linux：AppImage/deb/rpm，确认系统依赖与浏览器路径。
- 增加 GitHub Actions 矩阵构建与产物上传；先做未签名内部测试包，再配置代码签名。
- 可选：Tauri updater + 版本渠道（stable/beta）。

### 粗略工作量

- 只读 MVP（登录、作品、目录、体检、排期预览，可打包安装）：约 3–5 周。
- 完整功能对齐（含发布/改稿/排期/删章/重排/每日循环/跨平台安装包）：单人约 8–14 周；平台 DOM/风控变化会拉长周期。
- 如果先用路线 B（保留 Playwright 侧车）抢安装包，约 1–2 周可出第一版，但后续还要再做一次浏览器层迁移。

以上为工程量级估计，不是承诺工期；最大变量是平台页面/风控变化和真实账号冒烟测试成本。

## 7. 风险与对策

| 风险 | 影响 | 对策 |
| ---- | ---- | ---- |
| CDP 不是 Playwright，缺少自动等待/弹窗/权限抽象 | 页面竞态、偶发失败 | 统一 `wait.rs` 封装，沿用现有超时/重试/观察窗；用页面夹具 + 真实冒烟双测试 |
| 平台签名 URL、cookie、风控变化 | 目录读取或发布失败 | 保留浏览器内 `fetch` 与资源计时捕获；失败时 fail-closed，不把“问不出来”当“平台没有” |
| 重写时弱化发布安全不变量 | 漏章/错位，不可逆 | 安全策略只留在 core；逐章确认 + 批末对账 + 卷目录校验全部有 Rust 测试；Python 版作为对照 oracle |
| 安装包体积 | 用户下载/升级成本 | Slim 默认用系统 Edge；Full 才带 Chromium；Tauri 壳本身很小 |
| 会话/日志写在安装目录 | Program Files 无写权限 | 改用系统 AppData；首次运行迁移旧配置 |
| 跨平台差异 | macOS 签名/公证、Linux 浏览器路径 | CI 三平台构建；先 Windows 内测，再扩 macOS/Linux |
| 缺少签名证书 | SmartScreen/ Gatekeeper 警告 | 内部测试可先不签；对外发布前准备 Authenticode 与 Apple Developer ID |

## 8. 当前机器状态（2026-12-29 实测）

- Rust：`rustc 1.101.0` / `cargo 1.101.0`，安装在 `E:\Development\rust`；GNU 与 MSVC 两套工具链并存，当前默认已切到 `stable-x86_64-pc-windows-msvc`。
- Cargo / rustup 主目录：`E:\Development\rust\cargo`、`E:\Development\rust\rustup`；旧的 `C:\Users\Administrator\.cargo`、`.rustup` 已移除。
- 用户环境变量：`CARGO_HOME`、`RUSTUP_HOME` 与 PATH 已设置；新终端会从 `E:\Development\rust\cargo\bin` 找到 `rustc`、`cargo`。
- MSYS2：`E:\Development\msys64\ucrt64\bin` 已有 gcc 16.1.0、ld、ar、cmake、ninja、make、pkg-config；使用该目录做链接器时，`cargo run` 的 Hello World 冒烟测试通过（exit=0）。
- MSVC：Visual Studio Community 2026 的 **Desktop development with C++** 工作负载已安装，`vswhere` 能识别 `Microsoft.VisualStudio.Workload.NativeDesktop`；MSVC 工具集为 `14.51.36231`，`vcvars64.bat`、`cl.exe`、`link.exe` 均存在。
- Windows SDK：`10.0.26100.0` 已安装，根目录为 `E:\Windows Kits\10`，`Include\10.0.26100.0\um\Windows.h` 存在。
- 其他：Node.js v24.24.0、npm、Edge、WebView2 Runtime 已安装。
- 磁盘：E 盘约 19.1 GB 可用，C 盘约 84.6 GB 可用（C++ 工作负载和 SDK 安装后）。

### 工具链分工

- **可以立即做**：`fanqie-core`、`fanqie-cli` 等纯 Rust 逻辑；用 `x86_64-pc-windows-gnu` + MSYS2 UCRT64 编译运行没有问题。
- **Tauri Windows 客户端走 MSVC**：Tauri 官方 Windows 前置条件写明需要 Microsoft C++ Build Tools 和 WebView2；GNU 工具链在 Windows 上容易出现 WebView2Loader 等链接/运行库问题，不是官方推荐路径。现在 MSVC 工具链和 C++ 工作负载都已就绪。
- 可以两套工具链并存：GNU 保留为备用；MSVC 作为默认，用于 Tauri/Windows 安装包。不要为了 Tauri 删除现有 GNU 工具链。

### 安装位置

- Rust、Cargo 缓存、项目、Visual Studio 主体都可以放在 `E:\Development`，没问题。
- Visual Studio C++ 工作负载的主体进入现有的 `E:\Development\Microsoft Visual Studio\18\Community`。
- 本次 Windows SDK 实际安装到了 `E:\Windows Kits\10`，也仍在 E 盘；C 盘空间不是问题。
- `E:\Development` 下已有 `msys64`、`rust`、`fanqie-publisher-rust-client`，路径长度可控，目录名没有空格，适合作为开发根目录。

## 9. 当前实现进度（2026-12-29）

`feat/rust-client` 分支上已经建立 Cargo workspace：

```text
Cargo.toml
crates/fanqie-core/
  src/lib.rs
  src/chapter.rs
  src/filters.rs
  src/schedule.rs
  src/audit.rs
  src/remap.rs
  src/catalog.rs
  src/titles.rs
  src/config.rs
  src/agent.rs
crates/fanqie-cli/
  src/main.rs
crates/fanqie-browser/
  src/browser.rs
  src/storage.rs
  src/platform.rs
  tests/browser_smoke.rs
```

已移植并通过测试的首批纯逻辑：

- 中文数字解析、章节号提取、标题前缀剥离。
- 自然排序，保留「以中文数字开头的文件名仍按字符序」的历史例外。
- Markdown 清洗（图片、链接、粗斜体、删除线、标题、引用、分隔线、代码块、HTML、任务列表、列表标记）。
- 重复标题追加章节号后缀（含碰撞重试顺序）。
- 目录扫描：本级文件优先、子目录按自然序、只读一层子目录、只接收 `.md` / `.txt`。
- 文件解析：UTF-8 BOM、UTF-8、GBK 回退；只认首行 `# ` 标题；正文不会被标题扫描误删。
- 时间点校验与标准化（全角逗号/分号/冒号、排序、去重、非法 token 跳过）。
- 定时排期计算：时间点不足时均匀展开、同一时间点 +1 分钟、临近午夜整体前移、跨日保持每天章数。
- 队列状态：占坑章、队尾、末章、倒挂、撞时刻；未公开状态码按保守口径处理。
- 排期顺序冲突检查：新章早于队尾、改章早于前章、晚于后章、与别章撞时刻。
- 修改日期筛选 `parse_time_spec`；章节号筛选（精确、范围、组合、`<`/`<=`/`>`/`>=`/`≤`/`≥`）与补传章节号压缩。
- 一键修复排期 `schedule_repair_plan`：从最早的倒挂/撞时刻位置起到未公开段末尾整段后移，跳过所有已被占用的时刻。
- 缺口体检 `audit_chapter_positions`：未公开段错位、已公开 3 天窗口内错位、超窗口错位、审核中、审核不通过、卡队列诊断、读者顺序断点、未公开段排期倒挂/撞时刻。
- 共用告警文案：审核卡住、顺序断点、中段缺口、排期错误警告。
- 重排计划 `compute_remap`：待发布错位、审核不通过且可改写、已公开章的显式纳入与发布冷却、标题无章节号/审核中/不可修改原因跳过。
- 重排写入顺序 `resolve_write_plan`：章号占用者映射、依赖拓扑排序、闭环检测、真实正文缓冲章解闭环、无法腾出位置的连锁丢弃。
- 卷章目录核对：`global_position` 跨卷位置换算、分卷名严格匹配、目录卷名提取、建卷计划、唯一分卷解析。
- 书稿完整性：`chapter_coverage` / `require_full_inventory`、平台末尾章号、发布前连续性检查（重复/缺号/错位/待发布/排期问题）、本地下一批严格连续选取。
- 书稿与作品标题校验：NFKC、去空白、大小写折叠（与 Python `casefold` 对齐，含 `ß -> ss`）、`(N)` 去重后缀、抽查 8 章、过半不匹配告警。
- 配置兼容与迁移：默认配置、未知字段保留、坏 JSON/非对象回退、`browser_timeout >= 1000` 与数值下限校验、原子 JSON 写入与 Windows 换名重试。
- GUI 状态与账号文件：`.gui_state.json` 非对象回退空对象、账号名清理、扫描 `.auth_*.json` 时跳过 `.auth_state.json` 并收紧 0600 权限、原子复制登录态。
- 旧目录迁移：复制 `config.json`、`.gui_state.json`、`.auth_*.json` 到新数据目录，已存在目标不覆盖，输出 copied/skipped/missing/errors。
- Agent 上传版解析：UTF-8 BOM/CRLF 归一、首行章号/标题校验、文件名与首行一致性、正文非空、正文字符数与 SHA-256。
- Agent intent 校验：schema、Book ID、模式、AI 申报、审核通过、卷目录、上传路径越界、文件 hash/字节数、章号从 1 连续。
- Agent 计划：append-only `build_plan`、书名/平台缺口/重复/超前章/标题冲突/草稿/未公开队列阻断、卷复用/新建、排期槽位、摘要、排序键规范化 JSON 的 `planId`。
- Agent apply 纯前置：`verify_plan`（篡改/确认号/状态）、`verify_plan_local`（确认后上传版变化）、`read_plan_file`/`write_plan`、独占 `PlanLock`、平台快照归一化、失败原因归并与逐章状态。
- 浏览器启动层 `fanqie-browser`：探测 Edge/Chrome/Chromium（含 `FANQIE_BROWSER` 与 Playwright 缓存）、独立账号 profile、无头/有头启动、CDP 会话、导航超时后按最终 URL 判定、`document.readyState` 等待、页面探针与关闭超时。
- 登录态兼容：Playwright storage state 的 cookies/origins 读写、cookie 转 CDP `CookieParam`、localStorage 捕获与应用、原子保存并尝试收紧 0600 权限。
- 登录判定：只把明确的登录页/登录提示判为 `logged_out`，只把作品管理/章节管理/我的作品文案判为 `logged_in`，其余返回 `unknown`，不把公开作家专区页误判为已登录。
- 作品列表只读提取：`BOOKS_JS`、`BOOK_PAGE_STATE_JS`、`wait_book_list_ready` 就绪判据（侧栏出现且 spinner 归零）与 `BookRow`/`BookPageState` 结构化结果。
- 交互式登录：`wait_for_login` 轮询页面探针直到 `logged_in`，超时返回最后状态；`browser-login` 用有头浏览器打开登录页，检测成功后等待 800ms 让存储落盘，再保存 Playwright 兼容 storage state（cookies + 当前 origin 的 localStorage）。

`fanqie-cli` 已支持 14 个子命令：`preview`、`schedule`、`audit`、`repair`、`remap`、`check`、`titles`、`agent-plan`、`agent-verify`、`migrate`、`browser-smoke`、`browser-probe`、`browser-books`、`browser-login`，并支持 `--json` 输出。验证结果：

- `cargo fmt --all -- --check`：通过。
- `cargo clippy --workspace --all-targets -- -D warnings`：通过。
- `cargo test --workspace`：69 个测试通过，1 个浏览器集成测试默认 ignored；`cargo test -p fanqie-browser --test browser_smoke -- --ignored` 实际启动本机 Edge 通过。
- 与 Python 原版临时目录对比：9 章（含重复标题、中文数字、子目录、GBK 文件）输出顺序、章节号、标题、正文全部一致。
- 与 Python 原版排期对比：8 组用例（含午夜前移、跨日、空列表、非法时间点）的 `(日期, 时间)` 全部一致。
- 与 Python 原版审计对比：同一组含已发布错位、窗口内/超窗口、审核中、审核不通过、卡队列、排期倒挂与撞时刻的章节数据，Rust 审计 JSON 完全一致。
- 与 Python 原版排期修复对比：同一组数据的修复方案（15 章）及全部说明行一致。
- 与 Python 原版重排对比：默认与 `--include-published` 两种模式下的计划、跳过原因、计时均一致。
- 与 Python 原版写入顺序对比：含闭环 + 链式依赖的数据，在无缓冲（2 步 + 跳过整环）和真实缓冲章号（5 步解环）两种情况下步骤、丢弃项、环列表均一致。
- 与 Python 原版连续性检查对比：重复章号、中段缺号、位置错位、审核不通过等 4 条问题文本一致。
- 与 Python 原版标题抽查对比：真实本地目录扫描后的 `ok` 与说明文本一致。
- 与主工作树当前 `fanqie_agent.py` 对比：空平台、已有章+复用卷、草稿跳过、缺口阻断、立即发布待发布队列 5 组计划 JSON 与 `planId` 完全一致。
- 定时发布计划对比：空队列和带队尾两组用例均用 `schedule_after` 接排，计划 JSON 与 `planId` 完全一致。
- 浏览器真实冒烟：Edge 159 无头模式启动、CDP 连接、`data:` 页面 JS 求值、登录夹具“请登录 → 作品管理”状态切换、等待超时分支、关闭均通过。
- 浏览器作品列表夹具：真实加载本地 HTML，`read_book_list` 解析出 bookId/书名/章数/字数/状态，`read_book_page_state` 判定 shell 就绪、无 spinner、cards/ids 正确。
- 真实未登录探测：访问作品管理页最终跳到 `/main/writer/login`，页面探针返回验证码/扫码登录页，分类为 `logged_out`、`ready=false`、0 本书。
- `browser-login --headless --timeout-s 2` 未登录冒烟：2 秒后返回 `loggedIn=false`、`saved=false`、不写 storage state 文件，进程以超时退出。

### Windows 安装包构建（2026-12-29）

- 桌面壳：`apps/desktop`，Tauri 2.13.1 + 原生 HTML/CSS/JS（未引入前端框架），Rust 命令 `get_app_status`、`browser_smoke`。
- 安装包格式：NSIS x64，`currentUser` 安装模式，简体中文安装界面。
- 构建命令（在 `apps/desktop` 下）：

```powershell
npm install
npm run build
```

- 安装包产物：

```text
E:\Development\fanqie-publisher-rust-client\target\release\bundle\nsis\Fanqie Publisher_0.1.0_x64-setup.exe
```

- 安装包大小：3,156,558 字节（约 3.01 MiB）
- SHA-256：`F9AF65EE5B678ABAB7A5E44CEE9DB63F82E46DFDE29D05F89823FC72A53E5EC5`
- Release 可执行文件：`target\release\fanqie-desktop.exe`（15,047,168 字节）
- 实测启动 release 程序：进程存活、窗口响应、主窗口标题为「番茄作家助手」。
- 当前安装包未做代码签名，Windows SmartScreen 可能提示未知发布者；正式分发前需要 Authenticode 证书。

### 可用安装包（现有完整 Python 客户端打包，2026-12-30）

> 上面 3 MB 的 Tauri 安装包只是诊断壳，**不能当成品**。下面这个是当前可直接使用的完整功能安装包：把现有 Tkinter GUI + `fanqie_upload.py`/`fanqie_ext.py`/`tools/` + Python 3.11 运行时 + Playwright 1.66.1 + 内置 Chromium 1260 全部打包。

- 安装包：`FanqiePublisher_0.1.0_x64-setup.exe`（项目根目录，以及 `packaging\python-client\` 下各一份）
- 大小：366,657,123 字节（约 349.7 MiB）
- SHA-256：`2817B12DD8E4AA736ED707E203F63CDE1197C6AB07EA2C8190C306FF2E875F22`
- 安装模式：当前用户，默认安装到 `%LOCALAPPDATA%\Programs\FanqiePublisher`；包含开始菜单、桌面快捷方式和卸载器。
- 构建来源：`packaging/python-client/launcher.py`、`build.ps1`、`installer.nsi`。
- 已验证：
  - 冻结目录（`dist\FanqiePublisher`）体积约 1158.9 MB；`FanqiePublisher.exe` 可启动 Tk GUI，窗口标题「番茄作家 · 连载发布工作台」且响应正常。
  - `FANQIE_PACKAGED_SMOKE=1` 冒烟：打包后的 Playwright + 内置 Chromium 无头启动成功，返回 `ok=true`。
  - 静默安装 `/S` 返回 0；安装目录下 exe、`uninstall.exe` 存在。
  - 从 `%LOCALAPPDATA%\Programs\FanqiePublisher` 启动安装后的 exe：GUI 正常打开、窗口响应；安装后的内置 Chromium 冒烟也通过（`browsersPath` 指向安装目录的 `_internal\ms-playwright`）。
- 注意：该安装包未做 Authenticode 签名，SmartScreen 可能提示未知发布者；它复用现有完整 Python 业务逻辑，作为“今天可用”的止血版。Tauri/Rust 界面仍处于预览阶段，后续再逐步替换。

### 发现的一处 Python 隐患

Python 版 `schedule_order_conflicts` 里 `suf_min` 初始化为 `0`，随后用 `min` 向前累加。时间戳都是正数时，这个数组会一直保持 `0`，导致「改后的章比后面某章更晚」这一半检查实际上永远不会触发。Rust 版把后缀最小值初始化为 `i64::MAX`，两个方向都会检查，并加了回归测试；建议后续把同一修复回填 Python 版。

尚未实现：用真实登录态核对作品列表/卷章目录、章节列表 DOM/签名接口抓取、发布/改稿等写操作执行器、Tauri 界面和安装包。下一步用 `browser-login` 保存的真实账号会话跑 `browser-books`，然后移植签名 `chapter_list`/`volume_list` 捕获和章节行映射。

---

*当前有两个 Windows 安装包：根目录的 `FanqiePublisher_0.1.0_x64-setup.exe` 是功能完整的可用版（现有 Python GUI + 内置运行时/浏览器）；`target\release\bundle\nsis\Fanqie Publisher_0.1.0_x64-setup.exe` 是 Tauri/Rust 预览壳。当前分支 `feat/rust-client` 是从 `main` 的 `f2392d5` 创建的独立 worktree；现有 Python 工作树及其未提交改动保持原样。*
