//! 【终端入口】【共享配置】提供独立于交互界面的校验与迁移命令。

use crate::cli_args::ConfigCommand;
use crate::kernel::config_store::{load_config_checked, migrate_config};
use anyhow::{Context, Result};

/// 【共享配置】【执行命令】根据 command 检查或迁移当前用户配置，失败时返回文件路径和原因。
pub fn run(command: ConfigCommand) -> Result<()> {
    let path = crate::paths::kernel_models_path().context("无法定位 sai-agent 配置目录")?;
    if matches!(command, ConfigCommand::Migrate) {
        if let Some(backup) = migrate_config(&path)? {
            println!("已拆分旧配置，原文件已备份至 {}", backup.display());
        } else {
            println!("没有需要拆分的旧字段");
        }
    }
    match load_config_checked(&path)? {
        Some(_) => println!("模型、Agent 和 ACP 配置校验通过"),
        None => println!("未找到共享配置，将使用默认设置"),
    }
    Ok(())
}
