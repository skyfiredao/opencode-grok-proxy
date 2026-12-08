# OpenCode Grok Proxy

**[中文版](README_zh.md)**

Use unified Grok 2.x native agent-host in OpenCode with streaming replies, tools, automatic connection setup and model-list updates.

This is an independent project, not an official OpenCode or xAI project. Compatibility with future agent-host changes is not guaranteed.

## Quick start

### 1. Install and log in to Grok CLI

Follow the official [Grok CLI reference](https://docs.grok.com/build/cli/reference) to install unified Grok 2.x. Keep `grok` on `PATH`, or provide its path with `--grok-agent`.

1. Run `grok --version` to check the installation.
2. Run `grok login` to sign in outside the proxy.
3. Run `grok whoami` to check your login status.

The proxy only uses advertised `cached_token` or `xai.api_key` authentication, honoring `_meta.defaultAuthMethodId` when it names an advertised safe method. Complete interactive login or API-key configuration separately. The proxy never starts `grok.com` or `oidc` authentication; an agent advertising only those methods fails closed.

Run the proxy under the same OS user and home directory as Grok CLI.

### 2. Prepare the proxy

Download your platform's package from a `grok-proxy-YYYY-MMDD` entry in the repository's Releases: `.tar.gz` for Linux/macOS, `.zip` for Windows.

Supported platforms: Windows amd64, macOS arm64 (macOS 14 or newer), Linux arm64, and Linux amd64.

Debug builds from GitHub Actions contain the executable directly inside the artifact ZIP, with no nested archive. After extracting it on macOS/Linux, run `chmod +x ./grok-proxy`.

On macOS, if Apple cannot verify the executable is free of malware, confirm its source is trusted before removing its quarantine attribute. Run from the directory containing the executable:

```bash
xattr -d com.apple.quarantine ./grok-proxy
```

### 3. Start the proxy

Run from the directory containing the executable:

macOS / Linux:

```bash
./grok-proxy --workspace "$PWD"
```

Windows PowerShell:

```powershell
.\grok-proxy.exe --workspace .
```

These commands use the current directory as the project workspace. Replace the `--workspace` value with your project's absolute path if needed. If omitted, the workspace defaults to the current directory. The proxy does not automatically grant workspace trust.

The default address is `127.0.0.1:32124`. Keep the terminal open; press `Ctrl-C` to stop the proxy.

### 4. Select a model in OpenCode

1. Open `/models` in OpenCode.
2. Select an advertised model under the `grok-proxy` provider.

The endpoint and model list are configured automatically; no `/connect` step is needed. Run `/reload` if the list has not updated.

## Models and configuration

The proxy fetches the structured catalog through `cursor/list_available_models` on startup and every hour afterward. Discovery does not override the native configured model. Chat sessions use the model selected by the client. The API model list stays empty until the first successful fetch and publication. Failed refreshes keep the previous result; no fallback models are invented. Unchanged lists do not rewrite configuration.

OpenCode V1 and V2 are supported. Keep the intended `opencode` command on `PATH` for automatic configuration. If version detection fails, the proxy exits with an error. Restart the proxy after switching OpenCode installations.

Before each user turn, the proxy selects the largest positive integer capacity in the current model's `modelState` metadata: `totalContextTokens` and `contextWindows`. It sends that value through `session/set_model` with `_meta.contextWindow`. In the response, `contextWindow` is the session selection and takes precedence over the catalog default `totalContextTokens`; the default is used only when the selection is absent. The effective capacity must match the request. There is no fixed 1M limit or legacy context-option fallback. The accepted capacity updates OpenCode's context limit; explicit output limits remain unchanged. If no capacity is advertised, it remains unknown unless a protocol context update supplies it. In V1, a context limit of `0` means unknown.

Synchronization preserves comments, other providers, the default model, and existing model customizations. It does not delete old models. Existing files receive a `.grok-proxy-*.bak` backup before changes.

The configuration directory is selected in this order:

1. `OPENCODE_CONFIG_DIR`
2. `$XDG_CONFIG_HOME/opencode`
3. `~/.config/opencode` (default)

An existing `opencode.jsonc` takes priority over `opencode.json`. If neither exists, the proxy creates `opencode.jsonc`.

## Usage options

View options (`-h` also works):

```bash
./grok-proxy --help
```

On Windows, use `.\grok-proxy.exe --help`.

`--version` shows `0.3.N+<SHA7>`, where `N` counts commits affecting `grok-proxy/` since the `0.3` version series was introduced. Rebuilding the same commit does not increment it.

| Option | Purpose | Default |
| --- | --- | --- |
| `--host` | Listen address | `127.0.0.1` |
| `--port` | Listen port | `32124` |
| `--password` | Set an access password; required for access from other computers | Not set |
| `--workspace` | Default project directory | Current directory |
| `--grok-agent` | Unified Grok 2.x CLI path | `grok` |
| `--timeout-secs` | Reply timeout in seconds | `300` |
| `--log <PATH>` | Append runtime logs to this file; stderr remains enabled | Not set |
| `--load-skills` | Load project instructions from `AGENTS.md` | Off |
| `--allow-grok-tools` | Automatically approve native tool permission requests in Build mode | Off |

To change the default project directory, restart the proxy with another `--workspace` value.

The native command shape is `grok --cwd <workspace> --no-memory agent --no-leader --model <ID> stdio`. Without `--allow-grok-tools`, the proxy also adds `--disable-web-search`. It does not impose a native tool allowlist.

Without `--log`, proxy logs go only to stderr. Native child processes receive `GROK_DEBUG_LOG=0` and `GROK_CRASH_HANDLER=0`; inherited `GROK_LOG_FILE`, `GROK_LOG_SAMPLING`, `GROK_HOOKS_LOG`, `GROK_INPUT_LOG` and `GROK_TRACK_HEADLESS` are removed. The native daemon still manages its own logs under `$GROK_HOME/agent-host/daemon-logs/` (normally `~/.grok/agent-host/daemon-logs/`); these follow upstream behavior and are independent of proxy `--log`. Existing log files are not deleted. Native session persistence is also unaffected.

## HTTP interface

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/health` | Health check |
| GET | `/v1/models` | Model list |
| POST | `/v1/chat/completions` | Streaming or non-streaming chat |

- The `/v1` prefix can be omitted.
- When `--password` is set, API requests require `Authorization: Bearer <password>`. `/health` remains public.
- Only text input and a single response (`n=1`) are supported. Images, audio, sampling parameters, and token-budget settings are not supported.
- Reasoning is returned as `reasoning_content`; native ACP `_meta.usage` supplies token usage when available. Its `inputTokens` already includes cache tokens, so the proxy does not add cache counts again. Missing counters remain unknown, not zero; incomplete usage is marked with `grok_proxy.usage_is_incomplete`.
- Protocol context snapshots may lag and appear separately under `usage.grok_proxy`, not as measured turn consumption. The proxy does not read upstream session SQLite files or fabricate costs. Any OpenCode estimate from configured model rates is not an upstream bill.
- Structured upstream errors retain their RPC code in `error.upstream_code` and data in `error.details`.
- For session continuity, send `x-opencode-session-id`, or legacy `X-Session-Id` if the preferred header is absent. Requests without either header are independent.
- API clients can override the default directory with an absolute path in `x-opencode-directory`; UTF-8 percent-encoding is supported. A different directory may require native workspace trust approval.
- Model availability depends on your Grok account permissions and quota.

## Tools and modes

OpenCode executes client-provided tools and controls their argument validation, permissions and retries. Native agent-host tools may still modify files or run commands directly; OpenCode permissions do not cover those operations. The proxy does not restrict the native tool catalog or provide a sandbox.

By default, the proxy rejects permission requests for native built-in tools. Built-ins that execute without asking are not controlled by this handler. Start with `--allow-grok-tools` to approve native permission requests automatically in Build mode. This permits native file changes and command execution without OpenCode permission checks. The option does not apply in Plan mode or during empty-reply recovery, and does not change OpenCode-managed tool permissions.

Conversations continue across turns and can resume after a proxy restart. If recovery is unavailable, the proxy starts a new session with the context supplied by OpenCode.

Session associations are saved in `grok-proxy/sessions.db` under the selected OpenCode configuration directory. Records unused for more than 90 days are cleaned automatically, excluding active requests and pending tools. Recovery does not guarantee model-side cache hits.

Switch Plan / Build in OpenCode. The proxy resolves the built-in agent's initial system instructions and subsequent `<system-update>` messages; the latest mode update takes precedence over the initial instructions. It maps Plan / Build to native `plan` / `default` through `session/set_mode` and requires the requested mode to be advertised. Mode updates are kept separate from user history so switching modes does not replay old conversation turns. This path is verified with OpenCode 2.4.3; other versions or custom agent instructions require separate verification.

In both Plan and Build, the proxy forwards the declared tools subject to `tool_choice`; OpenCode controls their execution permissions. The MCP bridge owns `tools/list` and tool lookup for `tools/call`; unknown tools return the standard MCP `-32602` error, not a second permission decision. ACP only correlates the attached `opencode` server, active turn, session and call ID, without maintaining another tool catalog. MCP calls never fall through to native-tool auto-approval. Plan can inspect Git history through bridged command tools and write plan files when OpenCode permits it.

## Empty-reply recovery

If the upstream turn ends normally with reasoning but no reply text, and no tool activity was observed, the proxy requests a final answer once in the same conversation. It does not replay the original task, switch models automatically, or extend the original request timeout. Another empty reply returns an error. Genuine refusals are never retried.

## License

[GPL-3.0-only](LICENSE).
