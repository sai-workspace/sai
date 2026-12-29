//! 【Shell】【语法提示】系统提示词、命令工具和 Code Mode 共用同一份解释器说明。

use super::{ShellFlavor, ShellSpec};

impl ShellSpec {
    /// 【Shell】【命令说明】返回与实际脚本参数匹配的语法和路径提示。
    pub fn guidance(&self) -> String {
        let name = self.label();
        let detail = match self.flavor() {
            ShellFlavor::PowerShell if name == "powershell" => {
                "Use Windows PowerShell 5.1 syntax directly. Use $env:NAME, Get-ChildItem and Select-String. Avoid && and ||. Do not prefix commands with powershell or cmd."
            }
            ShellFlavor::PowerShell => {
                "Use PowerShell syntax directly. Use $env:NAME, Get-ChildItem and Select-String. Do not prefix commands with pwsh or cmd."
            }
            ShellFlavor::Cmd => {
                "Use Windows Command Prompt syntax, %NAME% and double-quoted paths. Do not add a cmd /c prefix."
            }
            ShellFlavor::Wsl => {
                "Use POSIX sh syntax inside WSL and Linux paths such as /mnt/c/Users."
            }
            ShellFlavor::Fish => {
                "Use fish syntax, set -x for exported variables and (command) for substitution."
            }
            ShellFlavor::Posix if self.is_git_bash() => {
                "Use Git Bash syntax and POSIX paths such as /c/Users. Quote paths containing spaces."
            }
            ShellFlavor::Posix => "Use POSIX shell syntax and quote paths containing spaces.",
            ShellFlavor::Unknown => {
                "Use the interpreter's own syntax. The script is passed as a single argument after -c."
            }
        };
        format!("The `bash` tool runs non-interactive `{name}`. {detail}")
    }

    /// 【Shell】【Git 环境】返回是否使用 Git for Windows 的 Bash 解释器。
    pub fn is_git_bash(&self) -> bool {
        let program = self
            .program
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();
        matches!(program.as_str(), "git-bash" | "git-bash.exe")
            || program.ends_with("/git/bin/bash.exe")
            || program.ends_with("/git/usr/bin/bash.exe")
            || (cfg!(windows) && self.label() == "bash" && self.args.iter().any(|a| a == "--login"))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::tools::{KernelTool, bash::BashTool};

    /// 【Shell】【工具定义】核对程序标签、语法和参数说明来自同一解释器，避免把未知程序当成 PowerShell。
    #[test]
    fn descriptions_follow_interpreter_instead_of_host() {
        for (program, label, syntax) in [
            (r"C:\Program Files\Git\bin\bash.exe", "bash", "Git Bash"),
            ("pwsh.exe", "pwsh", "PowerShell syntax"),
            ("powershell.exe", "powershell", "Windows PowerShell 5.1"),
            ("cmd.exe", "cmd", "%NAME%"),
            ("/usr/bin/zsh", "zsh", "POSIX"),
            ("/usr/bin/fish", "fish", "fish syntax"),
            ("nu.exe", "nu", "-c"),
        ] {
            let spec = ShellSpec::new(program);
            assert_eq!(spec.label(), label);
            let tool = BashTool::new(spec);
            let description = tool.resolved_description();
            assert!(description.contains(syntax));
            assert_eq!(
                description.contains("PowerShell"),
                matches!(label, "pwsh" | "powershell")
            );
            let params = tool.parameters();
            assert!(
                params["properties"]["command"]["description"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("`{label}`"))
            );
        }
    }
}
