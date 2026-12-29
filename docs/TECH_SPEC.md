# SuperLauncher 技术调研与模块化开发架构文档

> 本文档面向工程落地，基于 [DESIGN.md](./DESIGN.md) 与 6 张 OpenPencil 界面原型，对每一项核心功能进行 Windows + Rust + GPUI 技术调研，给出**选型依据、关键技术坑避坑方案、Cargo Workspace 模块划分**以及**可逐阶段验收的开发路线**。

---

## 1. 技术选型总览与环境基线

### 1.1 本机编译环境基线
- **Rust 工具链**：已检测到 `rustc 1.100.1` / `cargo 1.100.1`。
- **注意（Linker 检查）**：当前系统 `PATH` 中优先命中了 Git 自带的 `link.exe`，后续初始化工程前需确认已安装 **Visual Studio Build Tools (MSVC C++ 桌面开发工具链)** 且 `rustup default` 为 `stable-x86_64-pc-windows-msvc`，避免链接阶段报错。

### 1.2 核心依赖选型矩阵

| 能力域 | 推荐 Rust Crate / API | 选型理由 | 关键风险与对策 |
| :--- | :--- | :--- | :--- |
| **UI 渲染框架** | `gpui` + `gpui_platform`（可选 `gpui-kit` / `gpui-component`） | Zed 独立发布的原生 GPU 加速框架，DirectX 后端、120fps、纯 Rust 零 WebView | 隐藏窗口时主动释放 GPU Surface/纹理缓存，防止显存常驻拉高 Working Set |
| **Windows 系统层** | `windows`（微软官方 Win32/WinRT 绑定）+ `tray-icon` | 覆盖 Win32 Hook、剪贴板、DWM、Named Pipe、OCR、PDF 等全部原生能力 | 严格按需开启 `features`，加快编译速度并控制二进制体积 |
| **异步运行时与通信** | `tokio`（轻量 features）+ `flume` / `arc-swap` | 非阻塞处理 Named Pipe、ConPTY、USN 监听；`arc-swap` 保障钩子线程无锁读 | 后台服务统一共享极少工作线程（`worker_threads(2)`），避免线程栈内存浪费 |
| **拼音与模糊匹配** | `nucleo-matcher` + `pinyin` | `nucleo-matcher` 为 Helix 编辑器同款微秒级子序列匹配算法 | 预计算应用拼音全拼/首字母存入内存，搜索零分配 |
| **全盘文件索引** | `usn-journal-rs` / `ntfs-reader` + 回退 `jwalk` + `notify` | MFT+USN 实现百万级文件毫秒响应 | MFT/USN 需管理员权限，设计「提权/服务模式 + 普通权限用户目录回退」双轨 |
| **离线多格式预览** | `calamine`（Excel）+ `syntect`（代码/MD）+ WinRT `Windows.Data.Pdf` | 纯 Rust + 系统内置 API，零 C++ 重依赖，安装包极小 | 预览读取限制最大行/字节数并异步流式解析，避免大文件卡顿 |
| **内置简易终端** | `portable-pty`（ConPTY）+ `alacritty_terminal` | 与 ELYTerminal 完全同源，原生支持 Windows ConPTY 与 TrueColor VTE | 终端窗口关闭时销毁 Grid 渲染缓冲；命令退出后自动关闭 PTY 句柄 |
| **剪贴板存储** | `rusqlite`（bundled + WAL）+ `lz4_flex` + `image` | 100% 本地离线、LZ4 压缩富文本、无损处理透明 PNG/`CF_DIBV5` | 大图只存缩略图到内存、原图落盘按需读；跳过密码管理器敏感剪贴板格式 |
| **屏幕捕获与 OCR** | `windows-capture`（DXGI/WGC）+ WinRT `Windows.Media.Ocr` | 毫秒级抓帧 + 系统原生离线 OCR，零额外模型体积 | 截图遮罩窗口用完即销毁，释放全屏帧缓冲 |
| **第三方插件沙箱** | Phase 1-2 静态 Trait 解耦；Phase 3 接入 `wasmtime` + C-ABI | 前期开发调试快且零 ABI 坑，后期平滑开放第三方社区插件 | 严格定义纯数据协议层 `sl-protocol`，业务层不直接依赖具体插件 |

---

## 2. Cargo Workspace 模块化拆分方案

为了支持**按模块逐步开发、独立单元测试、严格控制依赖边界**，项目采用 Cargo Workspace 多 Crate 架构，依赖方向严格单向无环。

