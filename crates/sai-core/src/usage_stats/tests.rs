//! 【用量统计】【回归测试】验证真实会话格式、分叉去重、日历边界及金额显示。

use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use chrono::TimeZone;

use super::*;
use crate::kernel::ai::{AssistantMessage, ContentBlock, LlmMessage, WireApi};
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::session::{SessionEntryKind, SessionTree, generate_session_id};

/// 【用量统计】【构造请求】按 provider、model 和费用 cost 构造含缓存、推理分项的真实助手节点。
fn reply(provider: &str, model: &str, cost: f64) -> SessionEntryKind {
    SessionEntryKind::Message {
        message: LlmMessage::Assistant(AssistantMessage {
            content: vec![ContentBlock::Text {
                text: "不可出现在报表中的正文".into(),
            }],
            api: WireApi::OpenAiCompletions,
            provider: provider.into(),
            model: model.into(),
            usage: LlmUsage {
                input: 50,
                output: 30,
                cache_read: 240,
                cache_write: 10,
                thought: 20,
                total_tokens: 330,
                cost_usd: cost,
            },
            stop_reason: Default::default(),
            error_message: None,
            timestamp: 1,
        }),
    }
}

/// 【用量统计】【读取快照】对 root 启动真实后台任务并等待完成，返回已收取结果的加载器。
fn load(root: PathBuf) -> UsageLoader {
    let (tx, rx) = mpsc::channel();
    let mut loader = UsageLoader::default();
    loader.refresh(root, move || tx.send(()).unwrap());
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(loader.poll());
    assert!(!loader.loading());
    assert!(!loader.poll());
    loader
}

/// 【用量统计】【分叉核算】无参数，验证不同工作区共享前缀只计一次，损坏行、检查点和回合累计不影响有效请求。
#[test]
fn usage_stats_fork_and_partial_history() {
    let root = std::env::temp_dir().join(generate_session_id());
    let store = JsonlSessionStore::new(root.clone());
    let mut main = SessionTree::new("/repo/a".into(), None);
    main.append(reply("local", "alpha", 0.125));
    let mut branch = main.fork_from(None, "/repo/b".into()).unwrap();
    main.append(reply("local", "beta", 0.375));
    branch.append(reply("cloud\n", "alpha", 0.0));
    let path = store.create(&main).unwrap();
    store.create(&branch).unwrap();
    // 1. 不完整的尾行与非助手事件均不污染用量
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for kind in ["turn_metrics", "compaction", "micro_compact"] {
        let mut row = serde_json::to_value(&main.entries[1]).unwrap();
        row["id"] = kind.into();
        row["type"] = kind.into();
        writeln!(file, "{row}").unwrap();
    }
    file.write_all(b"{\"partial\":").unwrap();
    drop(file);
    let stats = load(root.clone()).snapshot.unwrap();
    assert_eq!(stats.skipped, 1);
    assert!(!format!("{stats:?}").contains("正文"));
    let report = stats.report(Period::All);
    assert_eq!(report.providers.len(), 2);
    assert_eq!(report.providers[0].provider, "local");
    assert_eq!(report.providers[1].provider, "cloud");
    assert_eq!(report.models.len(), 3);
    assert_eq!(
        report.totals,
        Totals {
            calls: 3,
            input: 150,
            output: 90,
            read: 720,
            write: 30,
            reasoning: 60,
            cost_usd: 0.5,
            priced: 2
        }
    );
    assert_eq!(report.totals.tokens(), 990);
    assert_eq!(report.totals.hit_rate(), "80%");
    assert_eq!(report.totals.cost(), "≈$0.50");
    // 2. 删除原会话后仍能从分叉中的唯一副本恢复已发生的请求
    store.delete(&main.header.id).unwrap();
    let stats = load(root.clone()).snapshot.unwrap();
    assert_eq!(stats.report(Period::All).totals.calls, 2);
    std::fs::remove_dir_all(root).unwrap();
}

