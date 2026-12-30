pub mod rules;

pub use rules::{Decision, SecurityGuard, SecurityRules};

use crate::error::Result;
use crate::message::Block;
use crate::tools::path_guard::{is_sensitive_path, resolve_within};
use crate::tools::{ToolContext, ToolRegistry};
use async_trait::async_trait;
use serde_json::Value;
use std::path::Path;

/// 结构化动作明细:TUI 权限弹层渲染 diff/命令原文用;纯文本模式只读 summary。
#[derive(Debug, Clone, PartialEq)]
pub enum PendingDetail {
    Bash { command: String },
    FileEdit { path: String, old_string: String, new_string: String },
    FileWrite { path: String, old_content: String, new_content: String },
    Other,
}

/// 从工具调用输入提取结构化明细(bash 取命令原文,file_edit 取三段 diff 源)。
/// file_write 的旧内容在这里读盘一次(每次确认只跑一次),TUI 渲染保持纯函数;
/// 旧内容读不到(文件不存在/非 UTF-8)按空处理,弹层显示为全量新增。
pub fn detail_of(tool_name: &str, input: &Value, cwd: &Path) -> PendingDetail {
    match tool_name {
        "bash_exec" => PendingDetail::Bash {
            command: input.get("command").and_then(Value::as_str).unwrap_or("").to_string(),
        },
        "file_edit" => PendingDetail::FileEdit {
            path: input.get("path").and_then(Value::as_str).unwrap_or("").to_string(),
            old_string: input.get("old_string").and_then(Value::as_str).unwrap_or("").to_string(),
            new_string: input.get("new_string").and_then(Value::as_str).unwrap_or("").to_string(),
        },
        "file_write" => {
            let path = input.get("path").and_then(Value::as_str).unwrap_or("").to_string();
            let new_content = input.get("content").and_then(Value::as_str).unwrap_or("").to_string();
            let old_content = std::fs::read_to_string(cwd.join(&path)).unwrap_or_default();
            PendingDetail::FileWrite { path, old_content, new_content }
        }
        _ => PendingDetail::Other,
    }
}

#[derive(Debug, Clone)]
pub struct PendingAction {
    pub tool_name: String,
    pub summary: String,
    pub detail: PendingDetail,
}

#[async_trait]
pub trait PermissionHandler: Send + Sync {
    /// 返回 true = 放行;false = 用户拒绝。
    async fn confirm(&self, action: &PendingAction) -> Result<bool>;
}

#[async_trait]
impl<T: PermissionHandler + ?Sized> PermissionHandler for std::sync::Arc<T> {
    async fn confirm(&self, action: &PendingAction) -> Result<bool> {
        self.as_ref().confirm(action).await
    }
}

pub fn describe_call(name: &str, input: &Value) -> String {
    match name {
        "bash_exec" => {
            let cmd = input.get("command").and_then(Value::as_str).unwrap_or("<未知命令>");
            format!("执行命令: {cmd}")
        }
        "file_read" => {
            let p = input.get("path").and_then(Value::as_str).unwrap_or("<未知路径>");
            format!("读取文件: {p}")
        }
        "file_edit" => {
            let p = input.get("path").and_then(Value::as_str).unwrap_or("<未知路径>");
            let old = input.get("old_string").and_then(Value::as_str).unwrap_or("");
            let new = input.get("new_string").and_then(Value::as_str).unwrap_or("");
            format!("编辑文件: {p}\n  - 替换前: {old}\n  - 替换后: {new}")
        }
        "file_write" => {
            let p = input.get("path").and_then(Value::as_str).unwrap_or("<未知路径>");
            let content = input.get("content").and_then(Value::as_str).unwrap_or("");
            format!("写入文件: {p}\n  - 新内容:\n{content}")
        }
        "grep_search" => {
            let p = input.get("pattern").and_then(Value::as_str).unwrap_or("<未知模式>");
            match input.get("path").and_then(Value::as_str) {
                Some(path) if !path.is_empty() => format!("搜索内容: {p}(路径: {path})"),
                _ => format!("搜索内容: {p}"),
            }
        }
        "todo_write" => "更新待办清单".to_string(),
        "spawn_subagent" => {
            let t = input.get("task").and_then(Value::as_str).unwrap_or("<未知任务>");
            format!("派生子 agent 执行子任务: {t}")
        }
        _ => format!("调用 {name}: {}", serde_json::to_string(input).unwrap_or_else(|_| "<无法序列化>".into())),
    }
}

