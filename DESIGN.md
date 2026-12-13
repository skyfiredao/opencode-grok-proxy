# Grok Proxy design

## Scope

Grok Proxy connects a local OpenCode client to unified Grok 2.x native `agent-host`. OpenCode uses OpenAI-compatible HTTP; the proxy drives `agent-host` through ACP over stdio and exposes OpenCode tools through an internal HTTP MCP server. `agent-host` retains ownership of its authentication, workspace trust and native agent runtime.

## Command line

`grok-proxy [OPTIONS]` starts the foreground service directly. `-h` and `--help` show the same options and their purpose; there are no subcommands.

`--version` reports `<major>.<minor>.<count>+<SHA7>`. Major/minor come from `Cargo.toml`. The build script walks first-parent manifest history to find where the current version series began, then counts subsequent commits affecting `grok-proxy/`. Unrelated projects and repeated builds do not increment the count; a new major/minor series resets it to zero. The commit comes from `GROK_PROXY_BUILD_COMMIT` or Git HEAD. CI fetches complete history. Missing or shallow history falls back to the manifest patch with a build-time warning; missing commit identity uses `unknown`. HEAD/ref/shallow changes invalidate incremental metadata. Git is not needed at runtime.

`--password` sets the proxy access password, independently of Grok account login. It is optional for loopback listeners and required for non-loopback listeners. The HTTP API uses `Authorization: Bearer <password>`. Automatic OpenCode configuration stores the password in the provider's `options.apiKey` for V1 or `settings.apiKey` for V2. `/health` remains public. The listener serves plain HTTP.

`--grok-agent` selects the unified Grok 2.x executable and defaults to `grok`. Startup runs `grok --version` and requires a `2.x` version before listening.

The native launch shape is `grok --cwd <workspace> --no-memory agent --no-leader [--model <id>] stdio`. Discovery omits `--model` so it does not override the native configured default model. Chat sessions pass the client-selected `--model <id>`. Without `--allow-grok-tools`, the proxy also passes `--disable-web-search`. It never passes a `--tools` allowlist.

## Authentication

After ACP `initialize` (protocol version 1), the proxy selects an advertised authentication method from `authMethods` limited to `cached_token` or `xai.api_key`, preferring `_meta.defaultAuthMethodId` when it names one of those safe methods. It authenticates with `_meta: {"headless": true}`. The proxy never starts `grok.com` or `oidc` flows; an agent advertising only interactive methods fails closed with HTTP 401 (`grok_auth_required`).

## Components

```mermaid
flowchart TB
    opencode["OpenCode"]
    agent["Grok agent-host"]
    profile["OpenCode configuration<br/>JSONC"]
    sessions["Proxy session mappings<br/>SQLite"]

    subgraph proxy["grok-proxy"]
        direction TB
        routing["HTTP / SSE<br/>Conversation routing"]

        subgraph protocols["Agent protocols"]
            direction LR
            acp["ACP client"]
            mcp["Internal MCP server"]
        end

        subgraph statistics["Usage and configuration"]
            direction TB
            usage["Usage resolution"]
            config["Configuration publisher"]
            usage --> config
        end

        routing <--> acp
        routing <--> mcp
        routing <--> usage
    end

    opencode <-->|Chat Completions / SSE| routing
    routing <-->|Session identity and continuation boundary| sessions
    acp <-->|ACP / stdio| agent
    agent <-->|tools/list, tools/call / HTTP| mcp
    config -->|Publish catalog and context limit| profile
    profile -.->|Reload model metadata| opencode
```

