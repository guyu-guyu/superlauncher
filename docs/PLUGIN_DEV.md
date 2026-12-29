# SuperLauncher 第三方 WASM 插件开发指南（ABI v1）

SuperLauncher 内置基于 **`wasmi`** 的纯 Rust 轻量级 WebAssembly 沙箱运行时，允许社区开发者使用 **Rust / Zig / AssemblyScript / Go (TinyGo) / C** 等任意可编译到 `wasm32-unknown-unknown` 的语言编写跨语言、零依赖、毫秒级响应的第三方插件。

---

## 1. 插件目录结构与安装方式

外部第三方插件统一存放在：

```text
%AppData%\SuperLauncher\plugins\external\<plugin_id>\
├── plugin.toml    # 插件清单（必需）
└── plugin.wasm    # 编译后的 WebAssembly 模块（必需，文件名由 entry 字段指定）
```

### 热加载体验
1. 打开 **SuperLauncher 设置中心 → 第三方插件 → 外部插件管理**；
2. 点击 **「安装示例 WASM 插件」** 可立即自动生成并热加载 `demo.uuid-tools`，随后按 `Alt + Space` 输入 `demo` / `uuid` / `wasm` 即可体验；
3. 开发自己的插件时，将 `plugin.toml` 与编译好的 `plugin.wasm` 放入 `%AppData%\SuperLauncher\plugins\external\<your-plugin-id>\`，在设置中心点击 **「重新扫描热加载」** 即可生效，无需重启 SuperLauncher。

---

## 2. `plugin.toml` 清单规范

```toml
[plugin]
id = "demo.uuid-tools"
name = "UUID 工具箱"
version = "0.1.0"
description = "输入 uuid / demo 快速生成随机 UUID 并一键复制到剪贴板"
entry = "plugin.wasm"

[[triggers]]
keyword = "uuid"
description = "生成随机 UUID"

