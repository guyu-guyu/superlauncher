# SuperLauncher 产品与技术架构设计文档

> **愿景**：用单一、极致轻量、毫秒级唤起的原生启动器，彻底取代桌面常驻的启动器、文件搜索、截图贴图、剪贴板历史与 PowerToys 等多套后台软件。

---

## 1. 项目定位与核心目标

### 1.1 痛点分析
现代 Windows 桌面重度用户通常需要同时常驻 4~6 款效率工具（如启动器、Everything、剪贴板管理、截图软件、PowerToys），带来显著的负面体验：
- **内存膨胀**：多个 Electron / .NET 进程常驻，空闲内存合计动辄 300MB ~ 800MB。
- **体验割裂**：热键频繁冲突、UI 风格各异、托盘图标杂乱、更新与配置分散。
- **唤醒卡顿**：多套前端框架冷启动或页面重绘慢，破坏心流。

### 1.2 核心性能指标（KPI）

| 指标项 | 目标值 | 核心保障手段 |
| :--- | :--- | :--- |
| **后台常驻内存（Working Set）** | **≤ 15 MB** | 隐藏面板时释放 GPU SwapChain/纹理与非活跃视图树，仅留极轻系统钩子线程 |
| **面板激活态内存** | **≤ 35 MB** | 纯 Rust + GPUI 原生渲染，零 WebView/Chromium 开销 |
| **热键唤起延迟（Hotkey → First Frame）** | **≤ 16 ms** | 常驻消息循环 + 预编译着色器 + 内存常驻轻索引 |
| **全盘文件搜索响应（100 万级文件）** | **≤ 10 ms** | NTFS MFT 初始扫描 + USN Journal 增量索引 + 紧凑 Arena 内存布局 |
| **核心安装包体积** | **≤ 12 MB** | 单二进制核心，重型功能（OCR、高级插件）按需加载 |

### 1.3 参考项目与能力吸收矩阵