| Module | Responsibility |
| --- | --- |
| [server.rs](src/server.rs) | HTTP validation, workspace resolution, request dispatch |
| [session.rs](src/session.rs) | Conversation ownership, host-result correlation, output ordering, recovery |
| [session/database.rs](src/session/database.rs) | Persistent session mappings, timestamps, 90-day expiry |
| [session/runtime.rs](src/session/runtime.rs) | Live `agent-host` runtime, `session/load`, mode and maximum context selection, MCP refresh |
| [acp.rs](src/acp.rs) | Rust ACP client, fail-closed headless auth, ordered RPC responses, notifications, permission correlation |
| [mcp.rs](src/mcp.rs) | Authenticated loopback tool server, single-authority catalog lookup, pending host results |
| [agent.rs](src/agent.rs) | Unified `grok` launcher, version verification, diagnostic env policy, subprocess lifetime |
| [chat/mod.rs](src/chat/mod.rs), [chat/mode.rs](src/chat/mode.rs), [chat/sse.rs](src/chat/sse.rs) | Request validation, OpenCode Plan/Build mode resolution, JSON and SSE responses |
| [usage.rs](src/usage.rs), [stream/events.rs](src/stream/events.rs) | ACP `_meta.usage` and `usage_update` resolution, OpenAI counter mapping, capacity publication |
| [models.rs](src/models.rs), [config.rs](src/config.rs) | Structured ACP model discovery and automatic OpenCode V1/V2 configuration |

## Conversation lifetime

Each live conversation owns an ACP connection, its child process, and any internal MCP bridge. The store tracks three states:

| State | Meaning | Next transition |
| --- | --- | --- |
| Running | `agent-host` is generating a reply | Host tool handoff, Idle, cancellation, or error |
| Tools | OpenCode owns the next tool execution step | Matching results reattach to Running |
| Idle | A completed turn retains its process and session | Next user turn returns to Running |

The store keeps at most 64 live conversations. At capacity, it releases the least recently used idle runtime without deleting its mapping; if every runtime is busy, admission returns HTTP 429. Idle time does not consume a reply timeout. Shutdown closes owned processes and bridges while retaining durable mappings.

After persisting a completed boundary and delivering `Done`, the actor releases the completed request's messages, raw tools and tool choice, reply allocation and request log span. The initial rendered prompt is dropped after submission. Running requests and pending tool handoffs retain their context; the live runtime and effective MCP publication remain available between turns.

OpenCode identity comes from `x-opencode-session-id`, falling back to legacy `X-Session-Id`. Affinity and parent-session headers are not identities. Mappings are scoped by that identity, canonical workspace and selected model. Exact conversation-history prefixes distinguish independent histories under the same identity, including auxiliary title generation and rewritten/forked histories. Concurrent initial requests use independent runtimes. Requests without an identity use an independent, non-persistent runtime.

Continuation boundaries use role/content/tool-call history without `system`/`developer` instructions or recognized `<system-update>` mode transitions. Changed instructions and the latest mode transition are forwarded with the new input, without resending the prior conversation. The accepted history boundary is saved before final completion is emitted. Only a completed boundary permits skipping prior input after process recovery; interrupted requests retain their supplied context instead.

## Persistent mappings and restoration

The proxy owns `grok-proxy/sessions.db` beneath the selected OpenCode configuration directory. `Database::open` creates the parent directory and initializes the file with mode `0600` on Unix once at startup. The `sessions` table stores a mapping ID, OpenCode owner ID, workspace, model, upstream session ID, history count/hash, instruction hash, completion state, `created_at` and `last_used_at`. Timestamps are UTC Unix seconds. SQLite transactions persist updates. A new upstream session resets creation time; successful use and tool handoffs advance last-use time.

Startup and a daily sweep remove records whose last use is more than 90 days old, excluding live Running/Tools entries. Expired idle runtimes are released. Lookup excludes expired records. DB creation and write failures propagate as persistence errors.

History-prefix hashing and SQL lookup run outside the global admission mutex. A history index supports exact-boundary SQL matching, with at most 65 returned candidates, one more than live capacity. Live IDs use their current in-memory mapping. A cold mapping is reserved as Running, then revalidated against durable state before its actor starts; a changed or missing boundary causes reselection.

When a live process exits, its in-memory runtime is removed but its DB mapping remains. The next matching request opens ACP and uses `session/load` when advertised. History replay is drained while loading and is not emitted as the new reply. A missing record, unsupported load capability or load failure creates a new session from the current request context and updates the mapping.

Restoration attempts and catalog-load RPCs receive a one-third slice of the remaining request time, leaving a budget for fresh-session fallback. Setup, fallback and generation still share the original request deadline.

The original RPC and MCP result receiver cannot survive a proxy restart. If a tool result arrives without a live pending call, it is included in the supplied context for the loaded or newly created conversation; the proxy does not execute historical tool calls. Generation, authentication, transport and persistence failures use the normal error response.

