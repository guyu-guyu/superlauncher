# SuperLauncher AI Agent Hook 接入指南

SuperLauncher 内置基于 **Windows Named Pipe (`\\.\pipe\superlauncher-agent`)** 的纯事件驱动 AI Agent 状态监控：
- **零网络端口占用**、**零后台轮询 CPU 开销**；
- `superlauncher hook agent ...` 在进入任何 GUI 初始化前直接写入命名管道并退出（`< 10ms`，不弹窗）；
- 主程序未启动时会在 `150ms` 内快速失败返回，绝不阻塞外部 Agent；
- 点击主面板自定义组件区的 Agent 卡片，会自动沿父进程树定位宿主终端 / IDE 顶层窗口并一键恢复聚焦。

---

## 1. CLI 参数说明

```text
superlauncher hook agent [OPTIONS]

  --id <ID>              Agent 会话唯一标识（未传时自动使用 agent-<父PID>）
  --name <NAME>          展示名称（如 "Claude Code"、"Antigravity"、"Codex"）
  --project <PROJECT>    项目 / 仓库名（如 "api-server"）
  --state <STATE>        working | waiting_approval | waiting_input | completed | error
  --summary <TEXT>       当前步骤或审批内容摘要（如 "npm test"）
  --pid <PID>            进程 PID（未传时自动检测父进程 PID，用于进程存活检测与窗口定位）
  --hwnd <HWND>          可选目标窗口 HWND（十进制或 0x 十六进制）
  --title <TITLE>        可选兜底窗口标题关键词（模糊匹配）
  --clear                立即移除该 Agent 状态卡片
  --stdin                从 stdin 读取 JSON（原生兼容 Claude Code Hook 输入格式，CLI 参数可覆盖）
  --pipe <PIPE>          自定义命名管道路径（默认 \\.\pipe\superlauncher-agent）
```

状态优先级排序（自动置顶）：
`waiting_approval`（等待审批，琥珀橙） > `waiting_input`（等待输入，琥珀橙） > `error`（出错，珊瑚红） > `working`（运行中，科技蓝 + 实时耗时） > `completed`（已完成，翡翠绿，5 分钟后或点击后自动清理）。

---

## 2. PowerShell 快速测试 / 通用脚本接入

```powershell
# 1) 上报「运行中」
superlauncher hook agent --id "ag-main" --name "Antigravity" --project "superlauncher" --state working --summary "原型设计" --pid $PID

# 2) 上报「等待审批」（自动置顶 + 琥珀橙高亮）
superlauncher hook agent --id "claude-api" --name "Claude Code" --project "api-server" --state waiting_approval --summary "npm test" --pid $PID

# 3) 更新为「已完成」
superlauncher hook agent --id "claude-api" --state completed --summary "全部测试通过"

# 4) 手动移除卡片
superlauncher hook agent --id "claude-api" --clear
```

---

## 3. Claude Code (`~/.claude/settings.json`) 接入示例

在 `~/.claude/settings.json` 中添加 `hooks` 配置（将 `superlauncher.exe` 替换为实际路径或加入 `PATH`）：

```json
{
  "hooks": {
    "UserPromptSubmit": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "superlauncher hook agent --stdin --state working --summary \"思考与执行中\""
          }
        ]
      }
    ],
    "PermissionRequest": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "superlauncher hook agent --stdin --state waiting_approval"
          }
        ]
      }
    ],
    "Notification": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "superlauncher hook agent --stdin"
          }
        ]
      }
    ],
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "superlauncher hook agent --stdin --state completed --summary \"任务已完成\""
          }
        ]
      }
    ],
    "SessionEnd": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "superlauncher hook agent --stdin --clear"
          }
        ]
      }
    ]
  }
}
```
