//! 【Shell】【Windows Terminal】读取默认配置，保留交互式启动参数。

use std::path::Path;

use serde_json::Value;

use super::ShellSpec;

/// 【Shell】【读取配置】在 local 下按正式版、预览版、Canary 和非商店版查找默认配置。
pub(super) fn read_default(local: &Path) -> Option<ShellSpec> {
    [
        "Packages/Microsoft.WindowsTerminal_8wekyb3d8bbwe/LocalState",
        "Packages/Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe/LocalState",
        "Packages/Microsoft.WindowsTerminalCanary_8wekyb3d8bbwe/LocalState",
        "Microsoft/Windows Terminal",
    ]
    .into_iter()
    .find_map(|dir| {
        let raw = std::fs::read_to_string(local.join(dir).join("settings.json")).ok()?;
        parse_default(&raw)
    })
}

/// 【Shell】【匹配配置】将 id 规范化，兼容 GUID 大小写和可选花括号。
fn normalize(id: &str) -> String {
    id.trim().trim_matches(['{', '}']).to_ascii_lowercase()
}

/// 【Shell】【解析默认配置】从 raw 按 GUID 或名称查找配置，缺失命令行时识别内置和动态配置。
fn parse_default(raw: &str) -> Option<ShellSpec> {
    let raw = raw.trim_start_matches('\u{feff}');
    let settings: Value = serde_json::from_str(raw)
        .or_else(|_| json5::from_str(raw))
        .ok()?;
    let id = normalize(settings["defaultProfile"].as_str()?);
    if id.is_empty() {
        return None;
    }
    let profiles = &settings["profiles"];
    let list = profiles["list"].as_array().or_else(|| profiles.as_array());
    let field = |p: &Value, key: &str| normalize(p[key].as_str().unwrap_or_default());
    let profile = list
        .and_then(|items| {
            items
                .iter()
                .find(|p| field(p, "guid") == id)
                .or_else(|| items.iter().find(|p| field(p, "name") == id))
        })
        .unwrap_or(&Value::Null);
    if profile["hidden"] == true {
        return None;
    }
    // 1. 【Shell】【配置覆盖】用户编辑过的命令行优先于内置 GUID 和动态来源
    if let Some(line) = profile["commandline"]
        .as_str()
        .or_else(|| profiles["defaults"]["commandline"].as_str())
    {
        return parse_command(line);
    }
    // 2. 【Shell】【动态配置】Windows Terminal 常常只保存来源和名称，不写入可执行程序
    let name = profile["name"].as_str().unwrap_or(&id).trim();
    let guid = profile["guid"]
        .as_str()
        .map(normalize)
        .unwrap_or_else(|| id.clone());
    match field(profile, "source").as_str() {
        "windows.terminal.powershellcore" => return Some(ShellSpec::new("pwsh.exe")),
        "windows.terminal.wsl" if !name.is_empty() => {
            let mut shell = ShellSpec::new("wsl.exe");
            shell.args = vec!["-d".into(), name.into()];
            return Some(shell);
        }
        "git" | "windows.terminal.gitbash" => return Some(ShellSpec::new("git-bash")),
        _ => {}
    }
    let program = match guid.as_str() {
        "574e775e-4f2a-5b96-ac1e-a2962a402336" => "pwsh.exe",
        "61c54bbd-c2c6-5271-96e7-009a87ff44bf" => "powershell.exe",
        "0caa0dad-35be-5f56-a8ff-afceeeaa6101" => "cmd.exe",
        "2ece5ae5-50ef-5ede-aca1-6c5cac00bb7a" => "git-bash",
        _ => match name.to_ascii_lowercase().as_str() {
            "powershell" | "powershell 7" | "pwsh" => "pwsh.exe",
            "windows powershell" => "powershell.exe",
            "command prompt" | "cmd" | "命令提示符" => "cmd.exe",
            "git bash" | "git-bash" => "git-bash",
            _ => return None,
        },
    };
    Some(ShellSpec::new(program))
}

/// 【Shell】【展开环境变量】将 raw 中的 %NAME% 替换为环境变量，保留未知变量以便检查路径。
pub(super) fn expand(raw: &str) -> String {
    let mut rest = raw;
    let mut result = String::new();
    while let Some((prefix, tail)) = rest.split_once('%')
        && let Some((name, suffix)) = tail.split_once('%')
    {
        result.push_str(prefix);
        match std::env::var(name) {
            Ok(value) => result.push_str(&value),
            Err(_) => result.push_str(&format!("%{name}%")),
        }
        rest = suffix;
    }
    result.push_str(rest);
    result
}