## Host tool round trip

1. The request's effective tool catalog becomes MCP definitions, with names, descriptions, and JSON Schemas.
2. `agent-host` calls the internal MCP server; the MCP bridge looks up the declared tool name and forwards argument values unchanged.
3. The proxy assigns a host call ID and returns OpenAI `tool_calls` to OpenCode.
4. The HTTP response completes, but the ACP prompt and original MCP call remain pending.
5. OpenCode executes the tool and submits a new request containing the matching result.
6. The proxy validates pending IDs, history, and the conversation fingerprint before completing the original MCP call.
7. `agent-host` continues generating into the new HTTP reply.

Live pending results must match their owner, IDs, history and request fingerprint. Parallel MCP calls are handed to the host through successive reply attachments. ACP native-tool status notifications do not independently create OpenCode tool executions.

An attachment is acknowledged only after delivery to the original result receiver succeeds. If that receiver disappears during reattachment, the failed attempt's output is discarded and the supplied request continues through session restoration or creation, without executing historical tools.

Only MCP `tools/call` creates host tool calls. The proxy does not extract tool calls from JSON reply text, guess tool aliases, rewrite parameters, or reroute `edit` to `write`. Host results are opaque text: words such as `error` or `validation` do not classify a result as failure, and repeated calls are not blocked by a proxy-side loop heuristic.

The MCP bridge uses a random per-bridge bearer credential and binds to `127.0.0.1`. Its middleware rejects any `Origin` header, caps request bodies at 8 MiB, and admits at most 16 pending calls. Explicit MCP cancellation releases the pending result receiver.

The MCP bridge is the single authority for `tools/list` and `tools/call` lookup. Unknown tools return standard MCP `-32602` (`Invalid params`), not a second ACP permission decision. Calls require an active-turn token; completion, catalog replacement and final-answer recovery revoke it.

## Mode selection, context capacity and host-tool authorization

Mode resolution inspects the built-in OpenCode agent's initial `system`/`developer` instructions and subsequent user-role `<system-update>` transitions. The latest mode transition takes precedence over initial instructions; unrecognized or absent markers default to Build. Whole-message transitions are kept separate from logical history so switching modes does not replay prior turns. This path is verified with OpenCode 2.4.3.

Tool definitions require unique nonempty names and object-shaped parameter schemas. Schema contents are passed through without a local schema compiler. Plan and Build both retain declared tools subject to `tool_choice`, without a proxy-side tool-name whitelist. OpenCode owns argument validation, tool retries and execution authorization, including command permissions, normal-file edit restrictions and permitted plan-file writes. Descriptions and `readOnlyHint` metadata do not grant permission. The proxy does not classify shell commands.

| Tool choice | Admission behavior |
| --- | --- |
| `none` | Empty host-tool catalog, after validating original definitions; omits MCP tool usage prompt hint |
| Named function | Select only that declared tool; reject undeclared names with HTTP 400 before starting `agent-host` |
| `required` | Retain declared tools and require a host tool call in the response |
| `auto` or omitted | Use the declared catalog; an empty catalog permits text-only replies |

ACP permission correlation checks only that a `MCPTool` call matches the attached `opencode` server namespace (`opencode__<tool>`), active turn, session and `toolCallId`, consuming each grant once. Replacing the turn policy clears pending grants. Approving a bridge call only allows it to reach OpenCode; it does not authorize the host operation. Host results, including permission denials, return to the original pending MCP call.

Native built-in tool approvals are denied by default. The startup option `--allow-grok-tools` enables automatic `allow_once` selection only for the current configured ACP session in Build mode. It never grants `allow_always`, does not authorize other blocking interactions, and remains inactive in Plan. Known MCP calls cannot fall through to native approval after a bridge grant is consumed. Cancellation returns a cancelled outcome. Native operations approved this way bypass OpenCode permissions and run with `agent-host`'s OS authority; the option does not change host-tool authorization.

Before each user turn, the proxy selects `plan` or `default` through `session/set_mode` and requires the requested mode to be advertised in `modes.availableModes`.

