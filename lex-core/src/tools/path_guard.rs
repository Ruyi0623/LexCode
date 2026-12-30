//! 文件工具的路径沙盒:所有模型给出的路径必须落在工作目录内。
//!
//! 背景(审查 P0):此前 `resolve_path` 允许绝对路径与 `../` 越出工作目录,
//! 只读工具又是 Auto 放行,提示注入即可无确认读取 `~/.ssh/id_rsa` 并把内容
//! 作为 ToolResult 发给模型 Provider。本模块是工具层的硬边界:
//! - 读取/搜索:目标 canonicalize 后必须以 canonical 工作目录为前缀
//!   (符号链接指向目录外同样被拒);
//! - 写入:目标可能尚不存在,改为 canonicalize 最近的已存在祖先再拼剩余段,
//!   剩余段出现 `..` 直接拒绝;已存在目标(含符号链接)按 canonical 结果校验。
//! 敏感文件(.env、私钥等)的「升级为用户确认」在 security 层做,见
//! `security::execute_tool_call`;本模块只提供命名判定。

use crate::error::{LexError, Result};
use std::path::{Component, Path, PathBuf};

/// file_read 单文件读取上限(超出请用 grep_search 定位或分段处理)。
pub const MAX_READ_BYTES: u64 = 1024 * 1024;
/// file_write / file_edit 单次写入与编辑目标文件大小上限。
pub const MAX_WRITE_BYTES: usize = 5 * 1024 * 1024;

fn joined(cwd: &Path, raw: &str) -> Result<PathBuf> {
    if raw.trim().is_empty() {
        return Err(LexError::Tool("路径不能为空".into()));
    }
    let p = PathBuf::from(raw);
    Ok(if p.is_absolute() { p } else { cwd.join(p) })
}

fn canonical_root(cwd: &Path) -> Result<PathBuf> {
    cwd.canonicalize()
        .map_err(|e| LexError::Tool(format!("工作目录 {} 不可访问: {e}", cwd.display())))
}

fn outside_error(path: &Path, root: &Path) -> LexError {
    LexError::Tool(format!(
        "路径 {} 超出工作目录 {},已被沙盒拒绝(文件工具只能访问工作目录内的文件)",
        path.display(),
        root.display()
    ))
}

/// 读取/搜索用:解析并校验目标在工作目录内,返回 canonical 路径。
pub fn resolve_within(cwd: &Path, raw: &str) -> Result<PathBuf> {
    let target = joined(cwd, raw)?;
    let root = canonical_root(cwd)?;
    let canon = target.canonicalize().map_err(|e| {
        LexError::Tool(format!("路径 {} 不存在或不可访问: {e}", target.display()))
    })?;
    if !canon.starts_with(&root) {
        return Err(outside_error(&canon, &root));
    }
    Ok(canon)
}

/// 写入用:目标可尚不存在;校验其最终落点仍在工作目录内。
pub fn resolve_write_within(cwd: &Path, raw: &str) -> Result<PathBuf> {
    let target = joined(cwd, raw)?;
    let root = canonical_root(cwd)?;
    // 已存在(含符号链接):按 canonical 结果判定,链接指向目录外即拒绝
    if target.symlink_metadata().is_ok() {
        let canon = target.canonicalize().map_err(|e| {
            LexError::Tool(format!("路径 {} 不可访问: {e}", target.display()))
        })?;
        if !canon.starts_with(&root) {
            return Err(outside_error(&canon, &root));
        }
        return Ok(canon);
    }
    // 尚不存在:找最近的已存在祖先,canonical 后拼剩余段
    let mut ancestor: &Path = &target;
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match ancestor.parent() {
            Some(parent) => {
                // file_name() 对 .. 返回 None,必须按 components 取末段,
                // 否则 nope/../../evil.txt 的 .. 会被吞掉而误判为目录内
                match ancestor.components().next_back() {
                    Some(Component::Normal(name)) => suffix.push(name.to_os_string()),
                    Some(Component::ParentDir) => suffix.push("..".into()),
                    Some(Component::CurDir) => suffix.push(".".into()),
                    _ => {}
                }
                ancestor = parent;
                if ancestor.symlink_metadata().is_ok() {
                    break;
                }
            }
            None => {
                return Err(LexError::Tool(format!(
                    "路径 {} 无可解析的父目录",
                    target.display()
                )))
            }
        }
    }
    // 剩余段里出现 .. 意味着要靠未存在的中间目录回跳,落点不可静态确认,直接拒绝
    if suffix.iter().any(|s| s == "..") {
        return Err(LexError::Tool(format!(
            "路径 {} 含有指向未存在目录的 .. ,已被沙盒拒绝",
            target.display()
        )));
    }
    let canon_ancestor = ancestor.canonicalize().map_err(|e| {
        LexError::Tool(format!("路径 {} 不可访问: {e}", ancestor.display()))
    })?;
    if !canon_ancestor.starts_with(&root) {
        return Err(outside_error(&canon_ancestor, &root));
    }
    let mut out = canon_ancestor;
    for part in suffix.iter().rev() {
        if part != "." {
            out.push(part);
        }
    }
    Ok(out)
}

