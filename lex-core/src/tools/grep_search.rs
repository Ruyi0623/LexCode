use crate::error::{LexError, Result};
use crate::tools::path_guard::{is_sensitive_path, resolve_within, MAX_READ_BYTES};
use crate::tools::ToolContext;
use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;
use std::path::Path;

/// 内置内容搜索:ignore 遍历(尊重 .gitignore)+ regex 行匹配,跨平台一致。
/// 只读、可并发;不调用外部 grep。
pub struct GrepSearch;

const MAX_MATCH_LINES: usize = 200;
/// 单行展示上限(防 minified 文件一行撑爆上下文)
const MAX_LINE_CHARS: usize = 500;

fn require_str<'a>(input: &'a Value, key: &str) -> std::result::Result<&'a str, LexError> {
    input
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| LexError::Tool(format!("grep_search 缺少必填参数 \"{key}\"(字符串)")))
}

/// `explicit_file`:用户(经确认)显式指定单个文件为搜索根时为 true,
/// 此时即使该文件是敏感命名也允许搜;目录遍历则一律跳过敏感文件。
fn search_sync(root: &Path, pattern: &str, explicit_file: bool) -> Result<String> {
    let re = Regex::new(pattern)
        .map_err(|e| LexError::Tool(format!("正则表达式无效: {e}")))?;

    let mut out: Vec<String> = Vec::new();
    let mut truncated = false;
    let mut total: usize = 0;

    let walker = ignore::WalkBuilder::new(root)
        .hidden(true) // 隐藏文件默认跳过(.git 等);显式指定的单文件路径不经过 walker
        .require_git(false) // 非仓库目录也应用 .gitignore(与真实项目目录行为一致)
        .build();
    for entry in walker {
        let entry = entry.map_err(|e| LexError::Tool(format!("遍历失败: {e}")))?;
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let path = entry.path();
        // 敏感文件(.env/私钥等)不参与目录遍历,避免内容经搜索结果发给模型;
        // 显式指定单文件且已过用户确认时例外
        if !explicit_file && is_sensitive_path(path) {
            continue;
        }
        // 超大文件跳过;非 UTF-8 文件直接跳过(read_to_string 失败视为跳过而非错误)
        match std::fs::metadata(path) {
            Ok(m) if m.len() <= MAX_READ_BYTES => {}
            _ => continue,
        }
        let Ok(text) = std::fs::read_to_string(path) else { continue };

        for (idx, line) in text.lines().enumerate() {
            if re.is_match(line) {
                total += 1;
                if out.len() >= MAX_MATCH_LINES {
                    truncated = true;
                    break;
                }
                let shown: String = line.trim_end().chars().take(MAX_LINE_CHARS).collect();
                out.push(format!("{}:{}: {}", path.display(), idx + 1, shown));
            }
        }
        if truncated {
            break;
        }
    }

    if out.is_empty() {
        return Ok(format!("未找到匹配 \"{pattern}\" 的内容"));
    }
    if truncated {
        out.push(format!("...(结果已截断,最多展示 {MAX_MATCH_LINES} 行,实际匹配 {total}+ 行)"));
    }
    Ok(out.join("\n"))
}

