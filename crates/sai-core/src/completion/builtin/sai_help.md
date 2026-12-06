---
name: sai-help
description: "Built-in sai Agent guide: explains sai's architecture, config files, built-in vs deferred tools, Code Mode, Jev System One routing/audit, thread goals, CLI subcommands (sai worker / sai wechat), and TUI/WeChat slash commands. Load whenever the user asks how to use, configure, or troubleshoot sai, or when you need to operate sai's own features."
---

# sai 内置 Agent 帮助手册（sai-help）

本技能是 `sai` 内置技能（`source: sai-builtin`，只读内嵌于二进制中，与工作区或用户目录下的外部 `SKILL.md` 相互独立）。当用户询问如何使用、配置、排查 `sai`，或你需要调用 `sai` 自身能力（Worker 编排、微信通道、长程目标、工具模式、Jev 路由/审计、配置诊断）时，请按本指南操作，并优先以当前机器真实配置与命令输出为准。

## 1. 运行形态与配置目录

- **双形态宿主**：默认运行进程内 Rust 多协议内核（`anthropic` / `openai-responses` / `openai-completions` / `google`），也可通过 `--acp <alias|cmd>` 或 `/acp` 接入外部 ACP v1 后端（`agy` / `codex` / `claude` / `gemini` / `opencode`）。
- **配置与缓存目录**（与外部 Agent 目录完全隔离）：
  - Unix 配置目录：`$XDG_CONFIG_HOME/sai-agent/`（默认 `~/.config/sai-agent/`）
  - Unix 缓存目录：`$XDG_CACHE_HOME/sai-agent/`（默认 `~/.cache/sai-agent/`）
  - Windows 配置/缓存目录：`%APPDATA%\sai-agent\` 与 `%LOCALAPPDATA%\sai-agent\`
- **关键配置文件**：
  - `models.json`：模型供应商、默认模型、上下文甜点上限（`context_limits`）、单指令文件路径（`instruction_file`）、`jev` 路由/审计配置与 `tools` 暴露策略（含 `mode`）。
  - `prefs.json`：主题、背景透明、侧边栏、队列策略、思考/Todo 折叠偏好与微信默认开关。
  - `worker-roles.json`：自定义 Worker 角色模板。
  - `wechat/`：微信 iLink 登录凭证、Broker 端点与状态文件。
  - `sessions/` 与 `memories/`：内置内核树状 JSONL 会话持久化与跨会话长期记忆存储。

## 2. 工具体系与执行模式

### 核心直通工具
- 文件与代码检索：`read`、`write`、`edit`、`apply_patch`（多文件原子补丁）、`grep`、`find`、`ls`
- 命令与异步任务：`bash`、`manage_task`（长耗时或常驻服务必须通过 `bash` 的 `background` / `is_daemon` / `wait_seconds` 启动并用 `manage_task` 管理，禁止手写 `sleep` 轮询）
- 规划与协作：`update_plan`、`ask_user`
- 长程线程目标：`get_goal`、`create_goal`、`update_goal`（默认隐藏以节省前缀 Token；用户通过 `/goal` 启用 Goal 时自动注入直连，开启 Jev 语义路由时自动作为延迟工具交由 Jev 按需暴露）
- 无损历史召回：`history_search`、`history_read`（未发生压缩前不暴露以节省前缀 Token；首轮压缩或微压缩完成后自动注入，支持按 `[L#]` 行精准回查）

### 延迟工具与发现机制
- 延迟工具包括：`memory_list`、`memory_read`、`memory_write`（含 `action: "write" | "append" | "delete"`）、`memory_search`、`skills_list`、`skills_read`、`reload_config`、`clock_now`、`get_context_remaining`。
- 通过 `tool_search`（离线中英文 BM25）或 `request_capability`（Jev 语义评估，离线自动降级 BM25）解锁延迟工具，然后通过 `invoke_tool({ "tool_name": "...", "arguments": {...} })` 调用，或在 Code Mode 的 `exec` 中直接 `await tools.<name>(args)`。

### 修改配置后的无重启热重载（`reload_config`）
- 修改 `models.json`、`prefs.json`、`worker-roles.json`、自定义主题或指令文件后，先解锁并调用 `reload_config`（支持可选参数 `validate_only` 仅做语法校验、`target_model` 切换模型、`switch_to_default_model` 切到新默认模型）。
- 若配置文件存在 JSON 语法或字段错误，`reload_config` 会直接报错并保护现有运行态不被破坏；校验通过后会原子刷新模型凭据/上下文上限、Jev 路由与审计配置、`tools.mode` 工具路由、单指令文件以及 TUI 主题/偏好/补全缓存，无需重启 `sai`。

### 三种工具暴露模式（`/codemode` 与 `models.json -> tools.mode`）
- `direct`（默认）：常规直通工具 + `tool_search` / `invoke_tool` 延迟网关。
- `code_mode`（`/codemode on`）：额外暴露常驻 QuickJS 沙盒 `exec` / `wait`，适合多步流水线、循环、`Promise.all` 并发与大输出脚本过滤，支持 `store(k, v)` / `load(k)` 跨 Cell 持久化状态。
- `code_mode_only`（`/codemode only`）：折叠常规直通工具，统一经 `exec` / `wait` 内置 `tools.*` 编排执行。

## 3. 内置技能与外部技能的区分及单独配置（`models.json -> skills`）

- **`sai` 内置技能**（`<sai_builtin_skills>` / `source: "sai-builtin"` / `builtin://sai/<name>/SKILL.md`）：随 `sai` 发布，不会被外部目录同名技能覆盖，用于提供 `sai` 自身领域知识与操作规范。
- **外部技能**（`<available_skills>` / `source: "workspace"` 或 `"user"`）：扫描自工作区与主目录下的 `.agents/skills`、`.claude/skills`、`.gemini/skills`。
- 读取任意未隐藏的内置技能可使用 `skills_read({ "name": "sai-help" })`，也可直接调用 `read({ "path": "builtin://sai/sai-help/SKILL.md" })`。
- **像 `tools` 一样单独配置每个技能的 4 态暴露面**（在 `models.json` 的 `skills` 字段中配置，改完后调用 `reload_config` 即刻生效；所有扫描发现但未显式配置的技能默认一律走 `index`，即同时暴露名称与描述）：
  - `index`（别名 `direct`/`summary`/`metadata`）：最高暴露档（默认态），在系统提示词暴露 `name + description + location`，按需用 `skills_read` / `read` 读取全文。
  - `name_only`（别名 `name-only`/`name`）：在系统提示词仅暴露 `<name>`（极省 Token；开启 Jev 时可按语义补推简介，或按名调用 `skills_read`）。
  - `jev_route`（别名 `jev-route`/`jev`/`deferred`）：不写入静态系统提示词，交由 Jev `<jev-preselect>`、`request_capability`、`tool_search` 或 `skills_list` 按需发现。
  - `hidden`（别名 `disabled`/`deny`/`off`）：完全隐藏禁用（不进提示词、不进 Jev 路由，且禁止 `skills_list`/`skills_read`/`read(builtin://)` 访问）。
- 支持字段（优先级：`denySkills` > `allowSkills` > `overrides` > `forceIndex`/`forceNameOnly`/`forceJevRoute` > `builtinDefault`/`externalDefault`）：
  - `builtinDefault` / `externalDefault`：分别控制 `sai` 内置技能与外部技能默认暴露态。
  - `allowSkills` / `denySkills`：技能白名单与黑名单。
  - `forceIndex` / `forceNameOnly` / `forceJevRoute`：按模式批量指定技能名。
  - `overrides`：单技能映射表，例如 `{ "sai-help": "index", "my-heavy-skill": "jev_route", "small-ref": "name_only" }`。

## 4. Jev System One 语义路由与权限审计

- `/jev`（无参打开全屏离屏 Jev 交互配置面板，支持实时编辑端点、密钥、模型、路由/审计开关、阈值、超时与审核策略并持久化至 `models.json`）；带参 `/jev status`、`/jev routing on|off`、`/jev audit on|off` 直接执行并落盘。
- 权限审计遵循 fail-closed 原则：超时、弃权或异常时自动降级人工确认，在 TUI 权限抽屉标明归因，并在微信渠道启用时自动附带超时/降级标签推送至微信远程审批。

## 5. Worker 编排与 Agent 可调用能力

- **内置内核优先使用原生 `worker` 工具**（延迟工具，经 `tool_search("worker")` + `invoke_tool` 或 Code Mode `tools.worker(...)` 直接调用，无需经过 `bash` 拼接 CLI，且支持 `PLAN` 模式下安全派发只读 `researcher`/`reviewer` Worker）：
  - `worker({ "action": "backends" })`：探测可用后端（`builtin`/`codex`/`claude`/`agy`）、并发配额与角色预设
  - `worker({ "action": "spawn", "acp": "builtin|codex|claude|agy", "role": "researcher|coder|reviewer|qa", "name": "...", "group": "...", "worktree": true, "readonly": true, "wait": true, "prompt": "..." })`
  - `worker({ "action": "send", "target": "w-1", "prompt": "...", "wait": true })` / `worker({ "action": "wait", "group": "..." })`
  - `worker({ "action": "list" })` / `worker({ "action": "status", "target": "w-1" })` / `worker({ "action": "merge", "target": "w-1" })` / `worker({ "action": "cancel", "target": "w-1" })` / `worker({ "action": "close", "target": "w-1" })`

- **外部 ACP 后端与终端 `bash` 子命令**：
  - `sai worker backends` / `sai worker spawn ...` / `sai worker attach ...` / `sai worker detach ...` / `sai worker send|wait|list|status|merge|cancel|close`
  - `sai wechat status` / `sai wechat send-file <路径>` / `sai wechat send-text "消息正文"`

## 6. 常用斜杠命令速查

- **TUI 本地命令**：`/connect`（接入供应商）、`/acp`（切换后端）、`/worker`（会话与 Worker 双向转换 `/worker attach|detach|list`）、`/system-prompt`（全屏离屏阅读器查看当前载入的系统提示词与工具定义）、`/tree`（无参打开全屏交互式会话分支树视图支持浏览/筛选/搜索/回车跳转分支/分叉，带节点 ID 或 `root` 直达跳转并回放新分支）、`/skills`（无参打开离屏 Skills 交互管理视图，带参支持 `list|show|set|reset|default|reload`）、`/memory`（无参打开离屏 Memory 交互管理视图，带参支持 `list|show|search|add|append|delete|dir`）、`/model`、`/effort`、`/context`、`/mode`、`/yolo`、`/plan`、`/queue`、`/resume`、`/new`、`/clear`、`/image`、`/theme`、`/tools`、`/thought`、`/todos`、`/wechat`、`/sidebar`、`/copy`、`/mouse`、`/help`、`/quit`。
- **内置内核命令**：`/goal [目标 [--budget 500k]|edit|pause|resume|clear]`、`/compact`、`/tree`、`/fork`、`/session`、`/tools`、`/jev`、`/codemode`、`/skills`、`/memory`。
- **微信端移动端只读与控制命令**：`/now`（一屏概览）、`/status`、`/todo`、`/tail [n]`（末尾动态）、`/diff [序号|文件名]`、`/bg`（后台与 Worker）、`/pending`（重发待审批/提问卡）、`/last [n]`、`/goal`（无参看状态，带参透传控制）、`/new`、`/ws`、`/resume`、`/model`、`/effort`、`/mode`、`/queue`、`/stop`、`/cancel`。

## 7. 排障与协作建议

- 诊断配置或连接问题时，优先读取实际配置文件（`models.json`、`prefs.json`）或执行 `sai wechat status` / `sai worker list`，不要凭空假设默认值；修改完配置后务必调用 `reload_config` 校验并热重载使其立即生效。
- 当处于 `PLAN` 模式（由最新 `<runtime-context>` 下发）时严禁修改文件或执行变更命令；当存在活跃长程目标（`get_goal`）时应持续推进至全部验收条件完成，不擅自缩减范围。