/// 规则匹配的判定主体:bash 取命令、文件类取路径,其余为空。
/// 用户 [security] 的三级正则因此对 bash 命令与文件路径统一生效。
fn decision_subject(tool_name: &str, input: &Value) -> String {
    match tool_name {
        "bash_exec" => input.get("command").and_then(Value::as_str).unwrap_or("").to_string(),
        "file_read" | "file_edit" | "file_write" | "grep_search" => {
            input.get("path").and_then(Value::as_str).unwrap_or("").to_string()
        }
        _ => String::new(),
    }
}

/// 写入类工具(file_write / file_edit)在三级规则之外,额外过一道内置写入路径黑名单:
/// 命令层的内置 Forbidden 规则匹配的是 bash 命令文本,纯路径不经过它们。
/// 文件读取不经过此检查(读 .git 元信息无害);黑名单见 rules::default_forbidden_write_paths。
fn builtin_write_path_block(guard: &SecurityGuard, tool_name: &str, input: &Value) -> Option<String> {
    if !matches!(tool_name, "file_write" | "file_edit") {
        return None;
    }
    input
        .get("path")
        .and_then(Value::as_str)
        .and_then(|p| guard.forbidden_write_path(p))
}

/// 文件类工具调用的路径风险:敏感文件或指向工作目录外时,
/// 即使工具只读/命中用户 auto 规则,也必须先经用户确认(审查 P0:
/// 此前敏感文件 Auto 放行,内容直接作为 ToolResult 发给模型)。
/// 返回 Some(警告文案) 表示强制 Confirm。
fn path_risk_warning(tool_name: &str, input: &Value, cwd: &Path) -> Option<String> {
    if !matches!(tool_name, "file_read" | "file_edit" | "file_write" | "grep_search") {
        return None;
    }
    let raw = input.get("path").and_then(Value::as_str)?;
    if raw.is_empty() {
        return None;
    }
    let raw_path = Path::new(raw);
    match resolve_within(cwd, raw) {
        Ok(canon) => {
            if is_sensitive_path(&canon) || is_sensitive_path(raw_path) {
                Some(format!(
                    "⚠️ 敏感文件:{raw} 命中敏感命名(.env/私钥/凭证类),其内容将发送给模型 Provider,请确认确有必要"
                ))
            } else {
                None
            }
        }
        Err(_) => {
            // 解析失败分两种:目标存在但 canonical 落在目录外(符号链接越界),
            // 或词法上就是绝对路径/含 .. 的越界尝试——这类先让用户看见;
            // 目录内普通的不存在文件不打扰用户,交给工具报错回填模型。
            // 写入类目标可尚不存在,只看敏感命名。
            let joined = if raw_path.is_absolute() {
                raw_path.to_path_buf()
            } else {
                cwd.join(raw_path)
            };
            let escape_attempt = joined.symlink_metadata().is_ok()
                || raw_path.is_absolute()
                || raw_path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir));
            if matches!(tool_name, "file_read" | "grep_search") && escape_attempt {
                Some(format!(
                    "⚠️ 路径 {raw} 指向工作目录之外,沙盒将拒绝执行;请确认模型为何请求该路径"
                ))
            } else if is_sensitive_path(raw_path) {
                Some(format!("⚠️ 敏感文件:{raw} 命中敏感命名,请确认确有必要"))
            } else {
                None
            }
        }
    }
}

/// 敏感文件读取记录:file_read / file_edit 都会触碰文件内容。
fn note_read(guard: &SecurityGuard, tool_name: &str, input: &Value) {
    if matches!(tool_name, "file_read" | "file_edit" | "grep_search") {
        if let Some(p) = input.get("path").and_then(Value::as_str) {
            guard.note_file_read(p);
        }
    }
}