### 2.1 目录结构规划

```text
superlauncher/
├── Cargo.toml                      # Workspace 根配置与统一依赖版本管理
├── docs/
│   ├── DESIGN.md                   # 产品与交互设计文档
│   ├── TECH_SPEC.md                # 本文档：技术调研与模块化架构
│   └── prototype-preview.png       # 6 画板高保真原型总览
└── crates/
    ├── sl-protocol/                # [L0 协议层] 纯数据结构、插件 Trait、Widget/Settings/IPC Schema
    ├── sl-platform-win/            # [L1 系统层] Win32 热键、托盘、应用扫描与图标提取、Named Pipe、窗口聚焦
    ├── sl-core/                    # [L2 内核层] 配置热载、应用搜索打分、自定义组件区状态机、事件总线
    ├── sl-search-file/             # [L2 功能域] Lumen 风格全盘文件索引 (MFT/USN) + Tab 作用域 + 离线预览
    ├── sl-terminal/                # [L2 功能域] '>' 快速命令执行 + ConPTY 进程回收 + alacritty_terminal
    ├── sl-agent-monitor/           # [L2 功能域] AI Agent Hook 命名管道服务 + 父进程 HWND 解析与跳转
    ├── sl-plugin-host/             # [L3 插件宿主] 插件注册表、生命周期/空闲卸载、声明式 Settings/UI 桥接
    ├── sl-plugin-clipboard/        # [L4 官方插件] CopyBox 风格剪贴板历史
    ├── sl-plugin-screenshot/       # [L4 官方插件] Snow-Shot 风格区域截图、标注、贴图与 OCR
    ├── sl-plugin-keymap/           # [L4 官方插件] PowerToys 风格键盘改键 (WH_KEYBOARD_LL)
    ├── sl-plugin-ontop/            # [L4 官方插件] PowerToys 风格窗口置顶 + 透明高亮边框
    └── sl-app/                     # [L5 应用层] GPUI 主程序（6 大界面视图 + CLI `hook` 子命令入口）
```

### 2.2 模块依赖关系图（DAG）

```mermaid
flowchart BT
    P["sl-protocol (纯协议 / Trait / Schema)"]
    WIN["sl-platform-win (Win32 / WinRT 适配)"]

    CORE["sl-core (搜索打分 / 配置 / Widget状态)"]
    FILE["sl-search-file (Lumen 索引与离线预览)"]
    TERM["sl-terminal (ConPTY + alacritty_terminal)"]
    AGENT["sl-agent-monitor (Named Pipe + 窗口跳转)"]
    HOST["sl-plugin-host (插件调度与生命周期)"]

    P_CLIP["sl-plugin-clipboard"]
    P_SHOT["sl-plugin-screenshot"]
    P_KEY["sl-plugin-keymap"]
    P_TOP["sl-plugin-ontop"]

    APP["sl-app (GPUI 渲染层 + 主入口 / CLI)"]

    WIN --> P
    CORE --> P
    CORE --> WIN
    FILE --> P
    TERM --> P
    AGENT --> P
    AGENT --> WIN
    HOST --> P

    P_CLIP --> P
    P_CLIP --> WIN
    P_SHOT --> P
    P_SHOT --> WIN
    P_KEY --> P
    P_KEY --> WIN
    P_TOP --> P
    P_TOP --> WIN

    APP --> CORE
    APP --> FILE
    APP --> TERM
    APP --> AGENT
    APP --> HOST
    APP --> P_CLIP
    APP --> P_SHOT
    APP --> P_KEY
    APP --> P_TOP
```

> **架构设计红线**：
> 1. 所有业务与插件 crate 均**不依赖 `gpui`**，确保业务逻辑可脱离图形界面跑高速 `cargo test`，且内存边界清晰。
> 2. 只有 `sl-app`（以及截图插件的原生悬浮遮罩层）涉及 GPU/窗口绘制。

---

## 3. 九大核心功能技术实现方案

### 模块 1：GPUI 主窗口框架与极致低内存控制（`sl-app` + `sl-platform-win`）
- **无边框透明悬浮窗**：
  - 使用 `gpui::WindowOptions` 设置 `window_decorations: Some(WindowDecorations::Client)`、`kind: WindowKind::PopUp`、`window_background: WindowBackgroundAppearance::Blurred`（Windows 11 下调用 `DwmSetWindowAttribute(DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW)` 开启原生 Acrylic/Mica 磨砂）。
  - 居中定位与高度自适应：根据当前是否有「自定义组件区」或「搜索结果」动态调整窗口高度。