[[triggers]]
keyword = "demo"
description = "体验 WASM 示例插件"
```

| 字段 | 必需 | 说明 |
| :--- | :--- | :--- |
| `id` | 是 | 全局唯一插件标识（建议使用反向域名或 `author.name` 格式，例如 `alice.json-tools`） |
| `name` | 是 | 显示在设置中心侧边栏与搜索结果中的插件名称 |
| `version` | 是 | SemVer 版本号（如 `0.1.0`） |
| `description` | 否 | 插件简介 |
| `entry` | 否 | WASM 模块相对路径，默认为 `"plugin.wasm"` |
| `triggers` | 否 | 推荐触发词列表（用于设置中心展示与文档提示） |

> 注：宿主同时兼容扁平写法（直接顶层写 `id`、`name`、`version`、`entry`）与上述 `[plugin]` 分节写法。

---

## 3. WASM ABI v1 导出签名规范

所有数据通过线性内存 + UTF-8 JSON 交换。返回字节切片时，统一使用单个 `i64` 打包指针与长度：

```text
packed: i64 = ((out_ptr as u64) << 32) | (out_len as u64)
```

### 必需导出

| 导出名 | 签名 | 说明 |
| :--- | :--- | :--- |
| `memory` | Linear Memory | WASM 线性内存（供宿主读写输入/输出 JSON） |
| `sl_alloc` | `(len: i32) -> i32` | 在线性内存中分配 `len` 字节缓冲区并返回起始偏移 `ptr`，用于宿主写入输入 JSON |
| `sl_search` | `(ptr: i32, len: i32) -> i64` | 接收搜索请求 JSON，返回打包后的结果数组 JSON 指针与长度 |

### 可选导出

| 导出名 | 签名 | 说明 |
| :--- | :--- | :--- |
| `sl_execute` | `(ptr: i32, len: i32) -> i64` | 用户在主面板回车/点击该插件的结果项时调用，返回宿主安全动作 JSON |
| `sl_widgets` | `() -> i64` | 返回轻量状态卡片数组 `Vec<WidgetCard>` JSON，自动挂载渲染到主面板自定义组件区 |

---

## 4. JSON 协议格式

### 4.1 `sl_search` 请求与响应

**输入 JSON（宿主 → 插件）：**
```json
{
  "query": "uuid"
}
```

**输出 JSON（插件 → 宿主，`Vec<WasmSearchItem>`）：**
```json
[
  {
    "id": "uuid.v4",
    "title": "生成随机 UUID",
    "subtitle": "550e8400-e29b-41d4-a716-446655440000",
    "badge": "ID",
    "score": 920,
    "action_id": "copy_uuid",
    "action_payload": "550e8400-e29b-41d4-a716-446655440000"
  }
]
```

- 无匹配时返回 `[]`（或 `packed = 0`）。
- `score` 越高在主面板排序越靠前（默认 `800`，应用精确匹配通常在 `900~1000`）。

### 4.2 `sl_execute` 请求与响应

**输入 JSON（宿主 → 插件）：**
```json
{
  "action_id": "copy_uuid",
  "payload": "550e8400-e29b-41d4-a716-446655440000"
}
```

**输出 JSON（插件 → 宿主，`WasmActionResult`）：**

支持 4 种宿主受控安全动作（`type` 使用 `snake_case`）：

```json
{ "type": "copy_text", "text": "550e8400-e29b-41d4-a716-446655440000" }
```
```json
{ "type": "open_url", "url": "https://example.com" }
```
```json
{ "type": "show_toast", "message": "操作已完成！" }
```
```json
{ "type": "none" }
```

### 4.3 `sl_widgets` 响应（可选）

**输出 JSON（插件 → 宿主，`Vec<WidgetCard>`）：**
```json
[
  {
    "id": "pomodoro-status",
    "title": "番茄钟",
    "subtitle": "专注模式进行中",
    "badge": "24:15",
    "status": "Running",
    "elapsed_secs": 45,
    "kind": { "Custom": { "plugin_id": "demo.pomodoro" } }
  }
]
```

`status` 可选值：`WaitingApproval`、`WaitingInput`、`Error`、`Running`、`Completed`。

---

## 5. 安全沙箱限制

- **无宿主系统调用权限**：纯计算沙箱，不向 WASM 暴露文件系统、网络套接字或进程执行导入函数；所有副作用只能通过 `WasmActionResult` 由宿主白名单安全执行（例如 `open_url` 仅允许 `http://` 与 `https://`）。
- **Fuel 燃料熔断保护**：每次调用（`sl_alloc` / `sl_search` / `sl_execute` / `sl_widgets`）默认限制 **`500,000` 条 WASM 指令**。即使插件出现死循环也会在数毫秒内触发 Fuel 耗尽安全返回，绝不卡死 SuperLauncher。
- **内存与传输边界**：单次跨边界 JSON 载荷上限 `1 MiB`，所有返回指针与长度均经过线性内存越界校验。
- **零空闲占用**：在设置中心关闭插件总开关时，宿主立即释放该插件的 `wasmi` 实例与线性内存。

---

## 6. 使用 Rust 构建并运行示例插件

仓库内已提供可直接编译的独立示例工程：[examples/wasm-demo-plugin/](../examples/wasm-demo-plugin/)。

```powershell
# 1. 安装 WebAssembly 编译目标（仅首次需要）
rustup target add wasm32-unknown-unknown

# 2. 进入示例目录并编译 release .wasm
cd examples/wasm-demo-plugin
cargo build --target wasm32-unknown-unknown --release

# 3. 复制到 SuperLauncher 外部插件目录
$dest = "$env:APPDATA\SuperLauncher\plugins\external\example.uuid-tools"
New-Item -ItemType Directory -Force -Path $dest | Out-Null
Copy-Item plugin.toml "$dest\plugin.toml"
Copy-Item target\wasm32-unknown-unknown\release\wasm_demo_plugin.wasm "$dest\plugin.wasm"
```

随后打开 **SuperLauncher 设置中心 → 外部插件管理 → 重新扫描热加载**，即可在主面板输入 `uuid` 或 `demo` 立即体验！
