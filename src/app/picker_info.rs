//! 信息类模态弹窗（微信控制面板、快捷键与命令帮助）构造逻辑。

use crate::ui::overlay::{PickerItem, PickerKind, PickerState};

use super::App;

impl App {
    /// 打开微信接入控制弹窗（当前会话按需接入、启动默认策略、扫码登录二维码、注销凭证）。
    pub(super) fn open_wechat_picker(&mut self) {
        let state_label = self.wechat.state.label();
        let session_toggle_label = if self.wechat.enabled {
            "当前会话断开微信守护"
        } else {
            "当前会话接入微信守护（异步连接或拉起）"
        };
        let default_toggle_label = if self.wechat.persisted_enabled {
            "启动默认自动接入：已开启（点击改为按需手动）"
        } else {
            "启动默认自动接入：已关闭（点击改为启动自动接入）"
        };
        let items = vec![
            PickerItem::simple(
                "session_toggle",
                session_toggle_label,
                format!("当前状态：{state_label}（未接入的会话不参与微信路由）"),
                self.wechat.enabled,
            ),
            PickerItem::simple(
                "default_toggle",
                default_toggle_label,
                "配置新启动 sai 是否自动接入；也可通过 --wechat / --no-wechat 按次覆盖",
                self.wechat.persisted_enabled,
            ),
            PickerItem::simple(
                "login",
                "扫码登录 / 刷新微信二维码",
                "在终端弹窗渲染二维码接入微信；微信端支持 /help、/model、/new、/ws、/resume、/ls、/use",
                false,
            ),
            PickerItem::simple(
                "logout",
                "退出登录并清除微信凭证",
                "断开当前会话并删除本地 account.json / context.json",
                false,
            ),
        ];
        self.picker = Some(PickerState::new(
            PickerKind::Wechat,
            format!("微信接入 (/wechat) · {state_label}"),
            items,
            0,
        ));
    }

    /// 打开快捷键与斜杠命令帮助弹窗。
    pub(super) fn open_help_picker(&mut self) {
        let rows = [
            ("/connect [URL] [Key]", "接入模型供应商：自动拉取模型、上下文、思考变体并热重载"),
            ("/acp [后端|命令]", "实时切换主后端（默认 builtin 内置内核 / agy / codex / claude 等）"),
            ("/goal [目标|--budget]", "长程自主目标模式：空闲自动续跑、预算熔断、edit/pause/resume/clear"),
            ("Enter / Shift+Enter", "发送消息 / 输入换行（亦支持 Ctrl+J、Alt+Enter）"),
            ("Ctrl+S / ↑(空输入框)", "运行中立即并发插话发送（或发出队首） / 撤回排队消息到输入框"),
            ("/queue [queue|steer]", "切换生成期消息策略（排队等待 / 即时插话）或管理待发队列"),
            ("Ctrl+A / Ctrl+E", "光标移至输入框最开头 / 最末尾（Home/End 移至当前行首尾）"),
            ("Ctrl+G (Alt+G)", "用 $EDITOR / notepad.exe 打开输入框正文，保存退出后替换"),
            ("Ctrl+V / Alt+V / 拖拽", "粘贴截图/图片或大段文本（自动折叠为原子块，退格一键删除）"),
            ("/image [路径]", "手动粘贴剪贴板图片或附加指定本地图片"),
            ("Shift + Tab / /yolo", "循环切换执行模式 (default / accept-edits / yolo / plan) 或一键开关 YOLO"),
            ("Ctrl + B", "显示 / 隐藏右侧边栏"),
            ("Ctrl + T / /todos", "展开 / 收起待办 Todos（/todos [compact|expand] 默认单行）"),
            ("/thought [compact|preview]", "配置思考展示形态：单行收起 / 末尾 3 行预览 / 展开全部"),
            ("Ctrl + O", "展开 / 折叠全部思考过程与长 Diff / 工具详情"),
            ("PgUp / PgDn / 滚轮", "滚动对话内容；End 回到底部恢复跟随"),
            ("Esc", "中断当前生成 / 关闭浮层 / 清空输入框"),
            ("/model · /effort · /mode", "切换模型（自动联动思考等级；内置内核同步配置上下文窗口）"),
            ("/context [300k|400k|max]", "配置当前模型上下文窗口甜点上限（内置内核，支持自定义与最大）"),
            ("/resume · /new", "按当前目录/全部与最近时间搜索恢复会话（Tab 切换范围）"),
            ("/theme · /bg", "14 套内置配色 + 自定义 JSON (/theme export|reload|dir) / 透明背景"),
            ("/tools [zh|en|toggle]", "切换工具描述风格：中文标签 / 语义英文 (Ran · Read · Edited · Explored)"),
            ("/wechat [on|off|login]", "微信扫码接入、开关异步守护与状态查询（发图暂存，/end 提交）"),
            ("/copy [n|all] · /mouse", "复制回答原文 / 开关鼠标捕获；直接左键拖选松手自动复制"),
            ("鼠标拖拽 / 点击", "左键拖选正文或侧边栏松手即复制（不串栏）；点击展开或开链接"),
        ];
        let items = rows
            .iter()
            .map(|(k, v)| PickerItem::simple(*k, format!("{k:<24}"), *v, false))
            .collect();
        self.picker = Some(PickerState::new(
            PickerKind::Help,
            "sai 快捷键与命令帮助",
            items,
            0,
        ));
    }
}