/// 统一执行入口:权限检查在路径内部,上层不可绕过。
/// 裁决顺序:Forbidden 硬拦截(不询问用户)→ Confirm(询问/白名单)→ Auto(只读直接放行)。
pub async fn execute_tool_call(
    registry: &ToolRegistry,
    handler: &dyn PermissionHandler,
    ctx: &ToolContext,
    guard: &SecurityGuard,
    call_id: &str,
    tool_name: &str,
    input: Value,
) -> Block {
    let tool = match registry.get(tool_name) {
        Some(t) => t,
        None => {
            return Block::ToolResult {
                tool_use_id: call_id.to_string(),
                content: format!("未知工具: {tool_name}"),
                is_error: true,
            }
        }
    };

    let subject = decision_subject(tool_name, &input);
    if let Some(reason) = builtin_write_path_block(guard, tool_name, &input) {
        tracing::warn!(tool_name, %reason, "写入路径被内置黑名单硬性拦截");
        return Block::ToolResult {
            tool_use_id: call_id.to_string(),
            content: format!("⛔ 操作被安全规则硬性拦截(Forbidden):{reason}。该拦截不接受用户确认,请改用其他方案。"),
            is_error: true,
        };
    }
    let risk_warning = path_risk_warning(tool_name, &input, &ctx.cwd);
    let decision = match guard.decide(&subject, tool.read_only()) {
        // Forbidden 硬拦截优先;其余裁决若带路径风险,一律升级为 Confirm
        d @ Decision::Forbidden { .. } => d,
        _ if risk_warning.is_some() => Decision::Confirm,
        d => d,
    };
    match decision {
        Decision::Forbidden { reason } => {
            tracing::warn!(tool_name, %reason, "工具调用被 Forbidden 规则硬性拦截");
            return Block::ToolResult {
                tool_use_id: call_id.to_string(),
                content: format!("⛔ 操作被安全规则硬性拦截(Forbidden):{reason}。该拦截不接受用户确认,请改用其他方案。"),
                is_error: true,
            };
        }
        Decision::Auto => {}
        Decision::Confirm => {
            let summary = match &risk_warning {
                Some(w) => format!("{w}\n{}", describe_call(tool_name, &input)),
                None => describe_call(tool_name, &input),
            };
            let action = PendingAction {
                tool_name: tool_name.to_string(),
                summary,
                detail: detail_of(tool_name, &input, &ctx.cwd),
            };
            match handler.confirm(&action).await {
                Ok(true) => {}
                Ok(false) => {
                    return Block::ToolResult {
                        tool_use_id: call_id.to_string(),
                        content: "用户拒绝执行该操作".into(),
                        is_error: true,
                    }
                }
                Err(e) => {
                    return Block::ToolResult {
                        tool_use_id: call_id.to_string(),
                        content: format!("权限确认失败: {e}"),
                        is_error: true,
                    }
                }
            }
        }
    }
    note_read(guard, tool_name, &input);

    let started = std::time::Instant::now();
    let result = tool.execute(input, ctx).await;
    tracing::info!(
        tool_name,
        duration_ms = started.elapsed().as_millis() as u64,
        is_error = result.is_err(),
        "工具执行完成"
    );
    match result {
        Ok(content) => Block::ToolResult { tool_use_id: call_id.to_string(), content, is_error: false },
        Err(e) => {
            // 工具报错是 agent 常规反馈(如读不存在的文件),降 debug 避免默认级别噪音
            tracing::debug!(tool_name, error = %e, "工具执行失败,已降级为错误 ToolResult 回填模型");
            Block::ToolResult { tool_use_id: call_id.to_string(), content: format!("{e}"), is_error: true }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Block;
    use crate::tools::{Tool, ToolContext, ToolRegistry};
    use rules::{SecurityGuard, SecurityRules};
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::Arc;

    struct Always;
    #[async_trait::async_trait]
    impl PermissionHandler for Always {
        async fn confirm(&self, _a: &PendingAction) -> crate::error::Result<bool> { Ok(true) }
    }
    struct Never;
    #[async_trait::async_trait]
    impl PermissionHandler for Never {
        async fn confirm(&self, _a: &PendingAction) -> crate::error::Result<bool> { Ok(false) }
    }

    struct Echo;
    #[async_trait::async_trait]
    impl Tool for Echo {
        fn name(&self) -> &str { "echo" }
        fn description(&self) -> &str { "e" }
        fn schema(&self) -> serde_json::Value { json!({"type":"object"}) }
        fn read_only(&self) -> bool { false }
        async fn execute(&self, input: Value, _ctx: &ToolContext) -> crate::error::Result<String> {
            Ok(format!("echo:{}", input.get("x").and_then(Value::as_str).unwrap_or("")))
        }
    }
    struct Boom;
    #[async_trait::async_trait]
    impl Tool for Boom {
        fn name(&self) -> &str { "boom" }
        fn description(&self) -> &str { "b" }
        fn schema(&self) -> serde_json::Value { json!({"type":"object"}) }
        fn read_only(&self) -> bool { false }
        async fn execute(&self, _i: Value, _c: &ToolContext) -> crate::error::Result<String> {
            Err(crate::error::LexError::Tool("炸了".into()))
        }
    }

    fn ctx() -> ToolContext { ToolContext { cwd: PathBuf::from("."), shell: None, todos: Default::default(), spawner: None } }
    fn guard() -> SecurityGuard { SecurityGuard::new(SecurityRules::defaults()) }

    #[tokio::test]
    async fn approved_call_returns_tool_result() {
        let mut reg = ToolRegistry::new();
        reg.register(Box::new(Echo));
        let block = execute_tool_call(&reg, &Always, &ctx(), &guard(), "t1", "echo", json!({"x":"hi"})).await;
        match block {
            Block::ToolResult { tool_use_id, content, is_error } => {
                assert_eq!(tool_use_id, "t1");
                assert_eq!(content, "echo:hi");
                assert!(!is_error);
            }
            o => panic!("{o:?}"),
        }
    }

    #[tokio::test]
    async fn denied_call_becomes_error_result_not_abort() {
        let mut reg = ToolRegistry::new();
        reg.register(Box::new(Echo));
        let block = execute_tool_call(&reg, &Never, &ctx(), &guard(), "t2", "echo", json!({"x":"hi"})).await;
        match block {
            Block::ToolResult { content, is_error, .. } => {
                assert!(is_error);
                assert!(content.contains("拒绝"));
            }
            o => panic!("{o:?}"),
        }
    }

    #[tokio::test]
    async fn tool_failure_becomes_error_result() {
        let mut reg = ToolRegistry::new();
        reg.register(Box::new(Boom));
        let block = execute_tool_call(&reg, &Always, &ctx(), &guard(), "t3", "boom", json!({})).await;
        match block {
            Block::ToolResult { content, is_error, .. } => {
                assert!(is_error);
                assert!(content.contains("炸了"));
            }
            o => panic!("{o:?}"),
        }
    }

    #[tokio::test]
    async fn unknown_tool_is_error_result() {
        let reg = ToolRegistry::new();
        let block = execute_tool_call(&reg, &Always, &ctx(), &guard(), "t4", "ghost", json!({})).await;
        match block {
            Block::ToolResult { content, is_error, .. } => {
                assert!(is_error);
                assert!(content.contains("ghost"));
            }
            o => panic!("{o:?}"),
        }
    }

    struct ReadOnly;
    #[async_trait::async_trait]
    impl Tool for ReadOnly {
        fn name(&self) -> &str { "ro" }
        fn description(&self) -> &str { "r" }
        fn schema(&self) -> serde_json::Value { json!({"type":"object"}) }
        fn read_only(&self) -> bool { true }
        async fn execute(&self, _i: Value, _c: &ToolContext) -> crate::error::Result<String> { Ok("只读结果".into()) }
    }

    #[tokio::test]
    async fn read_only_tool_is_auto_even_if_handler_denies() {
        let mut reg = ToolRegistry::new();
        reg.register(Box::new(ReadOnly));
        let block = execute_tool_call(&reg, &Never, &ctx(), &guard(), "t5", "ro", json!({})).await;
        match block {
            Block::ToolResult { content, is_error, .. } => {
                assert!(!is_error);
                assert_eq!(content, "只读结果");
            }
            o => panic!("{o:?}"),
        }
    }

    /// 敏感文件读取不得 Auto 放行:handler 拒绝时不得执行
    #[tokio::test]
    async fn sensitive_file_read_requires_confirm() {
        let dir = std::env::temp_dir().join("lex-sec-sensitive-read");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".env"), "SECRET=1").unwrap();
        let mut reg = ToolRegistry::new();
        reg.register(Box::new(crate::tools::file_read::FileRead));
        let ctx = ToolContext { cwd: dir.clone(), shell: None, todos: Default::default(), spawner: None };
        let block = execute_tool_call(&reg, &Never, &ctx, &guard(), "ts1", "file_read", json!({"path": ".env"})).await;
        match block {
            Block::ToolResult { content, is_error, .. } => {
                assert!(is_error, "拒绝确认后不得读取: {content}");
                assert!(!content.contains("SECRET=1"));
            }
            o => panic!("{o:?}"),
        }
        // 用户确认后可读(沙盒内、显式授权)
        let block = execute_tool_call(&reg, &Always, &ctx, &guard(), "ts2", "file_read", json!({"path": ".env"})).await;
        match block {
            Block::ToolResult { content, is_error, .. } => {
                assert!(!is_error, "实际: {content}");
                assert!(content.contains("SECRET=1"));
            }
            o => panic!("{o:?}"),
        }
        // 普通文件仍 Auto,不打扰用户
        std::fs::write(dir.join("ok.txt"), "fine").unwrap();
        let block = execute_tool_call(&reg, &Never, &ctx, &guard(), "ts3", "file_read", json!({"path": "ok.txt"})).await;
        match block {
            Block::ToolResult { content, is_error, .. } => {
                assert!(!is_error, "普通只读应 Auto: {content}");
                assert_eq!(content, "fine");
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn describe_call_shows_concrete_content() {
        let s = describe_call("bash_exec", &json!({"command":"cargo test"}));
        assert!(s.contains("cargo test"));
        let s2 = describe_call("file_edit", &json!({"path":"a.rs","old_string":"x","new_string":"y"}));
        assert!(s2.contains("a.rs") && s2.contains("x") && s2.contains("y"));
        let s3 = describe_call("file_write", &json!({"path":"b.rs","content":"hi\n"}));
        assert!(s3.contains("b.rs") && s3.contains("hi"), "实际: {s3}");
        let s4 = describe_call("mystery", &json!({"k":1}));
        assert!(s4.contains("k"));
    }

    // —— PendingDetail:TUI 权限弹层的结构化明细(TDD)——

    #[test]
    fn detail_of_extracts_bash_and_file_edit() {
        let cwd = PathBuf::from(".");
        let d = detail_of("bash_exec", &json!({"command":"cargo test"}), &cwd);
        assert_eq!(d, PendingDetail::Bash { command: "cargo test".into() });

        let d = detail_of("file_edit", &json!({"path":"a.rs","old_string":"x","new_string":"y"}), &cwd);
        assert_eq!(
            d,
            PendingDetail::FileEdit { path: "a.rs".into(), old_string: "x".into(), new_string: "y".into() }
        );

        assert_eq!(detail_of("grep_search", &json!({"pattern":"p"}), &cwd), PendingDetail::Other);
        assert_eq!(detail_of("todo_write", &json!({}), &cwd), PendingDetail::Other);
    }

    /// file_write 明细携带旧内容(供弹层算 diff);文件不存在时旧内容为空
    #[test]
    fn detail_of_extracts_file_write_with_old_content() {
        let dir = std::env::temp_dir().join("lex-sec-fwtest-detail");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("exists.txt"), "old line\n").unwrap();

        let d = detail_of(
            "file_write",
            &json!({"path":"exists.txt","content":"new line\n"}),
            &dir,
        );
        assert_eq!(
            d,
            PendingDetail::FileWrite {
                path: "exists.txt".into(),
                old_content: "old line\n".into(),
                new_content: "new line\n".into(),
            }
        );

        let d = detail_of("file_write", &json!({"path":"missing.txt","content":"x"}), &dir);
        assert_eq!(
            d,
            PendingDetail::FileWrite {
                path: "missing.txt".into(),
                old_content: String::new(),
                new_content: "x".into(),
            }
        );
    }

    /// 捕获型 handler:把收到的 PendingAction 存进共享槽(异步闭包经 Arc 写入,避免借用问题)
    struct Capture(Arc<std::sync::Mutex<Option<PendingAction>>>);
    #[async_trait::async_trait]
    impl PermissionHandler for Capture {
        async fn confirm(&self, a: &PendingAction) -> crate::error::Result<bool> {
            *self.0.lock().unwrap_or_else(|p| p.into_inner()) = Some(a.clone());
            Ok(true)
        }
    }

    #[tokio::test]
    async fn confirm_action_carries_detail() {
        let mut reg = ToolRegistry::new();
        reg.register(Box::new(Echo)); // 非只读 → Confirm 路径
        let captured = Arc::new(std::sync::Mutex::new(None));
        let handler = Capture(Arc::clone(&captured));
        let _ = execute_tool_call(&reg, &handler, &ctx(), &guard(), "t9", "echo", json!({"x":"1"})).await;
        let action = captured.lock().unwrap_or_else(|p| p.into_inner()).take();
        let action = action.unwrap_or_else(|| panic!("应捕获到 PendingAction"));
        assert_eq!(action.detail, PendingDetail::Other);
    }

    // —— 写入路径黑名单:file_write / file_edit 在确认之前被硬性拦截 ——

    #[tokio::test]
    async fn file_write_to_git_internal_is_forbidden_without_confirm() {
        let mut reg = ToolRegistry::new();
        reg.register(Box::new(crate::tools::file_write::FileWrite));
        let captured = Arc::new(std::sync::Mutex::new(None));
        let handler = Capture(Arc::clone(&captured));
        let block = execute_tool_call(
            &reg, &handler, &ctx(), &guard(), "t10", "file_write",
            json!({"path":".git/config","content":"evil"}),
        ).await;
        match block {
            Block::ToolResult { content, is_error, .. } => {
                assert!(is_error);
                assert!(content.contains("硬性拦截"), "实际: {content}");
                assert!(content.contains(".git 内部路径"), "应带规则名: {content}");
            }
            o => panic!("{o:?}"),
        }
        assert!(
            captured.lock().unwrap_or_else(|p| p.into_inner()).is_none(),
            "Forbidden 拦截不得触发用户确认"
        );
    }

    #[tokio::test]
    async fn file_edit_to_config_file_is_forbidden() {
        let mut reg = ToolRegistry::new();
        reg.register(Box::new(crate::tools::file_edit::FileEdit));
        let block = execute_tool_call(
            &reg, &Always, &ctx(), &guard(), "t11", "file_edit",
            json!({"path":"lex-code.toml","old_string":"a","new_string":"b"}),
        ).await;
        match block {
            Block::ToolResult { content, is_error, .. } => {
                assert!(is_error);
                assert!(content.contains("lex-code.toml 配置文件"), "应带规则名: {content}");
            }
            o => panic!("{o:?}"),
        }
    }

    /// 正常路径的 file_write 不受黑名单影响,照常走 Confirm → 执行
    #[tokio::test]
    async fn file_write_normal_path_still_works() {
        let dir = std::env::temp_dir().join("lex-sec-fwtest-normal");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut reg = ToolRegistry::new();
        reg.register(Box::new(crate::tools::file_write::FileWrite));
        let block = execute_tool_call(
            &reg, &Always, 
            &ToolContext { cwd: dir.clone(), shell: None, todos: Default::default(), spawner: None },
            &guard(), "t12", "file_write",
            json!({"path":"ok.txt","content":"fine"}),
        ).await;
        match block {
            Block::ToolResult { content, is_error, .. } => {
                assert!(!is_error, "实际: {content}");
                assert!(content.contains("已创建") || content.contains("已覆盖"));
            }
            o => panic!("{o:?}"),
        }
        assert_eq!(std::fs::read_to_string(dir.join("ok.txt")).unwrap(), "fine");
    }
}