Before each user turn, the proxy also selects the largest positive integer capacity advertised in the current model's `modelState` metadata (`totalContextTokens` and `contextWindows`) and submits it through `session/set_model` with `_meta.contextWindow`. When a request sets `reasoning_effort`, the proxy validates it against the current model's advertised `_meta.reasoningEfforts` (returning HTTP 400 when unsupported) and submits `_meta.reasoningEffort` in the same `session/set_model` call; omitting `reasoning_effort` after an earlier override restores the session's initial effort. In the response, `contextWindow` is the session selection and takes precedence over the catalog default `totalContextTokens`; the default is used only when `contextWindow` is absent. The effective capacity and requested `reasoningEffort` must match the request and `unappliedModelPicks` must be empty.

The live tool-result fingerprint hashes the owner, raw tools, tool choice, workspace, model and execution mode. Missing or null tool choice is equivalent to `auto`; other choices remain distinct. Mode changes between completed turns use the same runtime. A changed effective tool catalog updates the MCP publication and reloads the same session to reconnect it; a failed refresh creates a new session from the supplied context. Native approvals are revoked while idle and re-established for the next turn's mode.

## Event ordering and cancellation

ACP notifications and MCP calls arrive on different transports. Their relative order cannot be inferred from arrival order alone.

- ACP RPC callbacks wait for the caller to apply responses before dispatching later messages.
- Before host tool handoff, a `session/set_mode` RPC establishes an ACP response boundary and preceding notifications are drained into the current reply.
- While waiting for host results, ACP input continues to be consumed. Unassignable text or reasoning fails the conversation.
- Before returning host results, another ordered boundary checks queued content.
- Setup, output sends, and ordering RPCs respond to disconnect, shutdown, and deadlines.

The notification queue is bounded by both count and bytes. Process shutdown has a bounded drain even if the child stops reading stdin or descendants retain its output pipes. Unix process groups and the Windows tree-termination launcher support cleanup; detached processes are not a sandbox guarantee.

## Reasoning-only recovery

An ACP `end_turn` permits one final-answer retry when:

- The current reply text is empty and nonempty reasoning was observed.
- The prompt ended normally, without a protocol error or cancellation.
- No MCP call has been handed off, no host call is queued or awaiting a result, and tool-choice constraints are satisfied.
- No tool activity was observed since this user turn's prompt began.
- No recovery prompt has been sent for this user turn, and the client and original deadline remain active.

The ACP decoder counts native tool creation/update events, permission and other agent-to-client requests, and task/image notifications before application-level dispatch. The count is compared with a baseline for the user turn; it is not cleared by a host-result attachment.

The MCP ingress separately counts authenticated `tools/call` requests, including rejected or cancelled requests. Both counters and queued calls are checked again after clearing permission grants and before submitting recovery.

Recovery sends one short final-answer request to the same ACP session. It does not replay history or the original task, select another model, or reset the request deadline. Both attempts remain part of one HTTP completion and share its completion ID. Reasoning stays in `reasoning_content` and is never substituted for reply text.

Host tool permission grants are cleared and native-tool approvals are disabled before recovery, including when `--allow-grok-tools` was enabled at startup. New MCP calls or observed native tool activity during recovery fail the conversation. A second empty reply also fails. The recovery budget resets only for a new user turn, not for each internal prompt or tool attachment.

Native operations can occur without a client permission request, and the proxy cannot undo them. Recovery may incur an additional model call.

## Usage and context estimates

The proxy supplies the OpenAI-compatible `usage` interface without OpenCode changes or a plugin. [usage.rs](src/usage.rs) selects the first available source in this order:

| Priority | Source | Meaning |
| --- | --- | --- |
| 1 | Valid counters in ACP `_meta.usage` / `_meta.totalTokens` | Single-call turns report `_meta.usage` breakdowns (full-input semantics including cache tokens; explicit zero values remain authoritative). Multi-call turns (`modelCalls > 1` or cumulative counters exceeding `_meta.totalTokens`) report current context window occupancy from `_meta.totalTokens` (or `usage_update.used` when `_meta.totalTokens` is absent) without cumulative cache/reasoning subsets so OpenCode does not overcount context occupancy. |
| 2 | Latest valid same-session `usage_update` observed during the current user turn | ACP `used` and `size` context snapshot |

