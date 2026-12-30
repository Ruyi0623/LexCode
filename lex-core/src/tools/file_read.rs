use super::path_guard::{resolve_within, MAX_READ_BYTES};
use super::{Tool, ToolContext};
use crate::error::{LexError, Result};
use serde_json::Value;
use std::path::PathBuf;

pub struct FileRead;

pub fn require_str(input: &Value, key: &str) -> Result<String> {
    match input.get(key) {
        Some(Value::String(s)) => Ok(s.clone()),
        _ => Err(LexError::Tool(format!("参数 {key} 必须是字符串"))),
    }
}

/// 仅拼路径、不做沙盒校验的旧解析。文件工具执行路径已改走
/// `path_guard::resolve_within` / `resolve_write_within`,本函数只剩
/// 展示类用途;新增调用点请勿用它直接读/写文件。
pub fn resolve_path(ctx: &ToolContext, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() { p } else { ctx.cwd.join(p) }
}

#[async_trait::async_trait]
impl Tool for FileRead {
    fn name(&self) -> &str { "file_read" }
    fn description(&self) -> &str { "读取工作目录内指定路径的文本文件内容(相对路径基于当前工作目录;目录外路径会被沙盒拒绝,单文件上限 1 MiB)" }
    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": { "path": { "type": "string", "description": "文件路径" } },
            "required": ["path"]
        })
    }
    fn read_only(&self) -> bool { true }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<String> {
        let raw = require_str(&input, "path")?;
        // 沙盒:canonicalize 后必须在工作目录内(绝对路径/../符号链接越界一律拒绝)
        let path = resolve_within(&ctx.cwd, &raw)?;
        let meta = std::fs::metadata(&path)
            .map_err(|e| LexError::Tool(format!("读取 {} 失败: {e}", path.display())))?;
        if !meta.is_file() {
            return Err(LexError::Tool(format!("{} 不是普通文件", path.display())));
        }
        if meta.len() > MAX_READ_BYTES {
            return Err(LexError::Tool(format!(
                "文件 {} 过大({} 字节,上限 {} 字节),请用 grep_search 定位所需片段",
                path.display(),
                meta.len(),
                MAX_READ_BYTES
            )));
        }
        std::fs::read_to_string(&path).map_err(|e| LexError::Tool(format!("读取 {} 失败: {e}", path.display())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn ctx() -> ToolContext {
        ToolContext { cwd: PathBuf::from(std::env::temp_dir().join("lex-fileread-test")), shell: None, todos: Default::default(), spawner: None }
    }

    #[tokio::test]
    async fn reads_relative_file() {
        let c = ctx();
        std::fs::create_dir_all(&c.cwd).unwrap();
        std::fs::write(c.cwd.join("a.txt"), "hello").unwrap();
        let out = FileRead.execute(json!({"path": "a.txt"}), &c).await.unwrap();
        assert_eq!(out, "hello");
    }

    #[tokio::test]
    async fn missing_path_is_tool_error() {
        let c = ctx();
        let err = FileRead.execute(json!({"path": "no/such.txt"}), &c).await.unwrap_err();
        assert!(matches!(err, crate::error::LexError::Tool(_)));
    }

    #[tokio::test]
    async fn path_outside_cwd_is_rejected_by_sandbox() {
        let c = ctx();
        std::fs::create_dir_all(&c.cwd).unwrap();
        let err = FileRead.execute(json!({"path": "../secret.txt"}), &c).await.unwrap_err();
        assert!(err.to_string().contains("沙盒") || err.to_string().contains("不存在"), "实际: {err}");
        let outside = std::env::temp_dir().join("lex-fileread-outside.txt");
        std::fs::write(&outside, "secret").unwrap();
        let err = FileRead
            .execute(json!({"path": outside.to_str().unwrap()}), &c)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("沙盒"), "实际: {err}");
    }

    #[tokio::test]
    async fn oversize_file_is_rejected() {
        let c = ctx();
        std::fs::create_dir_all(&c.cwd).unwrap();
        std::fs::write(c.cwd.join("big.txt"), "x".repeat((MAX_READ_BYTES + 1) as usize)).unwrap();
        let err = FileRead.execute(json!({"path": "big.txt"}), &c).await.unwrap_err();
        assert!(err.to_string().contains("过大"), "实际: {err}");
    }

    #[tokio::test]
    async fn path_must_be_string() {
        let c = ctx();
        let err = FileRead.execute(json!({"path": 1}), &c).await.unwrap_err();
        assert!(matches!(err, crate::error::LexError::Tool(_)));
    }
}