/// 【Shell】【拆分命令行】按 Windows 引号和反斜杠规则拆分 line，再展开变量以免拆散带空格的路径。
fn parse_command(line: &str) -> Option<ShellSpec> {
    let line = line.trim();
    if line.is_empty() || line.contains(['\0', '\r', '\n']) {
        return None;
    }
    // 1. 【Shell】【完整路径】兼容未给带空格的绝对程序路径添加引号的设置
    let mut parts = if (line.as_bytes().get(1) == Some(&b':') || line.starts_with('%'))
        && let Some(end) = line.to_ascii_lowercase().find(".exe").map(|i| i + 4)
        && (line[end..].is_empty() || line[end..].starts_with(char::is_whitespace))
    {
        let mut fields = vec![line[..end].to_owned()];
        fields.extend(winsplit::split(&line[end..]));
        fields
    } else {
        winsplit::split(line)
    }
    .into_iter();
    let program = expand(&parts.next()?);
    if program.is_empty() || program.contains('"') {
        return None;
    }
    Some(ShellSpec {
        program: program.into(),
        args: parts.map(|v| expand(&v).into()).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【Shell】【默认配置】验证 JSONC、大小写、完整路径和交互参数不会干扰命令脚本。
    #[test]
    fn jsonc_selects_guid_and_preserves_quoted_arguments() {
        let raw = r#"{
            // 可重命名的动态配置
            "defaultProfile":"{Foo}",
            "profiles":{"list":[
                {"guid":"abc", "commandline":"cmd.exe"},
                {"guid":"FOO", "source":"Windows.Terminal.PowershellCore",
                 "commandline":"\"C:\\Program Files\\tools\\nu.exe\" --config \"C:\\my config\\config.nu\"",},
            ]},
        }"#;
        let spec = parse_default(&format!("\u{feff}{raw}")).unwrap();
        assert_eq!(spec.program, r"C:\Program Files\tools\nu.exe");
        assert_eq!(spec.args, ["--config", r"C:\my config\config.nu"]);
        assert_eq!(spec.invocation("echo 1").args, ["-c", "echo 1"]);
        assert_eq!(
            parse_command(r"C:\Program Files\bin\bash.exe -i")
                .unwrap()
                .program,
            r"C:\Program Files\bin\bash.exe"
        );
        assert_eq!(expand("%PATH%"), std::env::var("PATH").unwrap());
    }

    /// 【Shell】【内置配置】验证无命令行的内置 GUID、旧版列表和 WSL 发行版参数。
    #[test]
    fn builtin_ids_legacy_names_and_dynamic_profiles() {
        for (id, program) in [
            ("{61C54BBD-C2C6-5271-96E7-009A87FF44BF}", "powershell.exe"),
            ("{574e775e-4f2a-5b96-ac1e-a2962a402336}", "pwsh.exe"),
            ("{0caa0dad-35be-5f56-a8ff-afceeeaa6101}", "cmd.exe"),
        ] {
            let doc = serde_json::json!({"defaultProfile": id});
            assert_eq!(parse_default(&doc.to_string()).unwrap().program, program);
        }
        let legacy = r#"{"defaultProfile":"my shell", "profiles":[{"name":"My Shell","commandline":"pwsh.exe -NoLogo"}]}"#;
        let spec = parse_default(legacy).unwrap();
        assert_eq!(spec.args, ["-NoLogo"]);
        assert!(
            spec.invocation("pwd")
                .args
                .iter()
                .any(|a| a == "-EncodedCommand")
        );
        let wsl = r#"{"defaultProfile":"{a}","profiles":{"list":[{"guid":"a","name":"Ubuntu-24.04","source":"Windows.Terminal.Wsl"}]}}"#;
        let spec = parse_default(wsl).unwrap();
        assert_eq!(spec.args, ["-d", "Ubuntu-24.04"]);
        assert_eq!(
            spec.invocation("pwd").args,
            ["-d", "Ubuntu-24.04", "--exec", "sh", "-lc", "pwd"]
        );
    }

    /// 【Shell】【配置失效】验证配置缺失、损坏、隐藏或无法解析时允许系统回退。
    #[test]
    fn invalid_or_hidden_profile_is_ignored() {
        for raw in [
            "",
            "{",
            "{}",
            r#"{"defaultProfile":"missing"}"#,
            r#"{"defaultProfile":"cmd","profiles":[{"name":"cmd","hidden":true}]}"#,
            r#"{"defaultProfile":"x","profiles":[{"guid":"x","commandline":" "}]}"#,
        ] {
            assert!(parse_default(raw).is_none(), "{raw}");
        }
    }
}