The proxy does not read upstream session SQLite files.

When a reasoning-only recovery prompt runs within the same user turn, the latest reported occupancy replaces the earlier attempt's counters while preserving `usage_is_incomplete`; missing recovery counters retain the earlier report. Each new user turn owns independent reported and context observations; host-result attachments retain those of their running ACP prompt. Intermediate `tool_calls` handoffs report the latest live `usage_update` occupancy when available, or carry forward the session's last measured context occupancy persisted in `sessions.db` so OpenCode keeps displaying context usage across tool execution, actor respawns, and proxy restarts. Context updates are consumed from live notifications and both handoff ordering drains.

### Standard response mapping

| Source | `prompt_tokens` | `completion_tokens` | `total_tokens` |
| --- | --- | --- | --- |
| Reported breakdown | Reported `inputTokens` (already includes cache tokens) | Reported `outputTokens` | `prompt_tokens + completion_tokens` when both are known |
| Context fallback | ACP `used` | 0 | Same used-context count |

Reported cache and reasoning subsets populate `prompt_tokens_details` and `completion_tokens_details`. Missing counters remain unknown instead of fabricated zeros, and incomplete reported usage sets `usage.grok_proxy.usage_is_incomplete = true`. For context fallback, zero output/cache/reasoning buckets are compatibility placeholders, not measured breakdowns; `usage.grok_proxy.source` is `context_snapshot`, and `usage.grok_proxy.context_window` carries observed capacity.

When statistics are available, JSON includes one `usage` object. SSE sends a normal finish chunk, one usage chunk with `choices: []`, then `[DONE]`. Each HTTP attachment resolves its own statistics. Unavailable statistics omit `usage`; an explicit reported zero is still emitted.

### Window publication and cost

Accepted maximum context capacity from `session/set_model` updates the matching `grok-proxy` model's `limit.context` in OpenCode configuration while preserving explicit `limit.output`. If no capacity was selected, an observed `usage_update` capacity fills a missing `limit.context` (or `0` in V1). Prices, comments, and unrelated configuration remain unchanged. OpenCode reloads configuration asynchronously.

Capacity publication and catalog synchronization share a process-local mutex and the same backup/atomic replacement path. External file changes are checked before replacement. Publication has a 100 ms observation budget and cancellation checks after acquiring the mutex and before rename. A cancellation guard prevents queued publication from becoming a late configuration update. Publication errors do not fail the chat or extend its original timeout.

The proxy neither invents model prices nor forces `usage.cost` to zero. OpenCode can estimate cost from configured rates; without rates, a dollar value may not appear.

## Errors and output

Chat requests require a non-empty `model` (otherwise HTTP 400). Text and reasoning chunks retain receive order. JSON requests aggregate them; streaming requests emit SSE deltas followed by one completion boundary.

Successful chat replies have a generated `id`, shared by all JSON chunks of a streaming reply.

An error before the first output can become an HTTP error. After an SSE response starts, errors are returned inside the stream. Structured ACP RPC errors preserve `error.upstream_code` and `error.details`. Non-`end_turn` stop reasons (such as `cancelled`) preserve native `_meta` fields (`cancellationCategory`, `cancellationContext`) in the error message and `error.details`. Generation cancellation or timeout does not automatically replay the task; restoration fallback happens before prompting and remains within the original deadline. Unsupported blocking interactions are skipped or rejected.

## Logging

Logs are written to stderr as flat event and session fields, without module targets, span wrappers or ANSI color. Passing `--log <PATH>` appends the same log stream to a file created with mode `0600` on Unix while keeping stderr enabled. The default filter is `info,rmcp=warn`; an explicit `RUST_LOG` replaces it. Debug builds support `RUST_LOG=info,grok_proxy=debug,rmcp=warn` for proxy diagnostics. Release builds compile out DEBUG/TRACE events and retain stripped symbols with no debug information.

Native child processes always receive `NO_COLOR=1`, `GROK_DEBUG_LOG=0`, and `GROK_CRASH_HANDLER=0`, with `FORCE_COLOR`, `GROK_LOG_FILE`, `GROK_LOG_SAMPLING`, `GROK_HOOKS_LOG`, `GROK_INPUT_LOG`, and `GROK_TRACK_HEADLESS` removed. The native daemon still manages its own logs under `$GROK_HOME/agent-host/daemon-logs/` per upstream defaults; the proxy does not delete or redirect them.