| 参考项目 | 吸收的核心能力 | 在 SuperLauncher 中的落位 |
| :--- | :--- | :--- |
| **[ZTools](https://github.com/ZToolsCenter/ZTools)** | 极简现代搜索面板外观、插件快捷标签、指令匹配与声明式 UI 插件生态 | **主界面交互规范 + 插件平台层** |
| **[PowerToys](https://github.com/microsoft/powertoys)** | Keyboard Manager（单键/组合键映射，支持应用作用域）+ Always On Top（窗口置顶与高亮边框） | **官方核心插件：`plugin-keyboard-manager` / `plugin-always-on-top`** |
| **[Lumen](https://github.com/Surfire/Lumen)** | 毫秒级全盘文件搜索、目录过滤策略（`filter_policy`）、后台节流与本地隐私边界 | **内置极速文件搜索引擎（Core Built-ins）** |
| **[CopyBox](https://github.com/1Than499/CopyBox)** | 纯原生剪贴板工作台、透明 PNG/`CF_DIBV5` 无损保留、富文本 LZ4 压缩与纯文本切换、来源应用追踪 | **官方核心插件：`plugin-clipboard`** |
| **[Snow-Shot](https://github.com/mg-chao/snow-shot)** | 智能窗口/元素选区截图、标注工具栏、桌面贴图（Pin）、滚动截屏与本地离线 OCR | **官方核心插件：`plugin-screenshot`** |
| **[ELYTerminal](https://github.com/ELY-Open-Source/ELYTerminal)** | 同源 Rust + GPUI + `alacritty_terminal` 终端渲染、会话运行状态侧栏与毛玻璃终端美学 | **内置简易终端（接管 `>` 活跃 Shell 会话）** |

---

## 2. 技术选型与极致轻量化架构

### 2.1 UI 框架选择：为什么首选 GPUI？
用户提出使用 **GPUI**（或 CPUI）进行编写：
- **首选 GPUI**（Zed 团队开源的 Rust 原生 GPU 加速 UI 框架）：
  - **纯 Rust + 原生 GPU 渲染**：Windows 端基于 DirectX / Blade 后端直接提交 GPU 绘制命令，无浏览器内核、无 GC 停顿，支持 120fps 丝滑动画与超大列表虚拟滚动。
  - **混合渲染模型**：结合保留式视图状态与即时式声明排版（类似 Tailwind/Flexbox 语法），极适合构建启动器、剪贴板卡片流、设置面板和插件声明式 UI。
- **关于 CPUI / 极致低显存考量**：
  - GPU 窗口常驻时，SwapChain 与显存缓存可能会增加 15~30MB 的进程提交内存。因此我们在架构上采用 **「活跃态 GPUI 加速 + 隐藏态 Surface 回收」** 策略：窗口隐藏超过 3 秒后，主动释放渲染表面与图像缓存纹理，使静默常驻内存回落至纯 Win32 后台服务水平（< 15MB），兼顾极速渲染与极致省内存。

### 2.2 整体分层架构

```mermaid
flowchart TD
    subgraph UI["GPUI 渲染层 (On-Demand GPU Surface)"]
        MainPanel["主搜索面板 (ZTools 风格 + 自定义组件区)"]
        MiniTerm["内置简易终端 (ELYTerminal 风格 · alacritty_terminal)"]
        PluginView["声明式插件视图容器"]
        OverlayMgr["独立悬浮层 (截图遮罩 / 桌面贴图 / 置顶高亮框)"]
    end

    subgraph PluginRuntime["插件运行时层 (Lazy Load + Idle Unload)"]
        WasmHost["WASM / Native ABI 宿主"]
        DeclUI["声明式 UI & 设置协议桥 (List / Grid / Detail / SettingsForm / Widget)"]
        ClipboardPlugin["插件: CopyBox 剪贴板历史"]
        ShotPlugin["插件: Snow-Shot 截图与贴图"]
        KeymapPlugin["插件: PowerToys 键盘改键"]
        TopPlugin["插件: PowerToys 窗口置顶"]
        ThirdParty["第三方社区插件 (.slp)"]
    end

    subgraph Core["SuperLauncher Core (单进程常驻内核 ≤ 15MB)"]
        EventBus["异步事件总线 (Tokio / Flume)"]
        SearchEngine["统一检索与打分引擎 (App + Command + File + Plugin)"]
        ShellRunner["快速 Shell 调度器 ('>' 命令 + ConPTY 自动回收)"]
        AgentMonitor["AI Agent 状态监控器 (Hook / Named Pipe 接收 + 窗口跳转)"]
        FileIndex["Lumen 风格全盘文件索引 (MFT + USN)"]
        Store["本地存储 (SQLite WAL + LZ4 + TOML)"]
    end

    subgraph OS["Windows 原生系统层 (Win32 / DXGI / NTFS / ConPTY)"]
        Hook["WH_KEYBOARD_LL / RegisterHotKey"]
        ClipAPI["AddClipboardFormatListener"]
        ConPTY["Windows ConPTY (CreatePseudoConsole)"]
        NTFS["DeviceIoControl (MFT / USN Journal)"]
        DXGI["DXGI Desktop Duplication / WGC"]
        DWM["DWM / SetWindowPos / UI Automation"]
    end

    UI <--> Core
    UI <--> DeclUI
    PluginRuntime <--> Core
    Core <--> OS
    ClipboardPlugin -.-> ClipAPI
    ShotPlugin -.-> DXGI
    ShotPlugin -.-> DWM
```

---

## 3. 核心内置模块设计（Core Built-ins）

以下能力直接内置于单进程内核中，共享热键系统、主题系统与内存索引，零额外进程开销。

### 3.1 ZTools 风格主面板与极简网格交互
- **视觉形态**：无边框圆角居中悬浮面板（默认宽 `760px`，高度随内容紧凑自适应）。支持 Windows 11 Mica / Acrylic 背景模糊与深浅主题（默认极简清爽通透风格）。
- **极简顶部搜索栏**：
  - 左侧：大号主输入框，默认占位提示 `搜索应用和指令 / 粘贴文件或图片`；进入插件/子模式（如「文件搜索」「剪贴板」）后，左侧显示对应插件 Tag 胶囊（按 `Backspace` 一键退回主搜索）。
  - 右侧：输入态时轻提示 `切换选中 [Tab]` + 最右侧圆形 Logo 图标（点击进入设置/插件中心）。**不常驻冗余的模式过滤胶囊与快捷插件条**，保持极致纯净。
- **默认网格视图（空输入态）**：
  - 下方仅展示 **「最近使用」**（右侧带 `展开 (N)`），以 **高密度图标网格（默认每行 8~9 列，图标居中 + 名称居中）** 展示高频应用与最近调用的插件，选中项以柔和圆角底块高亮。
- **自定义组件区域（Custom Widget Slot）**：
  - 位于主面板图标网格区正下方，用于承载内置模块或插件的轻量实时状态小组件（如 **AI Agent 工作状态监控**、**活跃 Shell 进程状态**、倒计时/下载进度等）。
  - **按需展开原则**：无活跃组件时该区域自动折叠隐藏（0px 高度），保证日常主面板极致纯净；当有活跃任务（例如外部 AI Agent 正在工作/等待审批，或 `>` 拉起的后台 Shell 正在执行）时自动平滑呈现。
- **零冗余按需触发机制**：
  - **剪贴板历史、区域截图、键盘改键、窗口置顶等能力不在主面板常驻占位**；日常仅通过 **全局快捷键直达**（如 `Alt+V` / `Alt+A` / `Win+Ctrl+T`）或 **输入关键词匹配** 出现。
  - **文件搜索采用「二次触发」**：输入关键词时，主面板默认仅检索极轻的本地应用与插件指令索引（微秒级、零磁盘/索引遍历开销），结果以图标网格呈现；下方「匹配推荐」区提供 **「文件搜索」** 入口图标，用户按 `Tab` 切至「文件搜索」并 `Enter` 才二次触发进入 Lumen 全盘文件搜索子视图（亦支持自定义快捷键直达），彻底避免只想开应用时触发文件检索的额外性能开销。
  - **`>` 快速执行 Shell 命令**：在主输入框键入 `>` 后跟任意命令（如 `> cargo build --release`），回车直接拉起配置的后端 Shell 执行，命令完成后自动关闭 Shell 进程。
- **全键盘操作流**：
  - `Alt + Space`（可自定义）：全局唤起/隐藏。
  - `↑ / ↓ / ← / →`：在图标网格间自由移动；`Tab`：在结果与「匹配推荐」（如文件搜索）间快速切换选中。
  - `Enter`：启动应用或进入选中的插件/文件搜索；`Esc`：逐级返回（清空输入 → 退出插件子视图 → 隐藏窗口）。

### 3.2 极速全盘文件搜索（参考 Surfire/Lumen）
- **索引引擎**：
  - 首次启动通过 NTFS MFT（Master File Table）并行读取全盘文件元数据，百万级文件建立索引仅需 1~3 秒。
  - 运行期通过 **USN Journal** 监听文件系统增量变更，几乎零 CPU 占用。
- **极简内存占用**：
  - 文件名统一存入紧凑字符串 Arena，父目录使用 `u32` 节点索引链（避免重复存储完整路径字符串），100 万条记录仅占用约 ~20MB 压缩索引或通过 mmap 按需分页加载。
- **过滤策略与节能（`filter_policy`）**：
  - 内置智能忽略规则（`node_modules`、`.git/objects`、`$Recycle.Bin`、`Windows/WinSxS` 等），支持用户自定义白名单/黑名单。
  - 笔记本电池模式自动降低后台 USN 合并频率，保证零掉电感。
- **交互体验（二次触发 + Tab 目录作用域 + 离线多格式预览）**：
  - 主搜索框默认**不自动运行全盘文件检索**，避免用户只想启动应用时产生额外 CPU/内存查询开销。
  - 输入关键词后，在下方「匹配推荐」网格中按 `Tab` 选中 **「文件搜索」** 并回车（或通过独立热键直达），即可携带当前关键词进入 Lumen 文件搜索子视图。
  - **Tab 目录作用域下钻**：选中任意文件夹按 `Tab`，即将其锁定为顶部目录作用域胶囊（如 `[📁 Finance ×]`），后续搜索仅限该目录下实时高亮匹配；按 `Backspace` 或点 `×` 退出作用域。
  - **右侧原生离线预览（`Space` 开关）**：支持 Markdown/代码语法高亮、图片缩略图、PDF 页预览以及 **多工作表 Excel 离线表格预览**（支持工作表 Tab 切换与单元格行列号展示），底部提供 `↵ 打开`、`Ctrl+↵ 在资源管理器中显示`、`Ctrl+K 更多操作`。

### 3.3 `>` 快速命令执行与内置简易终端（参考 ELYTerminal）
- **命令触发与后端配置**：
  - 在主面板输入 `>` 加命令（如 `> ipconfig /flushdns`、`> git status`、`> cargo build --release`），回车立即执行。
  - 后端 Shell 可在设置中自由切换，Windows 默认使用 `PowerShell`（支持 `powershell.exe`、`pwsh.exe`、`cmd.exe`、`Git Bash`、`WSL`）。
  - **执行完毕自动关闭**：通过 Windows ConPTY（`CreatePseudoConsole`）以非交互一次性参数（如 `-NoProfile -Command "<cmd>"`）拉起 Shell；命令退出后自动关闭 PTY 句柄并清理进程树，零僵尸进程残留。
- **活跃 Shell 进程状态（主面板自定义组件区域）**：
  - 当命令正在执行时，主面板网格下方的**自定义组件区域**自动展示活跃 Shell 状态条：显示 Shell 后端徽章（`PS`）、执行中的命令、实时状态点（运行中 / 等待输入 / 报错）、已运行耗时、最新一行输出预览，以及一键「终止 (`×`)」和「在内置终端中打开」操作。
  - 支持同时存在多个活跃 Shell 任务，横向滚动或堆叠展示。
- **内置简易终端（参考 [ELYTerminal](https://github.com/ELY-Open-Source/ELYTerminal)）**：
  - 点击任意活跃 Shell 状态条，立即拉起内置简易终端窗口并无缝接管该 ConPTY 会话的完整输出与交互输入（如确认 `y/n`、输入密码等）。
  - **同源 Rust + GPUI 轻量化实现**：借鉴 ELYTerminal 的 GPUI + `alacritty_terminal` 渲染架构，但裁剪掉重型 Git/文件侧栏以坚守低内存红线，采用 **「极简双栏布局」**：
    - **左侧会话栏（可折叠）**：顶部提供 `+` 按钮新建 Shell 会话；列出当前活跃与最近结束的 Shell 会话，用颜色指示点标明状态（运行中 / 等待输入 / 成功退出 / 异常退出），每个活跃会话右侧带独立关闭按钮 `×` 用于终止该会话并关闭对应 Shell 进程。
    - **右侧真彩终端主体**：支持 TrueColor ANSI、Powerline 几何连线、`win32-input-mode`、毛玻璃透明背景与顶部「执行完自动关闭 / 保留会话」切换开关；窗口右上角仅保留面板关闭按钮 `×`（仅关闭终端面板、不中断后台活跃 Shell，回到主面板自定义组件区继续观察）。
  - **零常驻内存**：无终端窗口打开时，不分配终端 Cell 网格与字形纹理缓存；关闭窗口后立即释放渲染上下文。

### 3.4 AI Agent 状态监控与一键窗口跳转（Hook 驱动）
- **设计理念（纯事件驱动，零轮询开销）**：
  - 面向同时运行多个 AI Coding Agent（如 Claude Code、Antigravity、Cursor、Codex、Gemini CLI 等）的开发场景，无需扫描进程或截图识别，而是通过**给目标 Agent 添加生命周期 Hook** 主动推送状态，SuperLauncher 后台几乎零 CPU 占用。
- **轻量化 Hook 上报协议**：
  - 提供极速 CLI 子命令与 Windows 命名管道（`\\.\pipe\superlauncher-agent`，零网络端口占用）：
    ```powershell
    # 示例：在 Claude Code / Antigravity / Cursor 的 Hook 中配置
    superlauncher hook agent --id "claude-api" --name "Claude Code" --project "api-server" --state "waiting_approval" --summary "请求执行 npm test" --pid $PID
    ```
  - 支持标准状态机：`working`（执行中，蓝/绿脉冲）、`waiting_approval` / `waiting_input`（等待人工介入，琥珀橙高亮并自动置顶排序）、`completed`（已完成，翡翠绿）、`error`（出错，珊瑚红）；进程退出或超时自动清理过期状态。
  - 设置页内置主流 Agent 的一键 Hook 配置生成器（复制 JSON/脚本即可接入）。
- **自定义组件区展示与一键窗口跳转**：
  - 在主面板网格下方的**自定义组件区域**实时展示各活跃 Agent 卡片（Agent 图标、名称/项目、状态徽章、当前步骤摘要、已耗时）。
  - **点击直达目标窗口**：Hook 上报时记录目标 `pid` / `hwnd` / 窗口标题（自动沿父进程树定位其宿主 IDE 或终端顶层窗口）；用户点击卡片后，SuperLauncher 调用 Win32 `ShowWindow(SW_RESTORE)` + `SetForegroundWindow` 瞬时恢复并聚焦该 Agent 窗口，同时自动隐藏启动器主面板。

---

## 4. 插件扩展架构（参考 ZTools，全面原生化）

为了兼顾类似 ZTools 的丰富生态与极致低内存，SuperLauncher 放弃 Electron 多 WebView 方案，采用 **「三层原生插件模型」**。

### 4.1 插件类型与能力边界

| 插件类型 | 运行载体 | 渲染方式 | 适用场景 | 内存开销 |
| :--- | :--- | :--- | :--- | :--- |
| **1. Headless 指令插件** | WASM (Wasmtime) | 返回标准结果列表，由主面板渲染 | 翻译、计算器、UUID、查文档、快捷脚本 | < 1 MB |
| **2. 声明式 UI 插件** | WASM 或 Native DLL | 输出声明式组件树（List / Grid / SplitDetail / Form / ActionBar），由宿主 GPUI 原生绘制 | **CopyBox 剪贴板历史**、色板、正则测试、JSON 格式化 | 1 ~ 3 MB |
| **3. Native Overlay 插件** | 签名 Native Rust/C-ABI DLL | 经宿主授权申请独立 GPU/Layered 透明窗口 | **Snow-Shot 截图与贴图**、屏幕取色、标尺 | 按需加载，用完即卸载 |

### 4.2 插件清单规范（`plugin.toml`）
```toml
[plugin]
id = "official.clipboard"
name = "剪贴板历史"
version = "1.0.0"
kind = "declarative-ui"       # headless | declarative-ui | native-overlay
entry = "plugin_clipboard.dll"

[lifecycle]
activation = "on-startup-service" # on-demand | on-startup-service
idle_unload_secs = 300            # UI 关闭 5 分钟后自动释放 UI 状态内存

[[triggers]]
keyword = "cb"
hotkey = "Alt+V"
description = "打开剪贴板历史工作台"

[permissions]
clipboard_read = true
clipboard_write = true
local_storage = "clipboard.db"
```

### 4.3 生命周期、内存回收与统一插件设置
- **按需激活（Lazy Load）**：未触发的插件只读取 `plugin.toml` 元数据（几 KB），不加载代码段；不需要的功能（如改键、窗口置顶）直接关闭插件即完全不注册系统钩子、零内存占用。
- **后台轻服务分离**：如剪贴板插件将「剪贴板监听写入 DB」与「历史工作台 UI 视图」解耦；平时仅常驻极轻的监听器，唤起 `Alt+V` 时才构建 GPUI 视图树，关闭后立即回收缩略图纹理。
- **统一插件设置界面（Declarative Settings Schema）**：所有插件（含键盘改键、窗口置顶、剪贴板、截图）均无需单独开发设置窗口，只需在 `plugin.toml` 或运行时声明配置项（开关、快捷键、颜色选择器、规则映射表等），即可由宿主的 **「设置 → 插件设置」** 统一渲染原生 GPUI 配置界面并支持热重载。

---

## 5. 首批官方核心插件设计

### 5.1 剪贴板历史插件（参考 1Than499/CopyBox）
- **热键与入口**：`Alt + V` 直达，或在主面板输入 `cb` 进入。
- **核心特性**：
  - **高保真多格式存储**：
    - 图片：无损保留 **Alpha 透明通道 PNG** 与 `CF_DIBV5`，彻底解决透明圆角截图粘贴到 Office/浏览器变白底的问题；大图片自动落盘并以缩略图按需加载。
    - 富文本（HTML / RTF）：使用 **LZ4 极速压缩** 存入本地 SQLite WAL 数据库，卡片支持一键切换「原格式粘贴 / 纯文本粘贴」。
  - **隐私保护**：自动识别并跳过 `ExcludeClipboardContentFromMonitorProcessing`、`CanIncludeInClipboardHistory` 等敏感剪贴板格式（兼容主流密码管理器）。
  - **高效工作台 UI**：
    - 顶部搜索框 + 智能分类标签（全部 / 文本 / 图片 / 链接 / 代码 / 置顶）。
    - 左侧卡片流列表（显示来源应用图标、内容摘要/图片缩略图、格式徽章、时间戳、字符数/分辨率）。
    - 右侧实时详情预览区 + 底部快捷动作栏（`Enter` 粘贴、`Shift+Enter` 纯文本粘贴、`P` 置顶、`Del` 删除）。

### 5.2 超级截图与贴图插件（参考 mg-chao/snow-shot）
- **热键与入口**：`Alt + A`（区域截图）、`Alt + S`（贴图）、`Alt + O`（截图 OCR），或主面板输入 `shot`。
- **核心特性**：
  - **零延迟抓帧**：调用 **DXGI Desktop Duplication**（回退至 `Windows.Graphics.Capture`）毫秒级冻结全屏画面，支持多显示器不同 DPI 独立缩放。
  - **智能边界吸附**：移动鼠标时自动调用 UI Automation / DWM 识别窗口与控件区域，一键点击即选定窗口，支持滚轮微调选区层级。
  - **悬浮标注工具栏**：选区下方紧贴精致工具条，提供矩形、椭圆、箭头、画笔、马赛克/模糊、序号标注、文字、局部高亮、撤销/重做。
  - **桌面贴图（Pin to Screen）**：一键将截图悬浮置顶于桌面任意位置，支持滚轮缩放、`Ctrl+滚轮` 调透明度、双击隐藏/恢复、右键导出或 OCR。
  - **按需本地 OCR**：支持调用 Windows 原生 `Windows.Media.Ocr`（零额外体积）或按需加载本地 ONNX 模型（识别完空闲 60 秒后自动卸载模型释放内存）。

### 5.3 键盘管理器插件（`plugin-keyboard-manager`，参考 PowerToys）
- **配置入口**：统一位于 **设置 → 插件设置 → 键盘改键**，支持规则热重载、一键启用/禁用插件。
- **核心能力**：
  - **单键重映射**：如 `CapsLock → Esc`（支持短按 `Esc` / 长按 `Ctrl` 进阶模式）、`RightAlt → Ctrl`。
  - **组合键重映射**：如 `Alt + H/J/K/L → 方向键`、`Ctrl + Shift + V → 联动剪贴板纯文本粘贴`。
  - **应用级作用域**：可设为全局生效、仅指定进程生效（如 `Code.exe`）或排除特定进程（如全屏游戏）。
- **低延迟实现**：仅在插件启用时启动独立高优先级 Win32 `WH_KEYBOARD_LL` 线程，规则表采用无锁只读快照（`ArcSwap`）在微秒内查表放行或注入按键，绝不阻塞 UI。

### 5.4 窗口置顶插件（`plugin-always-on-top`，参考 PowerToys）
- **配置入口**：统一位于 **设置 → 插件设置 → 窗口置顶**，无需独立窗口。
- **核心能力**：
  - 全局热键（默认 `Win + Ctrl + T`）一键切换当前前景窗口 `HWND_TOPMOST`。
  - 为已置顶窗口附加极轻的 `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE` 透明高亮描边层，通过 `EVENT_OBJECT_LOCATIONCHANGE` 跟随目标窗口移动并自动适配 Windows 11 圆角。
  - 在插件设置中可自定义热键、边框颜色、粗细（默认 `2px`）、置顶提示音与排除应用列表。

---

## 6. 视觉设计规范（ZTools 极简现代风）

- **配色系统（Dark Mode 默认）**：
  - 主面板底色：`#14161A`（92% 不透明度 + Mica/Acrylic 背景模糊）
  - 次级卡片/侧边栏底色：`#1C1F26`
  - 选中/高亮态背景：`#262B36`（左侧 `3px` 强调指示条 `#4F8CFF`）
  - 边框分割线：`#2A2F3A`（1px 极细高光描边）
  - 主文本：`#F3F5F9`；次级文本：`#949BA8`；弱提示文本：`#626A78`
  - 强调色：电光蓝 `#4F8CFF`（主交互）、翡翠绿 `#22C55E`（文件/置顶激活）、琥珀橙 `#F59E0B`（剪贴板/警告）、紫罗兰 `#A855F7`（插件/OCR）
- **排版与间距**：
  - UI 字体：`Segoe UI Variable` / `PingFang SC` / `Microsoft YaHei UI`
  - 代码与快捷键字体：`JetBrains Mono` / `Cascadia Code`
  - 面板大圆角：`14px`；卡片/输入框圆角：`8px`；快捷键键帽圆角：`4px`
  - 严格 4px/8px 栅格系统，保证高信息密度下依然清爽透气。

---

## 7. 迭代开发路线图（Roadmap）

1. **Phase 1 — 极速内核与主面板（MVP）**
   - 搭建 Rust + GPUI Windows 工程骨架，实现无边框亚克力主面板与隐藏态 Surface 释放机制。
   - 实现全局热键注册、应用索引（Start Menu / UWP / Path）、拼音模糊搜索与基础系统命令。
   - 建立内存监控基准测试（确保静默常驻 ≤ 15MB，唤起 ≤ 16ms）。
2. **Phase 2 — 内置系统增强（替代 Everything + PowerToys 核心）**
   - 接入 NTFS MFT + USN Journal 全盘文件搜索引擎（Lumen 过滤与节能策略）。
   - 实现 Keyboard Manager（单键/组合键 + 应用作用域）与 Always On Top（置顶 + 彩色高亮边框）。
3. **Phase 3 — 原生插件引擎与市场**
   - 完成 `plugin.toml` 规范、WASM/Native ABI 宿主、声明式 UI 协议渲染器与插件生命周期卸载器。
   - 实现插件管理中心（启用/禁用、快捷键绑定、内存占用实时查看）。
4. **Phase 4 — 杀手级官方插件（替代 CopyBox + Snow-Shot）**
   - 开发 `plugin-clipboard`（透明 PNG/DIBV5、富文本 LZ4、双栏预览、来源追踪）。
   - 开发 `plugin-screenshot`（DXGI 抓帧、智能选区、标注工具栏、桌面贴图、按需 OCR）。
