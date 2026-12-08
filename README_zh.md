# OpenCode Grok Proxy

**[English](README.md)**

在 OpenCode 中使用统一版 Grok 2.x 原生 agent-host，支持流式回复、工具调用、自动配置连接和更新模型列表。

本项目为独立项目，并非 OpenCode 或 xAI 官方项目，不保证始终兼容 agent-host 的后续变更。

## 快速开始

### 1. 安装并登录 Grok CLI

按官方 [Grok CLI 参考](https://docs.grok.com/build/cli/reference) 安装统一版 Grok 2.x。将 `grok` 放在 `PATH` 中，或通过 `--grok-agent` 参数指定路径。

1. 运行 `grok --version`，确认安装成功。
2. 运行 `grok login`，在代理外完成登录。
3. 运行 `grok whoami`，确认登录状态。

代理仅使用上游公布的 `cached_token` 或 `xai.api_key` 认证方式；`_meta.defaultAuthMethodId` 指定已公布的安全方式时优先采用。交互登录或 API key 配置需在代理外完成。代理不会启动 `grok.com` 或 `oidc` 认证；上游仅公布这些方式时，代理拒绝继续。

代理与 Grok CLI 使用相同系统用户和用户主目录。

### 2. 准备代理

从仓库 Releases 中的 `grok-proxy-YYYY-MMDD` 条目下载对应平台的包：Linux/macOS 为 `.tar.gz`，Windows 为 `.zip`。

支持 Windows amd64、macOS arm64（macOS 14 及以上）、Linux arm64 和 amd64。

GitHub Actions 的 Debug 产物 ZIP 内直接包含可执行文件，不再嵌套压缩包。macOS/Linux 解压后运行 `chmod +x ./grok-proxy`。

macOS 若提示 Apple 无法验证该文件是否包含恶意软件，请先确认文件来源可信，再移除该文件的下载隔离标记。在可执行文件所在目录运行：

```bash
xattr -d com.apple.quarantine ./grok-proxy
```

### 3. 启动代理

在可执行文件所在目录运行：

macOS / Linux：

```bash
./grok-proxy --workspace "$PWD"
```

Windows PowerShell：

```powershell
.\grok-proxy.exe --workspace .
```

上述命令将当前目录作为项目目录，也可将 `--workspace` 的值改为目标项目的绝对路径。省略时默认使用当前目录。代理不会自动授予目录信任。

默认监听 `127.0.0.1:32124`。保持终端运行，按 `Ctrl-C` 停止代理。

### 4. 在 OpenCode 选择模型

1. 在 OpenCode 中打开 `/models`。
2. 选择 `grok-proxy` provider 下上游公布的模型。

连接地址和模型列表自动写入配置，无需执行 `/connect`。列表未更新时执行 `/reload`。

## 模型与配置

代理启动时通过 `cursor/list_available_models` 获取结构化模型目录，此后每小时刷新一次。目录发现不覆盖原生配置的模型；聊天会话使用客户端选择的模型。首次成功获取并发布前，API 模型列表为空。刷新失败时保留上次结果，不虚构回退模型；列表未变化时不重写配置。

支持 OpenCode V1 和 V2。请将要使用的 `opencode` 命令放在 `PATH` 中，以便自动配置。版本识别失败时代理报错退出。切换 OpenCode 安装后需重启代理。

每轮用户对话前，代理从当前模型 `modelState` 元数据的 `totalContextTokens` 和 `contextWindows` 中选择最大的正整数容量，通过 `session/set_model` 的 `_meta.contextWindow` 提交。响应中的 `contextWindow` 是会话选择，优先于目录默认值 `totalContextTokens`；仅在未返回会话选择时使用默认值，实际容量必须与请求一致。不固定为 1M，也不回退到旧版上下文配置选项。已接受的容量会更新 OpenCode 的上下文限制，显式输出限制保持不变。未公布容量时保持未知，除非协议上下文更新提供该信息。V1 的上下文限制为 `0` 时表示未知。

同步保留注释、其他 provider、默认模型及已有模型的自定义设置，不自动删除旧模型。修改已有文件前生成 `.grok-proxy-*.bak` 备份。

配置目录按以下顺序选择：

1. `OPENCODE_CONFIG_DIR`
2. `$XDG_CONFIG_HOME/opencode`
3. `~/.config/opencode`（默认）

优先更新目录内已有的 `opencode.jsonc`，其次为 `opencode.json`；均不存在时创建 `opencode.jsonc`。

## 使用选项

查看参数（也可用 `-h`）：

```bash
./grok-proxy --help
```

Windows 使用 `.\grok-proxy.exe --help`。

`--version` 显示 `0.3.N+<SHA 前 7 位>`，`N` 为引入 `0.3` 版本系列后影响 `grok-proxy/` 的提交数。同一提交重复构建不递增。

| 参数 | 用途 | 默认值 |
| --- | --- | --- |
| `--host` | 监听地址 | `127.0.0.1` |
| `--port` | 监听端口 | `32124` |
| `--password` | 设置访问密码，允许其他电脑访问时必填 | 未设置 |
| `--workspace` | 默认项目目录 | 当前目录 |
| `--grok-agent` | 统一版 Grok 2.x CLI 路径 | `grok` |
| `--timeout-secs` | 回复超时秒数 | `300` |
| `--log <PATH>` | 向指定文件追加运行日志，保留终端输出 | 未设置 |
| `--load-skills` | 加载 `AGENTS.md` 中的项目指令 | 关闭 |
| `--allow-grok-tools` | 在 Build 模式下自动批准原生工具权限请求 | 关闭 |

修改默认项目目录时，用新的 `--workspace` 值重启代理。

原生启动命令形式为 `grok --cwd <workspace> --no-memory agent --no-leader --model <ID> stdio`。未设置 `--allow-grok-tools` 时，代理还添加 `--disable-web-search`。代理不设置原生工具白名单。

未设置 `--log` 时，代理日志仅输出到标准错误。原生子进程设置 `GROK_DEBUG_LOG=0` 和 `GROK_CRASH_HANDLER=0`，并移除继承的 `GROK_LOG_FILE`、`GROK_LOG_SAMPLING`、`GROK_HOOKS_LOG`、`GROK_INPUT_LOG` 和 `GROK_TRACK_HEADLESS`。原生 daemon 仍自行管理 `$GROK_HOME/agent-host/daemon-logs/` 下的日志，通常为 `~/.grok/agent-host/daemon-logs/`；按上游默认行为处理，不受代理 `--log` 控制。不删除已有日志，原生会话持久化也不受影响。

## HTTP 接口

| 方法 | 路径 | 用途 |
| --- | --- | --- |
| GET | `/health` | 健康检查 |
| GET | `/v1/models` | 模型列表 |
| POST | `/v1/chat/completions` | 流式或非流式聊天 |

- 也支持省略 `/v1` 前缀。
- 设置 `--password` 后，API 请求需携带 `Authorization: Bearer <password>`；`/health` 无需认证。
- 仅支持文本输入和单条回复（`n=1`），暂不支持图片、音频、采样参数和 token 预算设置。
- 思考内容通过 `reasoning_content` 返回；有数据时，token 用量来自原生 ACP `_meta.usage`。其中 `inputTokens` 已包含缓存 token，代理不会再次相加。缺失计数保持未知，不补零；不完整统计通过 `grok_proxy.usage_is_incomplete` 标记。
- 协议上下文快照可能滞后，单独放在 `usage.grok_proxy` 中，不作为实测单轮消耗。代理不读取上游会话 SQLite 文件，也不虚构费用。OpenCode 按配置模型单价计算的估算不代表上游账单。
- 上游结构化错误的 RPC 错误码保留在 `error.upstream_code`，数据保留在 `error.details`。
- 需要延续会话时，发送 `x-opencode-session-id`；没有该头时兼容旧版 `X-Session-Id`。两者均未提供时，请求独立处理。
- API 客户端可通过 `x-opencode-directory` 提供绝对路径，覆盖默认目录，支持 UTF-8 百分号编码。其他目录可能需要原生目录信任确认。
- 模型实际可用性取决于 Grok 账号权限和额度。

## 工具与模式

OpenCode 执行客户端提供的工具，并控制参数校验、执行权限和重试。原生 agent-host 工具仍可能直接修改文件或执行命令，OpenCode 权限不覆盖这些操作。代理不限制原生工具目录，也不提供沙箱。

代理默认拒绝原生内置工具的权限请求。无需请求权限就执行的内置工具不受此处理器控制。启动时添加 `--allow-grok-tools`，可在 Build 模式下自动批准原生权限请求，允许原生文件修改和命令执行绕过 OpenCode 权限检查。该选项不适用于 Plan 模式和空回复恢复，也不改变 OpenCode 管理的工具权限。

对话可以跨轮次延续，并在代理重启后恢复。无法恢复时，代理使用 OpenCode 提供的上下文创建新会话。

会话关联数据保存在所选 OpenCode 配置目录下的 `grok-proxy/sessions.db`。超过 90 天未使用的记录会自动清理，跳过正在处理请求和等待工具结果的会话。会话恢复不保证模型端缓存命中。

在 OpenCode 中切换 Plan / Build，代理从内置 agent 的初始 system 指令及后续 `<system-update>` 消息解析模式，最新模式更新优先于初始指令，再通过 `session/set_mode` 分别映射到原生 `plan` / `default`，并要求上游已公布所请求的模式。模式更新与用户历史分开处理，切换模式不重放旧轮次。该路径已用 OpenCode 2.4.3 验证；其他版本或自定义 agent 指令需另行验证。

Plan 和 Build 模式均按 `tool_choice` 转发声明的工具，由 OpenCode 控制执行权限。MCP bridge 统一负责 `tools/list` 和 `tools/call` 的工具查找；工具不存在时返回标准 MCP `-32602` 错误，不再作第二次权限判断。ACP 只关联已接入的 `opencode` server、活跃轮次、会话和调用 ID，不再维护另一份工具目录。MCP 调用不会进入原生工具自动批准分支。OpenCode 允许时，Plan 可通过桥接命令工具查看 Git 历史，也可写入计划文件。

## 空回复恢复

上游正常结束但只有思考、没有正文，且未观测到工具活动时，代理在原对话中最多请求一次最终回答。不会重放原任务、自动切换模型或延长原请求超时；补答仍为空则报错。上游明确拒绝时不会重试。

## 许可

[GPL-3.0-only](LICENSE)。