CI builds the Debug profile when `release` is unchecked, including push and pull-request builds, and uploads the raw binary for GitHub Artifacts to package once. Selecting `release` builds the Release profile and creates a ZIP (Windows) or tar.gz (macOS/Linux); publication additionally requires a manual run on `main`.

| Event | Meaning |
| --- | --- |
| `listen` | Startup address, workspace, agent path, auth-enabled flag, configuration path and format |
| `models` | One line per refresh: `result="pass"` with `count` and `ms`; `config="updated"` only when configuration changed. Failures use WARN with `result`, `error` and `ms`. |
| `request` / `reply` | Start and end of an HTTP completion; successful replies use INFO |
| `new` / `load` | Upstream session creation or successful restoration |

Fields: `oc` (OpenCode session ID), `grok` (upstream session ID), `model`, `effort` (active reasoning effort when applicable) and `ms` (elapsed milliseconds). IDs are not truncated. Anonymous requests use `oc="-"`; unknown upstream IDs are omitted. Failed replies use WARN with `code` and an escaped `error` string. No prompt, tool-argument, tool-result or credential fields are logged.

Failed model refreshes use `result="auth"` when authentication is required, `"catalog"` when `cursor/list_available_models` returns no recognized models, and `"error"` for other failures. Failures retain the previous catalog.

Each warm or tool-result attachment replaces the actor's log context with the incoming request's span. Request spans use ERROR level to retain IDs under warning-only filters; they emit no event.

## Model and workspace context

The model catalog is discovered through ACP `cursor/list_available_models` on startup and every hour using the canonical `--workspace` directory and omitting `--model`. HTTP model requests only read the cache. Configuration publication precedes cache replacement; refresh failures retain the previous catalog and configuration without fabricating fallback models.

### OpenCode version and configuration format

At startup the proxy invokes the OpenCode CLI found through `PATH` with `--version` and waits for it to exit without a timeout. Parsed `1.x` versions use V1, and `2.x` uses V2, including prerelease/build suffixes. Each output stream is limited to 8 KiB. A missing or failed command, oversized output, or an unrecognized or unsupported version stops startup with an error; no configuration is published. No version flag is exposed. Windows uses native executables or PowerShell launchers; npm `.cmd` launchers require their sibling `.ps1` file, without shell command interpolation.

One immutable format selection is shared by model-catalog and context-capacity publication for the proxy lifetime.

| Setting | V1 | V2 |
| --- | --- | --- |
| Provider map | `provider` | `providers` |
| Runtime package | `npm: @ai-sdk/openai-compatible` | `package: @opencode/ai/providers/openai-compatible` |
| Endpoint and access password | `options.baseURL`, `options.apiKey` | `settings.baseURL`, `settings.apiKey` |
| Tool/text capabilities | `tool_call`, `modalities` | `capabilities` |
| Reasoning field | Model `reasoning` and `interleaved.field` | Provider `compatibility.reasoningField` |
| Reasoning effort variants | Model `variants.<effort>.reasoningEffort` | Model `capabilities.reasoning` (`supported`, `effort`) |

Both formats list discovered models explicitly for selection without `/connect` or manual model entries.

Publication preserves the target format's overrides. Known names, aliases, limits, prices and capabilities from a matching model in the other format are translated as defaults beneath target overrides. Unknown fields and the inactive source entry stay untouched. Passwords and model headers are inherited only when the source endpoint is known and matches the selected endpoint. Incomplete pricing that cannot satisfy V1's required input/output pair fails publication before replacement.

V1 requires both `limit.context` and `limit.output` when a limit object is present. Missing fields use zero for the native unset-limit fallback, not an observed output capacity. Observed capacity fills missing or zero V1 context limits, including user-written zero. Positive context limits and explicit output limits remain unchanged unless updated by an accepted `session/set_model` capacity. V2 fills only missing context limits unless updated by an accepted `session/set_model` capacity.

The proxy does not automatically grant workspace trust. Optional `--load-skills` injects the selected workspace root's `AGENTS.md` into prompts.