/// 敏感文件命名判定(大小写不敏感):命中即应在 security 层升级为用户确认,
/// grep_search 遍历时直接跳过。判定看路径的任一组成部分。
pub fn is_sensitive_path(path: &Path) -> bool {
    for comp in path.components() {
        let Component::Normal(os) = comp else { continue };
        let name = os.to_string_lossy().to_ascii_lowercase();
        if matches!(name.as_str(), ".ssh" | ".aws" | ".gnupg" | ".azure" | ".kube") {
            return true;
        }
        if name == ".env"
            || name.starts_with(".env.")
            || matches!(
                name.as_str(),
                ".npmrc" | ".netrc" | ".pypirc" | ".dockercfg" | "credentials"
            )
            || name.starts_with("credentials.")
            || ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"]
                .iter()
                .any(|p| name.starts_with(p))
        {
            return true;
        }
        if let Some(ext) = name.rsplit('.').next() {
            if name.contains('.')
                && matches!(
                    ext,
                    "pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "kdbx" | "ppk"
                )
            {
                return true;
            }
        }
    }
    false
}

/// 写入黑名单的工具层兜底(与 security 层规则相互独立,防符号链接绕过):
/// canonical 落点在 .git 内部、或文件名为 lex-code.toml 时拒绝。
pub fn ensure_write_allowed(path: &Path) -> Result<()> {
    for comp in path.components() {
        if let Component::Normal(os) = comp {
            if os.to_string_lossy().eq_ignore_ascii_case(".git") {
                return Err(LexError::Tool(format!(
                    "写入 {} 被拒绝:.git 内部路径受保护",
                    path.display()
                )));
            }
        }
    }
    if path
        .file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("lex-code.toml"))
    {
        return Err(LexError::Tool(
            "写入 lex-code.toml 被拒绝:产品配置只能走 /settings 写回".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lex-path-guard-test-{tag}"));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn resolve_within_allows_inside_and_rejects_escape() {
        let d = temp_dir("escape");
        fs::write(d.join("a.txt"), "x").unwrap();
        assert!(resolve_within(&d, "a.txt").is_ok());
        assert!(resolve_within(&d, ".").is_ok());
        // ../ 越界、绝对路径指向目录外都拒绝
        assert!(resolve_within(&d, "../a.txt").is_err());
        let outside = std::env::temp_dir().join("lex-path-guard-outside.txt");
        fs::write(&outside, "secret").unwrap();
        assert!(resolve_within(&d, outside.to_str().unwrap()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_within_rejects_symlink_escape() {
        let d = temp_dir("symlink");
        let outside = std::env::temp_dir().join("lex-path-guard-link-target.txt");
        fs::write(&outside, "secret").unwrap();
        std::os::unix::fs::symlink(&outside, d.join("link.txt")).unwrap();
        assert!(resolve_within(&d, "link.txt").is_err());
        assert!(resolve_write_within(&d, "link.txt").is_err());
    }

    #[test]
    fn resolve_write_within_allows_new_nested_and_rejects_escape() {
        let d = temp_dir("write");
        let p = resolve_write_within(&d, "sub/dir/new.txt").unwrap();
        assert!(p.starts_with(d.canonicalize().unwrap()));
        assert!(p.ends_with("new.txt"));
        assert!(resolve_write_within(&d, "../evil.txt").is_err());
        assert!(resolve_write_within(&d, "nope/../../evil.txt").is_err());
    }

    #[test]
    fn sensitive_names_are_detected() {
        for p in [
            ".env",
            "config/.env.local",
            "keys/id_rsa",
            "id_ed25519.pub",
            "certs/server.pem",
            "app.keystore",
            ".aws/credentials",
            "home/.ssh/config",
            ".npmrc",
        ] {
            assert!(is_sensitive_path(Path::new(p)), "应判敏感: {p}");
        }
        for p in ["src/main.rs", "env.example.md", "keyboard.rs", "monkey.txt"] {
            assert!(!is_sensitive_path(Path::new(p)), "误判敏感: {p}");
        }
    }

    #[test]
    fn write_blacklist_catches_git_and_config() {
        assert!(ensure_write_allowed(Path::new("/repo/.git/config")).is_err());
        assert!(ensure_write_allowed(Path::new("/repo/lex-code.toml")).is_err());
        assert!(ensure_write_allowed(Path::new("/repo/.github/workflows/ci.yml")).is_ok());
        assert!(ensure_write_allowed(Path::new("/repo/src/main.rs")).is_ok());
    }
}
