<div align="center">

<img src="docs/assets/icon.png" width="180" alt="Lex Code 图标:黑色圆角底上的白色衬线字母 L 与代码括号">

# Lex Code

**类 Claude Code 的终端编程 Agent,用 Rust 从零实现。**

可插拔多 Provider(Anthropic 格式 + OpenAI 兼容格式)· DeepSeek 前缀缓存优化 · 三级权限沙盒

![Rust](https://img.shields.io/badge/Rust-stable-dea584?logo=rust&logoColor=white)
![platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-blue)
![UI](https://img.shields.io/badge/UI-%E4%B8%AD%E6%96%87%E4%BC%98%E5%85%88-3b82f6)

</div>

单一 Agent Loop 驱动模型↔工具循环,全链路 SSE 流式渲染思考、正文与工具调用;只改配置即可在 Claude 端点与 DeepSeek 等 OpenAI 兼容端点之间切换,并针对 DeepSeek 做了前缀缓存一致性校验与命中率遥测(实测命中率可达 97%)。

## 功能特性

- **可插拔双格式 Provider** — `anthropic` 与 `openai` 两套 adapter,均 SSE 流式;429/500/503 自动退避重试,错误带语义提示(401 认证失败 / 402 余额不足 / 429 限速…)。
- **DeepSeek 前缀缓存优化** — 每轮字节级比对 system / tools / messages 前缀,破坏缓存的情况记 warning 与遥测;命中率每轮显示。
- **三级权限沙盒** — Auto / Confirm / Forbidden 逐级放行,高危操作硬拦截且用户配置不可静默移除,权限检查内置于工具执行路径不可绕过。
- **内置 7 个工具** — `file_read` / `file_edit` / `file_write` / `bash_exec` / `grep_search` / `todo_write` / `spawn_subagent`。
- **子 agent 派生** — 独立上下文的完整 AgentLoop,权限继承父级、深度硬上限 2 层、每轮数量受预算约束,只回结构化摘要。
- **AGENTS.md 项目指引** — 会话启动时自动注入项目根 `AGENTS.md`。
- **上下文自动压缩** — 超过 `context.limit × 0.8` 触发历史摘要压缩(会话内一次),`/compact` 手动触发不受限。
- **双形态界面** — ratatui 全屏 TUI 与纯文本 REPL,中文优先,非 TTY 自动降级。

## 界面预览

![TUI 主界面](docs/assets/tui-main.svg)
![权限确认弹层](docs/assets/tui-confirm.svg)
![设置页](docs/assets/tui-settings.svg)

## 构建

```bash
cargo build --release -p lex-cli   # 产物:target/release/lex-code(.exe)
cargo test --workspace             # 全量测试(含真实抓包/mock 回归)
```

系统提示词文件 `assets/coding-agent-system-prompt.md` 按顺序查找:配置 `system_prompt_path` → `<工作目录>/assets/` → `<可执行文件目录>/assets/`;对 release 二进制冒烟时需把该文件复制到 exe 旁。

## 快速开始

**1. 配置 API Key(只从环境变量读取,配置文件不放凭证)**

```bash
export LEX_ANTHROPIC_API_KEY=sk-...   # Anthropic 格式端点
# 或
export LEX_OPENAI_API_KEY=sk-...      # OpenAI 兼容端点(如 DeepSeek)
```

**2. 在项目根目录写 `lex-code.toml`**(最少只需 base_url + model,两者必须显式提供)

```toml
provider = "anthropic"          # 或 "openai"
[anthropic]                     # openai 时改 [openai]
base_url = "https://api.anthropic.com"   # DeepSeek: https://api.deepseek.com
model = "claude-sonnet-4-5"              # DeepSeek: deepseek-chat
```

配置优先级:环境变量(`LEX_*`)> 项目级 `lex-code.toml` > 内置默认。其余字段(max_tokens、thinking、shell、context、security 等)见源码 `lex-core/src/config` 与 `/settings` 设置页。

**3. 运行**

```bash
lex-code 修复 tests/foo.rs 里的失败用例   # 一次性任务
lex-code                                  # 交互模式(默认全屏 TUI)
lex-code --plain                          # 强制纯文本 REPL
lex-code -C D:/my/project 梳理项目结构     # 指定工作目录
```

常用按键:`Enter` 提交 · `/` 斜杠命令补全 · `PageUp/PageDown`/滚轮回看 · `Ctrl+C` 打断本轮/空闲退出 · 确认弹层 `y`/`n`/`Esc`。

## 斜杠命令

| 命令 | 作用 |
| --- | --- |
| `/settings` | 设置页:TUI 可编辑并写回 `lex-code.toml` 热生效(REPL 只读快照) |
| `/compact` | 手动触发历史压缩 |
| `/init` | 驱动模型生成 / 完善项目 `AGENTS.md` |

## 安全模型(三级权限)

- **Auto**:只读工具(`file_read` / `grep_search` / `todo_write`)直接放行
- **Confirm**:写文件、执行命令,弹层展示命令原文或 diff 后确认
- **Forbidden**:硬拦截,不接受任何确认(删 `.git`、`git push --force`、`rm -rf` 高危目标、敏感文件外发等)

要点:文件工具只能访问工作目录内路径(绝对路径、`../`、外指符号链接一律拒绝);敏感文件(`.env*`、`id_rsa*`、`*.pem`、`.ssh/` 等)只读也升级为 Confirm;新目录首次运行需信任确认(展示 `base_url`,脚本/CI 可设 `LEX_TRUST_WORKSPACE=1`);`base_url` 强制 https(本地调试除外);`bash_exec` 子进程不继承 API Key 环境变量。`[security]` 三段正则只能追加规则,不能移除内置规则。

## 日志与测试

日志写 stderr(TUI 模式写 `%TEMP%/lex-code-tui.log`),级别:`LEX_LOG` > `RUST_LOG` > 默认 `warn`。流式解析改动须跑 `lex-core/tests/sse_replay.rs` 与 `openai_sse_mock.rs`;真实 API 冒烟见 [`examples/smoke/README.md`](examples/smoke/README.md)。

## 许可证

[MIT](LICENSE) © 2026 Ruyi
