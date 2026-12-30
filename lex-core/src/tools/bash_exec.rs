use super::{ShellCommand, Tool, ToolContext};
use crate::error::{LexError, Result};
use serde_json::Value;
use tokio::process::Command;

pub struct BashExec;

const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 600;
const MAX_OUTPUT_CHARS: usize = 20_000;
/// 单流收集上限:边读边截,防命令输出撑爆内存(此前 wait_with_output 全量收集)
const MAX_STREAM_BYTES: usize = 1024 * 1024;
/// 不传给子进程的环境变量:模型执行的命令不应能读到本产品/API 凭证。
/// 只剥离凭证类变量,PATH/HOME 等正常环境保留,避免破坏用户工具链。
const STRIPPED_ENV_VARS: &[&str] = &[
    "LEX_ANTHROPIC_API_KEY",
    "LEX_OPENAI_API_KEY",
    "LEX_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
];

impl ShellCommand {
    pub fn platform_default() -> ShellCommand {
        #[cfg(windows)]
        {
            ShellCommand { command: "cmd".into(), args: vec!["/C".into()] }
        }
        #[cfg(not(windows))]
        {
            ShellCommand { command: "/bin/sh".into(), args: vec!["-c".into()] }
        }
    }
}

fn truncate(label: &str, s: &str) -> String {
    if s.chars().count() <= MAX_OUTPUT_CHARS {
        s.to_string()
    } else {
        let head: String = s.chars().take(MAX_OUTPUT_CHARS).collect();
        format!("{head}\n…[{label} 超过 {MAX_OUTPUT_CHARS} 字符,已截断]")
    }
}

/// 读取子进程输出流,最多收集 MAX_STREAM_BYTES,超出部分读弃(继续排空防管道阻塞)。
async fn read_capped(pipe: Option<impl tokio::io::AsyncRead + Unpin>) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let Some(mut pipe) = pipe else { return Vec::new() };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.len() < MAX_STREAM_BYTES {
                    let take = n.min(MAX_STREAM_BYTES - buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    buf
}

#[async_trait::async_trait]
impl Tool for BashExec {
    fn name(&self) -> &str { "bash_exec" }
    fn description(&self) -> &str { "在项目目录用 shell 执行命令并返回 stdout/stderr 与退出码" }
    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "要执行的命令" },
                "timeout_secs": { "type": "integer", "description": "超时秒数,默认 120,上限 600" }
            },
            "required": ["command"]
        })
    }
    fn read_only(&self) -> bool { false }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<String> {
        let cmd = super::file_read::require_str(&input, "command")?;
        let timeout_secs = match input.get("timeout_secs") {
            Some(Value::Number(n)) => n.as_u64().unwrap_or(DEFAULT_TIMEOUT_SECS).min(MAX_TIMEOUT_SECS),
            _ => DEFAULT_TIMEOUT_SECS,
        };
        let shell = ctx.shell.clone().unwrap_or_else(ShellCommand::platform_default);

        let mut command = Command::new(&shell.command);
        command
            .args(&shell.args)
            .arg(&cmd)
            .current_dir(&ctx.cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        for var in STRIPPED_ENV_VARS {
            command.env_remove(var);
        }

        let mut child = command
            .spawn()
            .map_err(|e| LexError::Tool(format!("无法启动 shell {}: {e}", shell.command)))?;
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        // 并发读两条流(各设收集上限)并等待退出;超时时 future 被 drop,
        // child 随之 drop 并由 kill_on_drop 终止
        let run = async move {
            let (out, err, status) = tokio::join!(
                read_capped(stdout_pipe),
                read_capped(stderr_pipe),
                child.wait()
            );
            (out, err, status)
        };
        let (stdout_bytes, stderr_bytes, status) =
            tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), run)
                .await
                .map_err(|_| LexError::Tool(format!("命令超时(>{timeout_secs}s): {cmd}")))?;
        let status = status.map_err(|e| LexError::Tool(format!("命令执行失败: {e}")))?;

        let stdout = String::from_utf8_lossy(&stdout_bytes);
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        Ok(format!(
            "exit code: {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            status.code().unwrap_or(-1),
            truncate("stdout", stdout.trim_end()),
            truncate("stderr", stderr.trim_end())
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn ctx() -> ToolContext {
        ToolContext { cwd: PathBuf::from(std::env::temp_dir()), shell: None, todos: Default::default(), spawner: None }
    }

    #[tokio::test]
    async fn echo_returns_stdout() {
        let c = ctx();
        let cmd = if cfg!(windows) { "echo hello" } else { "echo hello" };
        let out = BashExec.execute(serde_json::json!({"command": cmd}), &c).await.unwrap();
        assert!(out.contains("hello"), "实际: {out}");
    }

    #[tokio::test]
    async fn nonzero_exit_includes_status_not_err() {
        let c = ctx();
        let cmd = if cfg!(windows) { "cmd /C exit 3" } else { "exit 3" };
        let out = BashExec.execute(serde_json::json!({"command": cmd}), &c).await.unwrap();
        assert!(out.contains("exit code: 3"), "实际: {out}");
    }

    #[tokio::test]
    async fn timeout_is_tool_error() {
        let c = ctx();
        let cmd = if cfg!(windows) { "ping -n 5 127.0.0.1 > NUL" } else { "sleep 5" };
        let err = BashExec.execute(serde_json::json!({"command": cmd, "timeout_secs": 1}), &c).await.unwrap_err();
        assert!(matches!(err, LexError::Tool(_)));
    }

    #[tokio::test]
    async fn api_key_env_vars_are_stripped_from_child() {
        // SAFETY:测试进程内设置哑变量;子进程不应能读到
        unsafe { std::env::set_var("LEX_ANTHROPIC_API_KEY", "dummy-secret-value") };
        let c = ctx();
        let cmd = if cfg!(windows) {
            "echo %LEX_ANTHROPIC_API_KEY%"
        } else {
            "echo \"$LEX_ANTHROPIC_API_KEY\""
        };
        let out = BashExec.execute(serde_json::json!({"command": cmd}), &c).await.unwrap();
        assert!(!out.contains("dummy-secret-value"), "子进程不应继承 API Key: {out}");
    }

    #[test]
    fn platform_default_matches_os() {
        let d = ShellCommand::platform_default();
        if cfg!(windows) {
            assert_eq!(d.command, "cmd");
            assert_eq!(d.args, vec!["/C"]);
        } else {
            assert_eq!(d.command, "/bin/sh");
            assert_eq!(d.args, vec!["-c"]);
        }
    }
}
