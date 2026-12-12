# sai

`sai` 是由 Rust 构建的多协议 AI Agent 工作台，集成了**进程内多协议 Agent 内核（`sai-core`）**、**终端客户端（`sai-tui`）**、**远程移动与 Web 控制面守护进程（`sai-server`）** 以及 **Web 工作台（`apps/web`）**。

默认以内置内核启动（通过 `/connect` 接入模型供应商），同时兼容标准 **ACP v1（Agent Client Protocol）**，可随时切换或并发编排 `agy`、`codex`、`claude`、`gemini`、`opencode` 等外部后端，并与 Winc（SAI Edition）桌面端及 `sai-mobile` 移动端共享配置与会话能力。

---

## 目录

- [核心能力](#核心能力)
- [仓库结构](#仓库结构)
- [安装与构建](#安装与构建)
- [快速开始](#快速开始)
- [CLI 参数与子命令](#cli-参数与子命令)
- [TUI 快捷键与常用斜杠命令](#tui-快捷键与常用斜杠命令)
- [多 ACP 异构 Worker 编排](#多-acp-异构-worker-编排)
- [Personal Bot、收件箱与远程网关](#personal-bot收件箱与远程网关)
- [微信双向桥接](#微信双向桥接)
- [主题系统](#主题系统)
- [配置与缓存路径](#配置与缓存路径)
- [更新日志与开源许可](#更新日志与开源许可)

---

## 核心能力

| 能力域 | 说明 |
| --- | --- |
| **内置多协议 Agent 内核** | 原生支持 Anthropic Messages、OpenAI Responses / Chat Completions、Google Generative AI 以及 DeepSeek、OpenRouter 等兼容端点；支持多会话并行、树状会话分支（`/tree`）、跨会话记忆（`/memory`）、技能系统（`/skills`）、持久 QuickJS Code Mode 沙箱（`/codemode`）、Jev System One 路由与审计（`/jev`）、长程自主目标（`/goal`）及零污染旁路追问（`/btw`）。 |
| **ACP v1 与异构 Worker 编排** | 一键在 `builtin` 与 `agy` / `codex` / `claude` / `gemini` / `opencode` 或自定义 ACP Server 间切换；提供 `sai worker` 子命令池，支持角色预设、分组合批 Fan-in 等待、Git Worktree 隔离与合并、权限/路径/超时护栏以及侧栏实时观测。 |
| **Personal Bot 与无人值守** | 采用 Bot-as-a-Folder 持久化形态，支持独立 `SOUL` / `MEMORY`、一键回滚记忆、0600 隔离密钥保险库、全局 `Needs You` 异步审批收件箱（`sai inbox`）与 `Up Next` 自动化巡检队列（`sai schedule`）。 |
| **远程网关、Web 工作台与移动端** | `sai serve`（别名 `sai daemon`）提供局域网与 `cloudflared` 隧道接入、5 分钟一次性 `#pair` 二维码配对、可恢复 WebSocket 事件流、免 FCM 值守推送队列，并内嵌桌面 Web 工作台（`/`）与免装移动端 H5（`/m/`）。 |
| **微信双向桥接** | 多实例共享微信桥接守护进程，支持扫码登录、多实例定向路由、权限与提问卡远程审批、纯文本控制指令以及图文/视频/文件双向传输。 |
| **高颜值低延迟 TUI 渲染** | 支持自适应表格、Mermaid 图表、LaTeX 公式（RaTeX）、SVG 与内联图片预览（Kitty / iTerm2 / Sixel / 半块字符回退）、词级 Diff、双语界面（`/lang`）与 14 套内置配色主题。 |

---

## 仓库结构

| 路径 | 职责 | 许可证 |
| --- | --- | --- |
| `crates/sai-core` | 无头多协议 Agent 内核、ACP v1 客户端、QuickJS Code Mode 沙箱、Jev 路由、Worker 运行时、Personal Bot 与树状会话存储 | `GPL-3.0-or-later OR AGPL-3.0-or-later` |
| `crates/sai-server` | 可嵌入/独立运行的远程移动与 Web 网关、配对鉴权、可恢复 WebSocket、`cloudflared` 隧道、免 FCM 值守推送与 Bot 守护进程 | `GPL-3.0-or-later OR AGPL-3.0-or-later` |
| `crates/sai-tui` | `sai` 可执行程序入口与高颜值轻量终端前端（Ratatui + Crossterm），内置微信桥接与 CLI 子命令 | `AGPL-3.0-or-later` |
| `apps/web` | `sai-web` 前端工作台（React 19 + Vite + Tailwind CSS v4），提供 Bot 聊天、收件箱与计划队列界面 | — |

---

## 安装与构建

### 下载预编译包

从 GitHub Releases 下载对应平台压缩包及 `.sha256` 校验文件：

- Windows：`sai-windows-x86_64.zip`
- Linux：`sai-linux-x86_64.tar.gz`、`sai-linux-aarch64.tar.gz`
- macOS：`sai-macos-arm64.tar.gz`、`sai-macos-x86_64.tar.gz`

### 从源码构建

需要 Rust Stable（Edition 2024）：

```bash
# 安装 sai 命令行与 TUI
cargo install --path crates/sai-tui

# 或在仓库内直接编译发布版
cargo build --release
```

#### 重新打包内嵌 Web 与 `/m/` H5 资源（可选）

`crates/sai-server/assets/sites.tar.gz` 内嵌了 `apps/web` 与同级目录 `../sai-mobile` 的 `/m/` H5 产物。修改前端后需先确保 `../sai-mobile` 存在并已安装依赖，然后执行：

```bash
node crates/sai-server/scripts/pack-web.mjs
```

#### 本地验证

```bash
cargo clippy -p sai-core --all-features --all-targets -- -D warnings
cargo test -p sai-core --no-default-features
cargo test --workspace
```

---

## 快速开始

```bash
# 默认以内置多协议内核启动 TUI（进入后执行 /connect 配置模型供应商）
sai

# 指定供应商、模型或执行模式启动内置内核
sai --provider anthropic --model claude-sonnet-4-6
sai --plan
sai --yolo

# 启动时直接接入外部 ACP v1 后端（支持别名或完整命令）
sai --acp agy
sai --acp codex
sai --acp "agy acp --sandbox"

# 恢复历史会话或指定工作目录
sai --cwd /path/to/workspace --resume <session-id>

# 启动常驻远程网关 + Personal Bot 守护进程（终端展示配对二维码）
sai serve

# 在另一终端附着到本机运行中的 sai serve 或 Winc 内嵌网关
sai --attach

# 离线预览富媒体排版效果（不启动后端）
sai --demo
```

---

## CLI 参数与子命令

### 主程序参数

| 参数 | 说明 |
| --- | --- |
| `--acp <SPEC>` / `--cmd <CMD>` | 接入外部 ACP v1 后端别名（`agy` / `codex` / `claude` / `gemini` / `opencode`）或完整启动命令 |
| `--builtin` | 显式强制使用进程内内置 Agent 内核 |
| `--provider <ID>` / `--model <SPEC>` | 覆盖内置内核默认供应商或模型（支持 `provider/model` 与 `provider/model:thinking`） |
| `--mode <MODE>` / `--yolo` / `--plan` | 设置初始执行模式：`default`、`accept-edits`、`yolo`、`plan` |
| `--bot <ID>` / `--local` | 绑定指定 Personal Bot（默认自动 Attach 至守护进程；`--local` 改为本地独立运行） |
| `--instruction-file <PATH>` | 显式注入单个系统指令文件（默认不自动读取任何 `AGENT.md` / `CLAUDE.md`） |
| `--cwd <DIR>` / `-r, --resume <ID>` | 指定工作目录或直接恢复指定会话 |
| `--theme <ID>` / `--transparent` / `--no-sidebar` | 指定配色主题、透明背景或隐藏右侧边栏 |
| `--lang <zh\|en>` | 统一设置界面语言与工具语义标签风格 |
| `--wechat` / `--no-wechat` | 强制启用或禁用本次会话的微信守护接入 |
| `--attach` | 附着到本机运行中的 `sai serve` 守护进程或 Winc 内嵌远程网关 |
| `--demo` | 离线排版渲染演示模式 |

### 顶层子命令

| 子命令 | 用途 |
| --- | --- |
| `sai serve`（别名 `sai daemon`） | 启动远程移动/Web 网关与 Personal Bot 守护进程（支持 `--port`、`--loopback-only`、`--no-tunnel`、`--tunnel-token`、`--public-url`、`--cloudflared`、`--no-auto-download`、`--h5-dir`、`--cwd`、`--backend`） |
| `sai bot <action>` | Personal Bot 管理：`list` / `start` / `stop` / `status` / `chat` / `report` / `create` / `show` / `enable` / `disable` / `mode` / `import` / `undo-memory` / `secret-set` / `secret-list` / `delete` |
| `sai inbox [action]` | 全局 `Needs You` 收件箱处理：`list` / `approve` / `deny` / `answer` / `accept` / `dismiss` |
| `sai schedule [--due-only]` | 查看全机 `Up Next` 自动化与巡检计划队列 |
| `sai worker <action>` | 多 ACP 异构 Worker 编排：`spawn` / `send` / `wait` / `backends` / `merge` / `list` / `status` / `cancel` / `close` |
| `sai wechat <action>` | 微信桥接管理：`login` / `send-text` / `send-file` / `status` |
| `sai config <check\|migrate>` | 校验共享配置，或将旧版单文件 `models.json` 备份并拆分为独立配置 |

---

## TUI 快捷键与常用斜杠命令

### 常用快捷键

| 按键 | 功能 |
| --- | --- |
| `Enter` / `Shift+Enter` | 发送消息 / 换行（亦支持 `Ctrl+J`、`Alt+Enter`） |
| `Ctrl+S` / `↑`（空输入框） | 生成中即时并发插话（或发送队首）/ 撤回排队消息 |
| `Shift+Tab` | 循环切换执行模式（`default` / `accept-edits` / `yolo` / `plan`） |
| `Ctrl+B` / `Ctrl+T` / `Ctrl+O` | 显隐右侧边栏 / 展开收起待办 / 折叠展开思考与长 Diff |
| `Ctrl+G` / `Ctrl+H` | 调用 `$EDITOR` 编辑输入正文 / 搜索当前会话输入历史 |
| `Ctrl+V` / 拖拽 | 粘贴剪贴板截图、图片或大段文本（原子块可一键退格删除） |
| `Esc` / `Ctrl+C` | 中断生成、关闭浮层或清空输入 / 双击退出 |

### 常用斜杠命令

- **模型与后端**：`/connect`、`/acp`、`/acp-config`、`/model`、`/effort`、`/context`、`/usage`（别名 `/quota`）
- **内核增强与会话**：`/tree`、`/btw`、`/goal`、`/skills`、`/memory`、`/jev`、`/codemode`、`/system-prompt`、`/prompt-config`、`/title`、`/rename`、`/resume`、`/new`
- **Bot 与协作**：`/bots`、`/inbox`、`/schedule`、`/worker`、`/perm`（`/mode`）、`/yolo`、`/plan`、`/queue`
- **外观与外设**：`/theme`、`/lang`、`/bg`、`/thought`、`/todos`、`/image`、`/copy`、`/mouse`、`/wechat`、`/status`、`/help`

---

## 多 ACP 异构 Worker 编排

运行中的主 Agent 或终端用户可通过 `sai worker` 派生并管理多个隔离的 ACP Worker：

```bash
# 派生外部 ACP Worker（使用角色预设、目录白名单与独立 Git Worktree 隔离）
sai worker spawn \
  --name fix-auth \
  --acp codex \
  --role coder \
  --group sprint-1 \
  --worktree \
  --scope ./src/auth \
  --timeout 180 \
  --prompt "修复令牌刷新竞态并补充单元测试"

# 聚合等待整组 Worker 完成并合并 Worktree 改动
sai worker wait --group sprint-1 --json
sai worker merge fix-auth

# 查看后端能力、状态、续发指令或清理
sai worker backends --json
sai worker send fix-auth --wait "补充边界条件测试"
sai worker list --json
sai worker close --all
```

---

## Personal Bot、收件箱与远程网关

```bash
# 创建并启动常驻 Bot
sai bot create dev-ops --name "值守助手" --desc "日常巡检与代码维护"
sai bot start dev-ops
sai bot chat dev-ops

# 查看并处理跨终端挂起的 Needs You 审批或提问
sai inbox list --cards
sai inbox approve <id> --scope session

# 启动远程网关（局域网 + cloudflared 隧道），供 Web 工作台与 sai-mobile 扫码配对
sai serve --port 4789
# 若仅在局域网或本机使用，可关闭隧道：
sai serve --no-tunnel
```

---

## 微信双向桥接

```bash
# 1. 终端扫码登录（或在 TUI 内执行 /wechat login）
sai wechat login

# 2. 启动 TUI 并接入微信共享守护（或由 sai serve 自动托管）
sai --wechat

# 3. 命令行主动发送文本或文件（单文件上限 100MB）
sai wechat send-text "构建已完成"
sai wechat send-file ./report.pdf --caption "分析报告"
sai wechat status
```

微信端支持多实例定向路由（`/ls`、`/use <N>`、`#N <内容>`）、多图暂存（`/end`、`/cancel`）、权限/提问卡远程审批以及中英文会话控制指令。

---

## 主题系统

内置 **14 套配色主题**（输入 `/theme` 可实时预览并持久化，支持自定义 JSON 主题热加载 `/theme reload`）：

- **深色（10 套）**：`miyu-lavender`（默认）、`miyu-night`、`catppuccin-mocha`、`rose-pine`、`kanagawa-wave`、`nord`、`everforest-dark`、`gruvbox-dark`、`dracula`、`miyu-forest`
- **浅色（3 套）**：`catppuccin-latte`、`miyu-day`、`miyu-paper`
- **透明（1 套）**：`terminal`（继承宿主终端背景）

---

## 配置与缓存路径

所有配置与状态与 Winc 桌面端共享，遵循 Unix XDG 规范（`$XDG_CONFIG_HOME/sai-agent` / `$XDG_CACHE_HOME/sai-agent`）与 Windows `%APPDATA%\sai-agent` / `%LOCALAPPDATA%\sai-agent`，并保留对旧版 `agy-tui` / `litemiyu-acp` 路径的只读兼容迁移：

| 路径 | 用途 |
| --- | --- |
| `<config>/models.json`、`agent.json`、`acp.json` | 供应商与模型、Agent 行为策略、ACP 后端配置（可用 `sai config check` 校验） |
| `<config>/prefs.json`、`themes/`、`worker-roles.json` | TUI 偏好、自定义主题与 Worker 角色模板 |
| `<config>/sessions/`、`memories/` | 树状 JSONL 会话与跨会话持久化记忆 |
| `<config>/bots/`、`inbox.json`、`secrets.vault.json` | Personal Bot 目录、全局收件箱与隔离密钥保险库（Unix `0600`） |
| `<config>/remote/`、`wechat/` | 远程网关已配对设备与微信登录状态 |
| `<cache>/bin/`、`h5/`、`rendered/`、`worker-worktrees/` | `cloudflared` 缓存、`/m/` H5 覆盖目录、富媒体渲染与 Worktree 隔离目录 |

---

## 更新日志与开源许可

- 详细版本变更见 [CHANGELOG.md](CHANGELOG.md)。
- `crates/sai-tui`（`sai` 终端主程序）：[AGPL-3.0-or-later](./LICENSE)
- `crates/sai-core`、`crates/sai-server`：双重许可 `GPL-3.0-or-later OR AGPL-3.0-or-later`