- **全局热键与系统托盘**：
  - 独立 Win32 消息循环线程调用 `RegisterHotKey`（默认 `Alt+Space` 唤起主面板、`Alt+V` 剪贴板、`Alt+A` 截图、`Win+Ctrl+T` 置顶），触发时通过 `flume` 通道唤醒 GPUI 主线程，耗时 `< 1ms`。
  - 使用 `tray-icon` 在系统托盘常驻单一图标（提供「打开面板」「设置」「查看内存占用」「退出」）。
- **静默态内存回收策略（保障 ≤ 15MB 的关键）**：
  - 面板隐藏（`Esc` 或失焦）时，先仅执行 `ShowWindow(SW_HIDE)` 保证短时间内再次唤起 `< 8ms`。
  - 启动一个 **Idle Timer（默认 5 秒）**：若窗口持续隐藏超过 5 秒，主动清空图片缩略图 LRU 缓存、销毁非活跃预览视图状态，并调用 Win32 `SetProcessWorkingSetSizeEx` / `EmptyWorkingSet` 提示 OS 回收闲置页框；需要时甚至可销毁重建 GPUI Window 释放 DirectX SwapChain 显存。

### 模块 2：ZTools 风格应用索引与极简网格搜索（`sl-core` + `sl-platform-win`）
- **应用来源扫描**：
  - 扫描开始菜单快捷方式（`%ProgramData%\Microsoft\Windows\Start Menu\Programs` 与 `%AppData%\...\Programs`，使用 `IShellLinkW` 解析 `.lnk` 目标路径与参数）。
  - 扫描 UWP / MSIX 应用（通过 `Windows.Management.Deployment.PackageManager` 或 `shell:AppsFolder` 枚举）。
  - 异步提取应用高清图标（`SHGetFileInfoW` / `IExtractImage`）并缓存为轻量 PNG 到 `%LocalAppData%\SuperLauncher\icon-cache\`，按需加载。
- **极速匹配与二次触发设计**：
  - 启动时将应用名、拼音全拼、拼音首字母构建紧凑索引（通常 200~500 项，内存 `< 500 KB`）。
  - 输入关键词时仅用 `nucleo-matcher` 过滤该内存表，**绝对不触发任何磁盘或文件索引查询**。
  - 下方「匹配推荐」网格固定追加「文件搜索 (Lumen)」入口，用户按 `Tab` 选中回车时，将当前输入词无缝传递给 `sl-search-file` 切换视图。

### 模块 3：Arke 极轻内核 + Lumen 交互外壳的全盘文件搜索（`sl-search-file`）
- **单面板多模式统一切换（不弹新窗口）**：
  - 主面板采用统一状态机 `Normal` / `Shell` / `FileSearch` 原地切换（`FileSearch` 展开为 `980 × 540` 双栏预览，退出自动恢复 `760px`）。
  - 支持在 `config.toml` 与「设置 → 常规与快捷键」中自由配置触发前缀（如 `shell_prefix = ">"` 可改为 `":"`，`file_search_prefix = "@"`）；同时「文件搜索」与「快捷命令」均作为对称图标入口出现在应用搜索与「匹配推荐」中，选中即原地切入对应模式。
- **Arke 风格双轨索引与 Everything 过滤语法**：
  - **极速模式（NTFS MFT + USN Journal）**：当进程拥有管理员权限时，直接读取 NTFS MFT + USN Journal 在数秒内构建全盘百万级文件紧凑内存索引并实时增量更新；**不做全盘 Tantivy 正文倒排索引**，坚守低内存与零后台掉电红线。
  - **免提权回退模式**：普通用户权限下自动通过 `jwalk` 并行扫描常用目录（桌面、文档、下载、各非系统盘/配置目录）并配合 `notify`（`ReadDirectoryChangesW`）增量维护，自动跳过 `node_modules`/`.git`/`WinSxS` 及 OneDrive 云占位符（防误下载）。
  - **查询语法**：支持 Everything 风格过滤（`ext:pdf`、`file:`、`folder:`、`size:>10mb`、`dm:today`）与拼音/模糊高亮匹配。
- **Lumen 风格交互与按需离线预览（画板 06）**：
  - **Tab 目录作用域**：选中文件夹按 `Tab` 锁定为顶部 `[📁 FolderName ×]` 面包屑胶囊，按 `Backspace` 或点 `×` 退出作用域。
  - **右侧按需离线预览（`Space` 开关）**：仅在选中文件且预览开启时异步解析该单个文件，支持 `calamine` 多工作表 Excel 表格预览、代码/Markdown 纯文本/高亮预览、图片缩略图预览与文件元信息预览。

### 模块 4：`>` 快速命令执行与内置简易终端（`sl-terminal`）
- **命令执行与自动进程回收**：
  - 检测到输入以 `>` 开头，切换为命令模式，读取用户配置的后端（默认 `powershell.exe -NoLogo -NoProfile -Command "<cmd>"`，可选 `pwsh.exe` / `cmd.exe` / `wsl.exe`）。
  - 通过 `portable-pty` 调用 Windows **ConPTY** 拉起子进程，并立即将进程加入 **Win32 Job Object**（配置 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）。
  - 后台读线程持续将 PTY 输出流喂给 `alacritty_terminal::Term`，同时提取最后一行非空文本更新到主面板的「自定义组件区」。
  - **完结自动关闭**：监听子进程退出事件，若用户未开启「保持会话」，立即关闭 ConPTY 句柄与 Job Object，彻底清理子进程树，零进程残留。
- **内置简易终端（参考 ELYTerminal）**：
  - 点击自定义组件区的活跃 Shell 卡片，打开 GPUI 终端窗口，直接绑定该会话的 `Arc<Mutex<Term>>`（无需重启进程，无缝看到之前所有输出并可直接键盘交互）。
  - 终端窗口右上角 `×` 仅隐藏/关闭 GPUI 视图窗口（不杀后台 Shell）；左侧会话栏每个条目右侧的 `×` 触发关闭对应 Job Object 终止 Shell；左侧顶部 `+` 新建交互式默认 Shell 会话。

### 模块 5：AI Agent Hook 监控与一键窗口跳转（`sl-agent-monitor`）
- **事件驱动 Named Pipe IPC（零端口、零轮询）**：
  - 内核启动时异步创建 Windows 命名管道 `\\.\pipe\superlauncher-agent`。
  - `sl-app` 兼作轻量 CLI：当以 `superlauncher hook agent --id ... --name ... --project ... --state ... --summary ... --pid ...` 启动时，不初始化任何 GPUI/窗口，直接向命名管道写入一条 JSON 事件并在 `< 5ms` 内退出。
- **状态管理与自定义组件区联动**：
  - 维护内存态 `HashMap<AgentId, AgentSession>`，按优先级排序（`waiting_approval` / `waiting_input` 置顶高亮 > `error` > `working` > `completed`），并通过定时心跳检查 `OpenProcess` 确认目标 `pid` 存活，进程已退出则自动清理卡片。
- **一键精准窗口跳转**：
  - 点击 Agent 卡片时，根据上报的 `hwnd` 或 `pid` 沿 `CreateToolhelp32Snapshot` 父进程链向上查找拥有可见顶层窗口的宿主进程（例如 Claude Code 运行在 Windows Terminal 或 VS Code 内，自动定位到对应的 Terminal/VS Code 顶层 `HWND`）。
  - 调用 `ShowWindow(hwnd, SW_RESTORE)`，必要时借助 `AttachThreadInput` 绕过 Windows 前台窗口锁定限制执行 `SetForegroundWindow(hwnd)`，实现 100% 稳定切换聚焦。

### 模块 6：统一插件架构与声明式插件设置（`sl-plugin-host` + `sl-protocol`）
- **核心 Trait 设计（`sl-protocol`）**：
  ```rust
  pub trait SlPlugin: Send + Sync {
      fn manifest(&self) -> PluginManifest;
      fn settings_schema(&self) -> Vec<SettingField>;
      fn on_load(&mut self, ctx: &PluginContext) -> anyhow::Result<()>;
      fn on_unload(&mut self) -> anyhow::Result<()>;
      fn on_config_changed(&mut self, cfg: &toml::Table) -> anyhow::Result<()>;
      fn on_hotkey(&mut self, hotkey_id: &str) -> anyhow::Result<()>;
      fn search(&self, query: &str) -> Vec<SearchItem>;
  }
  ```
- **统一「设置 → 插件设置」渲染**：
  - `SettingField` 支持 `Toggle`、`Hotkey`、`ColorPicker`、`Number`、`Select`、`KeymapRuleList`（映射规则表）等原语。
  - 宿主设置界面自动根据每个插件返回的 `settings_schema()` 生成原生 GPUI 表单，修改后持久化到 `plugins/<id>.toml` 并调用 `on_config_changed` 热重载。
- **渐进式外部插件扩展**：
  - Phase 1~3：4 个官方核心插件作为 Workspace 内独立 crate 编译，零 ABI 损耗且可随时开关卸载。
  - Phase 4+：在 `sl-plugin-host` 中引入 `wasmtime`（支持第三方 Headless / 声明式 UI / Widget 插件）及动态库加载器。

### 模块 7：剪贴板历史插件（`sl-plugin-clipboard`，参考 CopyBox）
- **零轮询捕获**：在独立隐藏消息窗（`HWND_MESSAGE`）调用 `AddClipboardFormatListener`，收到 `WM_CLIPBOARDUPDATE` 时读取剪贴板。
- **隐私屏蔽**：优先检查 `IsClipboardFormatAvailable` 是否包含 `ExcludeClipboardContentFromMonitorProcessing` 或 `Clipboard Viewer Ignore`，命中则直接跳过。
- **高保真格式保存**：
  - 图片：优先读取注册格式 `"PNG"`，其次读取 `CF_DIBV5` 完整保留 Alpha 透明通道；通过内容 SHA-256 去重，原图以无损 PNG 存盘，数据库存元信息与小尺寸缩略图。
  - 富文本（`HTML Format` / `Rich Text Format`）：经 `lz4_flex` 压缩存入 `rusqlite`（WAL 模式），同时提取纯文本列建立 FTS5 全文搜索索引。
- **来源应用追踪**：捕获瞬间调用 `GetForegroundWindow` + `GetWindowThreadProcessId` + `QueryFullProcessImageNameW` 记录来源应用名称。
- **极速粘贴**：用户按 `Enter` 时写回剪贴板（支持 `Shift+Enter` 仅写 `CF_UNICODETEXT` 纯文本），隐藏面板后延迟 ~30ms 通过 `SendInput` 发送 `Ctrl+V`。

### 模块 8：超级截图与贴图插件（`sl-plugin-screenshot`，参考 Snow-Shot）
- **极速冻结抓帧**：触发 `Alt+A` 时，通过 `windows-capture`（DXGI Desktop Duplication，回退 WGC）抓取所有显示器当前帧到内存，创建覆盖全虚拟桌面的无边框置顶全屏遮罩窗口。
- **智能边界识别**：鼠标移动时节流调用 Win32 `IUIAutomation::ElementFromPoint` + `DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)` 实时高亮当前窗口或子控件边界。
- **标注与导出**：选区内矢量图层（矩形、箭头、画笔、马赛克、文字、序号）在 GPUI Canvas 绘制；点击「复制」时将底层位图与矢量标注合成透明/无损 PNG 写入剪贴板（同时触发 `plugin-clipboard` 记录）。
- **桌面贴图（Pin to Screen）**：点击「贴图」创建一个独立的 `HWND_TOPMOST` 无边框 GPUI 小窗口展示该截图，支持滚轮缩放、`Ctrl+滚轮` 调透明度、拖拽移动与右键 OCR/关闭。
- **本地零体积 OCR**：点击「OCR」将选区位图封装为 WinRT `SoftwareBitmap`，直接调用 `Windows.Media.Ocr.OcrEngine::TryCreateFromUserProfileLanguages()` 离线识别并复制文本。

### 模块 9：键盘改键 & 窗口置顶插件（`sl-plugin-keymap` & `sl-plugin-ontop`，参考 PowerToys）
- **`sl-plugin-keymap`**：
  - 仅在插件启用时启动一条 `THREAD_PRIORITY_HIGHEST` 线程安装 `SetWindowsHookExW(WH_KEYBOARD_LL)`；插件关闭时立即 `UnhookWindowsHookEx` 并退出线程。
  - 规则表保存在 `ArcSwap<KeymapTable>`，钩子回调微秒级查表；需要过滤应用作用域时缓存最近一次前台窗口 `HWND -> exe_name` 映射，避免重复查询进程名。
  - 屏蔽自己通过 `SendInput` 注入的事件（检查 `LLKHF_INJECTED` 或自定义 `dwExtraInfo` 魔数），防止死循环。
- **`sl-plugin-ontop`**：
  - 触发 `Win+Ctrl+T` 对前台窗口切换 `SetWindowPos(hwnd, HWND_TOPMOST / HWND_NOTOPMOST, ...)`。
  - 为每个置顶窗口创建极轻的 `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` 透明描边窗口，使用 GDI+/Direct2D 仅绘制四周彩色圆角边框。
  - 监听 `SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE / EVENT_OBJECT_DESTROY / EVENT_SYSTEM_MINIMIZESTART)` 实时同步边框几何，目标窗口关闭时自动清理。

---

## 4. 分阶段模块化开发路线图（渐进式可验收）

严格按照**先搭骨架与性能基线 → 再逐个接入独立功能模块 → 最后打通插件生态**的节奏推进，每个 Milestone 结束后都可实际运行并验收。

| 阶段 | 目标与交付物 | 涉及 Crate | 核心验收标准 |
| :--- | :--- | :--- | :--- |
| **M1：极简内核与主面板 MVP** | Workspace 初始化、GPUI 无边框磨砂主面板、全局热键 `Alt+Space`、系统托盘、开始菜单应用扫描 + 拼音模糊搜索、ZTools 8 列网格界面、空闲态内存回收机制 | `sl-protocol`, `sl-platform-win`, `sl-core`, `sl-app` | `Alt+Space` 16ms 内唤起；搜应用回车秒开；隐藏 5 秒后常驻内存 **≤ 15 MB** |
| **M2：`>` 命令执行 + 自定义组件区 + 内置终端** | 主面板网格下方自定义组件槽位、`>` 拉起 PowerShell/ConPTY 并完结自动关闭、活跃 Shell 状态条、参考 ELYTerminal 的内置简易终端窗口 | `sl-terminal`, `sl-core`, `sl-app` | 输入 `> ping -n 5 127.0.0.1` 在自定义组件区实时显示进度，点击打开内置终端接管，结束后自动关进程 |
| **M3：AI Agent Hook 监控与窗口跳转** | Named Pipe 服务、`superlauncher hook agent` CLI、自定义组件区 Agent 状态卡片、父进程树定位并一键跳转聚焦目标窗口 | `sl-agent-monitor`, `sl-platform-win`, `sl-app` | 命令行模拟上报 `waiting_approval` 立即置顶展示卡片，点击 100% 切回目标终端/IDE 窗口 |
| **M4：Lumen 风格全盘文件搜索与离线预览** | 主面板「文件搜索」二次触发、MFT/USN（+普通权限回退）索引、`Tab` 目录作用域下钻、右侧 Excel 多工作表/代码/图片/PDF 离线预览 | `sl-search-file`, `sl-app` | 日常搜应用零文件索引开销；进入文件搜索毫秒级出结果；`Tab` 锁定目录 + 右侧实时预览 `.xlsx` |
| **M5：插件宿主 + 设置界面 + 改键/置顶插件** | `sl-plugin-host` 生命周期管理、设置中心「插件设置」声明式表单渲染、`sl-plugin-keymap`、`sl-plugin-ontop` | `sl-plugin-host`, `sl-plugin-keymap`, `sl-plugin-ontop`, `sl-app` | 在设置界面热重载 `CapsLock→Esc` 与 `Win+Ctrl+T` 窗口置顶高亮框；关闭插件即零钩子 |
| **M6：CopyBox 风格剪贴板历史插件** | `Alt+V` 双栏剪贴板工作台、透明 PNG/`CF_DIBV5` 无损保留、LZ4 富文本、纯文本粘贴、来源追踪、密码管理器忽略 | `sl-plugin-clipboard`, `sl-app` | 透明圆角截图粘贴无白底；支持关键词搜索历史与 `Shift+Enter` 纯文本粘贴 |
| **M7：Snow-Shot 风格截图与贴图插件** | `Alt+A` DXGI 极速抓帧、智能窗口选区、标注工具栏、桌面贴图（Pin）、WinRT 离线 OCR | `sl-plugin-screenshot`, `sl-app` | 毫秒级冻结屏幕、标注复制自动进剪贴板、一键桌面贴图与本地中文 OCR |
| **M8：外部第三方插件扩展（WASM）** | 在 `sl-plugin-host` 中接入 `wasmtime`，支持加载外部 `.slp` 插件包与自定义 Widget | `sl-plugin-host`, `sl-protocol` | 外部编译的 WASM 示例插件可热安装并在主面板/自定义组件区运行 |