/// 【用量统计】【本地日历】无参数，验证跨年、未来记录、桶边界、空时段和全历史聚合。
#[test]
fn usage_stats_periods_include_today_without_future_rows() {
    let today = NaiveDate::from_ymd_opt(2025, 1, 3).unwrap();
    let mut agg = Aggregate::default();
    for age in [-1, 0, 6, 7, 29, 30, 1000] {
        let day = today - chrono::Duration::days(age);
        let time = Local
            .from_local_datetime(&day.and_hms_opt(14, 5, 0).unwrap())
            .earliest()
            .unwrap();
        agg.record(
            time,
            "provider".into(),
            "model".into(),
            Totals {
                calls: 1,
                input: 2,
                ..Default::default()
            },
        );
    }
    let stats = agg.finish(today);
    for (period, expected) in Period::OPTIONS.into_iter().zip([1, 2, 4, 6]) {
        let r = stats.report(period);
        assert_eq!(r.totals.calls, expected);
        assert_eq!(
            r.series.iter().map(|b| b.totals.calls).sum::<u64>(),
            expected
        );
        assert!(r.series.len() <= 30);
    }
    assert_eq!(stats.report(Period::Today).series.len(), 24);
    assert_eq!(stats.report(Period::Today).series[14].totals.input, 2);
    let week = &stats.report(Period::Week).series;
    assert_eq!(week[0].range, "2024-12-28");
    assert_eq!(week[1].totals.tokens(), 0);
    assert_eq!(Period::Today.step(-1), Period::All);
    assert_eq!(Period::All.step(1), Period::Today);
}

/// 【用量统计】【分组合计】无参数，验证纯缓存请求参与排名，推理和协议总量不重复计入，无返回值。
#[test]
fn usage_stats_counts_cache_once_in_totals_and_rankings() {
    let at = Local::now();
    let mut agg = Aggregate::default();
    // 1. 【用量统计】【请求分项】缓存读写与新输入互斥，推理已包含在输出中
    let usage = LlmUsage {
        input: 2000,
        cache_read: 8000,
        cache_write: 500,
        output: 500,
        thought: 75,
        total_tokens: 11_000,
        ..Default::default()
    };
    let expected = usage.context_tokens();
    let mixed = Totals::request(usage).unwrap();
    assert_eq!(mixed.tokens(), expected);
    let cached = Totals::request(LlmUsage {
        cache_read: 20_000,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(cached.tokens(), 20_000);
    assert_eq!(cached.hit_rate(), "100%");
    // 2. 【用量统计】【分组排序】每个周期的两个分组维度和时间序列各自合计后都应等于总量
    agg.record(at, "local".into(), "mixed".into(), mixed);
    agg.record(at, "remote".into(), "cached".into(), cached);
    let stats = agg.finish(at.date_naive());
    for period in Period::OPTIONS {
        let report = stats.report(period);
        assert_eq!(report.totals.calls, 2);
        assert_eq!(report.totals.tokens(), 31_000);
        assert_eq!(report.providers[0].provider, "remote");
        assert_eq!(report.models[0].model, "cached");
        for groups in [&report.providers, &report.models] {
            assert_eq!(
                groups.iter().map(|g| g.totals.tokens()).sum::<u64>(),
                report.totals.tokens()
            );
        }
        assert_eq!(
            report.series.iter().map(|b| b.totals.tokens()).sum::<u64>(),
            report.totals.tokens()
        );
    }
    assert_eq!(
        Totals {
            read: u64::MAX,
            ..mixed
        }
        .tokens(),
        u64::MAX
    );
}

/// 【用量统计】【空数据】无参数，验证新目录、读取失败和未计价的区别。
#[test]
fn usage_stats_empty_and_failure() {
    let missing = std::env::temp_dir().join(generate_session_id());
    let empty = load(missing).snapshot.unwrap();
    assert_eq!(empty.report(Period::All).totals.calls, 0);
    assert!(load(std::env::current_exe().unwrap()).failed);
    assert!(Totals::request(LlmUsage::default()).is_none());
    assert_eq!(Totals::default().hit_rate(), "—");
    assert_eq!(Totals::default().cost(), "—");
    let tiny = Totals {
        read: 1,
        input: 99999,
        cost_usd: 0.0001,
        priced: 1,
        ..Default::default()
    };
    assert_eq!(tiny.hit_rate(), "0.01%");
    assert_eq!(tiny.cost(), "<$0.01");
    assert_eq!(compact(999999), "1M");
    assert_eq!(compact(23210), "23.2K");
    assert_eq!(grouped(12005789), "12,005,789");
}