#[async_trait]
impl crate::tools::Tool for GrepSearch {
    fn name(&self) -> &str {
        "grep_search"
    }
    fn description(&self) -> &str {
        "在文件内容中搜索正则表达式(尊重 .gitignore,内置实现,跨平台一致)。返回每个匹配的\"文件路径:行号: 行内容\"。参数:path(可选,目录或文件,默认当前工作目录)"
    }
    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "Rust regex 语法的搜索模式"},
                "path": {"type": "string", "description": "搜索起点:目录或单个文件,相对路径基于工作目录;缺省为工作目录"}
            },
            "required": ["pattern"]
        })
    }
    fn read_only(&self) -> bool {
        true
    }
    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<String> {
        let pattern = require_str(&input, "pattern")?;
        // 沙盒:搜索根 canonicalize 后必须在工作目录内
        let (root, explicit_file) = match input.get("path").and_then(Value::as_str) {
            Some(p) if !p.is_empty() => {
                let root = resolve_within(&ctx.cwd, p)?;
                let explicit = root.is_file();
                (root, explicit)
            }
            _ => (resolve_within(&ctx.cwd, ".")?, false),
        };
        // 阻塞遍历放到 spawn_blocking,避免卡住异步运行时
        let pattern = pattern.to_string();
        tokio::task::spawn_blocking(move || search_sync(&root, &pattern, explicit_file))
            .await
            .map_err(|e| LexError::Tool(format!("搜索任务失败: {e}")))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{Tool, ToolContext};
    use std::fs;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lex-grep-test-{tag}"));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn ctx(cwd: PathBuf) -> ToolContext {
        ToolContext { cwd, shell: None, todos: Default::default(), spawner: None }
    }

    #[tokio::test]
    async fn finds_matches_with_path_line_content() {
        let d = temp_dir("basic");
        fs::write(d.join("a.rs"), "fn main() {}\nlet x = todo!();\n").unwrap();
        fs::create_dir_all(d.join("sub")).unwrap();
        fs::write(d.join("sub").join("b.rs"), "todo!(); // another\n").unwrap();

        let out = GrepSearch
            .execute(serde_json::json!({"pattern": "todo!"}), &ctx(d))
            .await
            .unwrap();
        assert!(out.contains("a.rs:2: let x = todo!();"), "实际: {out}");
        assert!(out.contains("b.rs:1:"), "实际: {out}");
    }

    #[tokio::test]
    async fn respects_gitignore() {
        let d = temp_dir("gitignore");
        fs::write(d.join("keep.rs"), "needle here\n").unwrap();
        fs::write(d.join("ignored.rs"), "needle here too\n").unwrap();
        fs::write(d.join(".gitignore"), "ignored.rs\n").unwrap();

        let out = GrepSearch.execute(serde_json::json!({"pattern": "needle"}), &ctx(d)).await.unwrap();
        assert!(out.contains("keep.rs"), "实际: {out}");
        assert!(!out.contains("ignored.rs"), ".gitignore 文件不应出现在结果: {out}");
    }

    #[tokio::test]
    async fn invalid_regex_is_tool_error() {
        let d = temp_dir("badre");
        let err = GrepSearch
            .execute(serde_json::json!({"pattern": "(["}), &ctx(d))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("正则"), "实际: {err}");
    }

    #[tokio::test]
    async fn missing_pattern_is_error() {
        let d = temp_dir("nopattern");
        let err = GrepSearch.execute(serde_json::json!({}), &ctx(d)).await.unwrap_err();
        assert!(err.to_string().contains("pattern"), "实际: {err}");
    }

    #[tokio::test]
    async fn no_match_reports_cleanly() {
        let d = temp_dir("nomatch");
        fs::write(d.join("a.txt"), "hello\n").unwrap();
        let out = GrepSearch
            .execute(serde_json::json!({"pattern": "zzz-not-there"}), &ctx(d))
            .await
            .unwrap();
        assert!(out.contains("未找到匹配"), "实际: {out}");
    }

    #[tokio::test]
    async fn nonexistent_path_is_error() {
        let d = temp_dir("nopath");
        let err = GrepSearch
            .execute(serde_json::json!({"pattern": "x", "path": "does/not/exist"}), &ctx(d))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("不存在"), "实际: {err}");
    }

    #[tokio::test]
    async fn sensitive_files_are_skipped_in_directory_search() {
        let d = temp_dir("sensitive");
        fs::write(d.join(".env"), "needle=secret\n").unwrap();
        fs::write(d.join("ok.txt"), "needle here\n").unwrap();
        let out = GrepSearch.execute(serde_json::json!({"pattern": "needle"}), &ctx(d)).await.unwrap();
        assert!(out.contains("ok.txt"), "实际: {out}");
        assert!(!out.contains("secret"), "敏感文件内容不得出现在结果: {out}");
    }

    #[tokio::test]
    async fn path_outside_cwd_is_rejected_by_sandbox() {
        let d = temp_dir("escape");
        let err = GrepSearch
            .execute(serde_json::json!({"pattern": "x", "path": ".."}), &ctx(d))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("沙盒"), "实际: {err}");
    }

    #[test]
    fn is_read_only() {
        assert!(GrepSearch.read_only());
    }
}
