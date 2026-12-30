# 贡献指南

## 本地开发

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
cargo fmt --all
```

全新克隆即可跑通测试:根目录 `AGENTS.md` / `CLAUDE.md` 为本地文件(不入库),
不存在时相关一致性测试自动跳过。

> Windows 注意:若仓库路径含非 ASCII 字符且使用 GNU 工具链,dlltool 可能报错。
> 请在**本地**设置 `CARGO_TARGET_DIR` 到纯 ASCII 路径,或在本地
> `.cargo/config.toml` 写 `target-dir`(该文件不要提交,个人路径会破坏跨平台构建)。

## 提交约定

- 使用 Conventional Commits(`feat:` / `fix:` / `docs:` 等)
- 涉及权限/沙盒/信任机制的改动请附带回归测试,并在 PR 描述中说明威胁模型变化
- 不要提交 `lex-code.toml`、`.env*`、私钥等本地配置与凭证(已在 `.gitignore` 中)
