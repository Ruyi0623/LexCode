# Changelog

## Unreleased

### 安全

- 文件工具路径沙盒:只能访问工作目录内路径,敏感文件读取升级为用户确认,
  `file_read`/`grep_search` 增加大小与行长上限
- 不可信目录信任确认:`lex-code.toml` / `AGENTS.md` / 系统提示词文件首次或
  变更后需确认;`base_url` 强制 https(http 仅回环)
- `bash_exec` 子进程不再继承 API Key 环境变量,输出流边读边截
- 权限规则收紧:force refspec、分拆标志 rm、find -delete、dd/mkfs、
  PowerShell/cmd 递归删除;用户 auto 规则不再覆盖命令链

### 工程

- 新增 CI(三平台 test + clippy + fmt)与 Dependabot
- 移除入库的个人 `.cargo/config.toml` target-dir
- `docs_consistency` 测试在全新克隆(无 AGENTS.md/CLAUDE.md)时跳过
- 系统提示词内嵌进二进制,外部文件缺失时自动回落
