# 安全策略

## 报告漏洞

如发现安全问题(尤其是权限沙盒绕过、凭证泄露、提示注入放大面),请不要公开开 Issue,
优先通过 GitHub 的 Private vulnerability reporting(Security → Report a vulnerability)私下报告;
若该入口不可用,请通过仓库主页的联系方式联系维护者。

报告请尽量包含:影响版本/提交、复现步骤、预期与实际行为。

## 安全模型要点

- 文件工具只能访问工作目录内路径(canonicalize 沙盒);敏感文件读取需用户确认
- 目录内 `lex-code.toml` / `AGENTS.md` / 系统提示词文件首次加载或变更后需信任确认
- `base_url` 强制 https(http 仅回环);API Key 只从环境变量读取,不进配置文件,
  且不传给 `bash_exec` 子进程
- 三级权限(Forbidden / Confirm / Auto)内置规则不可被用户配置移除

## 支持范围

项目处于 0.1.x 阶段,仅最新 main 分支接受安全修复。
