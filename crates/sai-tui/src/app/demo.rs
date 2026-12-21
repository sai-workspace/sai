//! 离线 `--demo` 预览模式的示例内容构造（表格、代码块、思考折叠、Diff 与内联图像样例）。

use crate::acp::{SessionSummary, ToolDiff};

use super::App;

impl App {
    /// 载入离线 `--demo` 预览模式的示例会话内容与最近会话列表。
    pub fn load_demo_content(&mut self) {
        self.transcript.session_id = Some("demo-8a9f2c11".into());
        self.transcript.title = Some("无限工作台重启锁屏无锁图标分析".into());
        self.transcript.context_used = 18_400;
        self.transcript.context_window = 1_048_576;
        for used in [2_400, 5_800, 9_600, 14_200, 18_400] {
            self.transcript.record_context_usage(used, 1_048_576);
        }
        self.transcript.total_input = 16_000;
        self.transcript.total_output = 2_400;
        self.transcript.total_cached_read = 11_200;
        self.tier = Some("Google AI Ultra".into());

        let now = chrono::Local::now();
        self.recent_sessions = vec![
            SessionSummary {
                session_id: "demo-8a9f2c11".into(),
                cwd: self.cwd.clone(),
                title: "无限工作台重启锁屏无锁图标分析".into(),
                updated_at: (now - chrono::Duration::minutes(3)).to_rfc3339(),
                backend: String::new(),
                parent_session_id: None,
            },
            SessionSummary {
                session_id: "demo-3c71b402".into(),
                cwd: self.cwd.clone(),
                title: "优化 Windows 多行粘贴与原子芯片删除".into(),
                updated_at: (now - chrono::Duration::hours(2)).to_rfc3339(),
                backend: String::new(),
                parent_session_id: None,
            },
            SessionSummary {
                session_id: "demo-9f02a718".into(),
                cwd: r"D:\Code\Systemui-dev".into(),
                title: "Android SystemUI 锁屏过渡动画排查".into(),
                updated_at: (now - chrono::Duration::days(1)).to_rfc3339(),
                backend: String::new(),
                parent_session_id: Some("demo-8a9f2c11".into()),
            },
        ];

        self.transcript.push_user(
            "请给出无限工作台重启锁屏无锁图标的根因修复方案汇总。".into(),
            Vec::new(),
        );
        self.transcript.update_plan(vec![
            crate::acp::PlanItem {
                content: "定位锁屏过渡动画冷订阅状态流".into(),
                status: "completed".into(),
            },
            crate::acp::PlanItem {
                content: "补齐 OFF -> LOCKSCREEN 终态输出".into(),
                status: "completed".into(),
            },
            crate::acp::PlanItem {
                content: "补充 DeviceEntryIconViewModel 归并条件".into(),
                status: "in_progress".into(),
            },
            crate::acp::PlanItem {
                content: "汇总验证步骤与回归检查项".into(),
                status: "pending".into(),
            },
        ]);
        self.transcript.append_thought(
            "检查 OffToLockscreenTransitionViewModel 与 DeviceEntryIconViewModel：\n\
             1. OffToLockscreenTransitionViewModel 缺少 onFinish = { 1f }，导致冷订阅晚于 FINISHED 时停留在 0f。\n\
             2. DeviceEntryIconViewModel.transitionAlpha 未订阅 isFinishedIn(LOCKSCREEN)。\n\
             汇总成清晰方案并给出验证方式。",
        );
        self.transcript.finish_open_thoughts();
        self.transcript.upsert_tool(
            "call_demo_read".into(),
            Some("read_file".into()),
            Some(r"D:\Code\Systemui-dev\src\com\android\systemui\keyguard\ui\viewmodel\OffToLockscreenTransitionViewModel.kt".into()),
            Some("read".into()),
            Some("completed".into()),
            Some(serde_json::json!({
                "Path": "D:/Code/Systemui-dev/src/com/android/systemui/keyguard/ui/viewmodel/OffToLockscreenTransitionViewModel.kt",
                "StartLine": 44,
                "EndLine": 49
            })),
            Some("44: val lockscreenAlpha: Flow<Float> =\n45:     transitionAnimation.sharedFlow(\n46:         duration = 250.milliseconds,\n47:         onStep = { it },\n48:     )\n".into()),
            Vec::new(),
        );
        self.transcript.upsert_tool(
            "call_demo_cmd".into(),
            Some("run_command".into()),
            Some("cargo test --release && git status -sb".into()),
            Some("execute".into()),
            Some("completed".into()),
            Some(serde_json::json!({ "CommandLine": "cargo test --release && git status -sb" })),
            Some("test result: ok. 17 passed; 0 failed".into()),
            Vec::new(),
        );
        self.transcript.upsert_tool(
            "call_demo_1".into(),
            Some("edit_file".into()),
            Some("OffToLockscreenTransitionViewModel.kt".into()),
            Some("edit".into()),
            Some("completed".into()),
            Some(serde_json::json!({ "Path": "D:/Code/Systemui-dev/src/com/android/systemui/keyguard/ui/viewmodel/OffToLockscreenTransitionViewModel.kt" })),
            None,
            vec![ToolDiff {
                path: r"D:\Code\Systemui-dev\src\com\android\systemui\keyguard\ui\viewmodel\OffToLockscreenTransitionViewModel.kt".into(),
                old_text: "val lockscreenAlpha: Flow<Float> =\n    transitionAnimation.sharedFlow(\n        duration = 250.milliseconds,\n        onStep = { it },\n    )\n".into(),
                new_text: "val lockscreenAlpha: Flow<Float> =\n    transitionAnimation.sharedFlow(\n        duration = 250.milliseconds,\n        onStep = { it },\n        onFinish = { 1f },\n    )\n".into(),
            }],
        );
        let demo_img_id = self.transcript.upsert_tool(
            "call_demo_img".into(),
            Some("read_file".into()),
            Some("demo-state-machine.png".into()),
            Some("read".into()),
            Some("completed".into()),
            None,
            None,
            Vec::new(),
        );
        self.transcript.attach_tool_images(
            demo_img_id,
            vec![crate::acp::ToolImage {
                path: None,
                mime_type: Some("image/png".into()),
                base64_data: Some(crate::term_image::generate_demo_png_base64()),
            }],
        );
        self.transcript.append_assistant(
            "## 修复方案输出\n\n\
             | 字段 | 内容 |\n\
             | --- | --- |\n\
             | **方案属性** | 切中根因方案（Root-Cause Fix）— 从源头补齐 `OFF -> LOCKSCREEN` 终态输出并消除 `DeviceEntryIconViewModel.transitionAlpha` 懒加载冷订阅与 `finishedKeyguardState` 的异步竞态窗口。 |\n\
             | **关键调用链** | `KeyguardViewMediator.handleBootInteractor()` → `KeyguardTransitionBootInteractor.start()` → `OffToLockscreenTransitionViewModel.deviceEntryParentViewAlpha` → `DeviceEntryIconViewBinder.bind()` |\n\
             | **同语义对齐** | 已对齐：[KeyguardRootViewModel.kt:186-219](file:///D:/Code/Systemui-dev/KeyguardRootViewModel.kt)、[KeyguardQuickAffordancesCombinedViewModel.kt:89-111](file:///D:/Code/Systemui-dev/KeyguardQuickAffordancesCombinedViewModel.kt) |\n\
             | **改动点** | 1. [OffToLockscreenTransitionViewModel.kt:45-51](file:///D:/Code/Systemui-dev/OffToLockscreenTransitionViewModel.kt) 补充 `onFinish = { 1f }`；2. [DeviceEntryIconViewModel.kt:95-100](file:///D:/Code/Systemui-dev/DeviceEntryIconViewModel.kt) 在 `merge` 中合入 `isFinishedIn(KeyguardState.LOCKSCREEN)` |\n\
             | **归属与门控** | **LSSI 共性**，所有 LSSI/Malibu 机型通用；共性问题，**不加门控**。 |\n\n\
             ### 关键改动预览\n\n\
             ```kotlin\n\
             // OffToLockscreenTransitionViewModel.kt\n\
             val lockscreenAlpha: Flow<Float> =\n\
             \x20   transitionAnimation.sharedFlow(\n\
             \x20       duration = 250.milliseconds,\n\
             \x20       onStep = { it },\n\
             \x20       onFinish = { 1f }, // 补齐终态，避免冷订阅漏收\n\
             \x20   )\n\
             ```\n\n\
             > 注：点击上方 `◇ 思考` 或 `✓ 读取` 可原地展开细节；输入 `/theme` 可实时切换 6 套配色主题。",
        );
        self.transcript
            .finish_turn("Gemini 4 Neon · High", "end_turn", None);
        // 示例预览默认展开首屏思考/工具卡片并保留可点击的「执行过程 ▾ / ▴ 收起过程」控制条
        self.transcript.expand_all_turn_folds();
    }
}
