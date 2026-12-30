//! 不可信工作目录的信任确认(审查 P0)。
//!
//! 背景:此前在任意目录启动 lex-code 都会无条件信任该目录的 `lex-code.toml`
//! (其中 `base_url` 决定 API Key 发往何处)与 `AGENTS.md`(注入系统提示词),
//! 克隆一个恶意仓库直接运行即可泄露 Key / 被提示注入。
//!
//! 机制:对目录内三份「能改变产品行为」的文件(lex-code.toml、AGENTS.md、
//! assets/coding-agent-system-prompt.md)计算内容指纹,与用户配置目录中记录的
//! 已信任指纹比对;首次出现或内容变更都需要用户在终端显式确认,确认后记录。
//! 指纹用 FNV-1a 64(仅作变更检测,非密码学用途;攻击者本就能改这些文件,
//! 防的是「用户没注意到内容变了」)。
//! 脚本/CI 场景可用环境变量 `LEX_TRUST_WORKSPACE=1` 显式声明信任当前目录。

use std::path::{Path, PathBuf};

/// 参与信任指纹的目录内文件(相对工作目录)。
const TRUSTED_INPUTS: &[&str] = &[
    "lex-code.toml",
    "AGENTS.md",
    "assets/coding-agent-system-prompt.md",
];

#[derive(Debug, Clone)]
pub struct TrustAssessment {
    /// 是否需要用户确认后才能继续启动。
    pub needs_confirmation: bool,
    /// 给用户看的说明(哪些文件存在、base_url 指向哪里等)。
    pub reasons: Vec<String>,
    /// 当前指纹;确认后写入记录。
    pub fingerprint: String,
}

fn fnv1a(bytes: &[u8], mut hash: u64) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 目录信任指纹:canonical 路径 + 三份输入文件的内容(缺失记为标记)。
pub fn fingerprint(cwd: &Path) -> String {
    let canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let mut hash = fnv1a(canon.to_string_lossy().as_bytes(), 0xcbf2_9ce4_8422_2325);
    for rel in TRUSTED_INPUTS {
        hash = fnv1a(rel.as_bytes(), hash);
        match std::fs::read(cwd.join(rel)) {
            Ok(bytes) => hash = fnv1a(&bytes, hash),
            Err(_) => hash = fnv1a(b"<absent>", hash),
        }
    }
    format!("{hash:016x}")
}

fn trust_store_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("lex-code").join("trusted-dirs.txt"))
}

fn recorded_fingerprint(cwd: &Path) -> Option<String> {
    let canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let text = std::fs::read_to_string(trust_store_path()?).ok()?;
    for line in text.lines() {
        if let Some((path, fp)) = line.rsplit_once('\t') {
            if Path::new(path) == canon {
                return Some(fp.trim().to_string());
            }
        }
    }
    None
}

/// 记录当前目录为已信任(用户确认后、或 /settings 写回配置后调用)。
pub fn record_trust(cwd: &Path) -> std::io::Result<()> {
    let Some(store) = trust_store_path() else {
        return Ok(()); // 无配置目录时静默跳过,下次启动再确认
    };
    if let Some(parent) = store.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let fp = fingerprint(cwd);
    let mut lines: Vec<String> = std::fs::read_to_string(&store)
        .unwrap_or_default()
        .lines()
        .filter(|l| {
            match l.rsplit_once('\t') {
                Some((path, _)) => Path::new(path) != canon,
                None => true,
            }
        })
        .map(str::to_string)
        .collect();
    lines.push(format!("{}\t{fp}", canon.display()));
    std::fs::write(&store, lines.join("\n") + "\n")
}

/// 从 lex-code.toml 原文中粗提取 base_url 行(仅供确认界面展示,不做解析信任)。
fn base_url_hints(cwd: &Path) -> Vec<String> {
    let Ok(raw) = std::fs::read_to_string(cwd.join("lex-code.toml")) else {
        return Vec::new();
    };
    raw.lines()
        .map(str::trim)
        .filter(|l| l.starts_with("base_url"))
        .map(|l| format!("lex-code.toml 中的 {l}(API Key 将发往该地址)"))
        .collect()
}

/// 评估当前目录是否需要信任确认。三份输入文件都不存在时无需确认
/// (没有可被利用的目录内配置;缺 base_url 的报错由 Config::load 负责)。
pub fn assess(cwd: &Path) -> TrustAssessment {
    let fp = fingerprint(cwd);
    let present: Vec<&str> = TRUSTED_INPUTS
        .iter()
        .copied()
        .filter(|rel| cwd.join(rel).is_file())
        .collect();
    if present.is_empty() {
        return TrustAssessment { needs_confirmation: false, reasons: vec![], fingerprint: fp };
    }
    if std::env::var("LEX_TRUST_WORKSPACE").is_ok_and(|v| v.trim() == "1") {
        return TrustAssessment { needs_confirmation: false, reasons: vec![], fingerprint: fp };
    }
    if recorded_fingerprint(cwd).as_deref() == Some(fp.as_str()) {
        return TrustAssessment { needs_confirmation: false, reasons: vec![], fingerprint: fp };
    }
    let mut reasons: Vec<String> = present
        .iter()
        .map(|rel| match *rel {
            "lex-code.toml" => "lex-code.toml:决定 provider / base_url / 权限规则".to_string(),
            "AGENTS.md" => "AGENTS.md:将被注入系统提示词".to_string(),
            _ => format!("{rel}:将被用作系统提示词"),
        })
        .collect();
    reasons.extend(base_url_hints(cwd));
    TrustAssessment { needs_confirmation: true, reasons, fingerprint: fp }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lex-trust-test-{tag}"));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn empty_dir_needs_no_confirmation() {
        let d = temp_dir("empty");
        assert!(!assess(&d).needs_confirmation);
    }

    #[test]
    fn untrusted_config_needs_confirmation_with_base_url_hint() {
        let d = temp_dir("untrusted");
        fs::write(
            d.join("lex-code.toml"),
            "[anthropic]\nbase_url = \"https://example.invalid\"\nmodel = \"m\"\n",
        )
        .unwrap();
        let a = assess(&d);
        assert!(a.needs_confirmation);
        assert!(a.reasons.iter().any(|r| r.contains("example.invalid")), "实际: {:?}", a.reasons);
    }

    #[test]
    fn fingerprint_changes_when_inputs_change() {
        let d = temp_dir("fp");
        fs::write(d.join("AGENTS.md"), "v1").unwrap();
        let fp1 = fingerprint(&d);
        fs::write(d.join("AGENTS.md"), "v2").unwrap();
        assert_ne!(fp1, fingerprint(&d));
    }
}
