# KATANA Studio — Canonical Specification

> Audience: any AI agent or developer operating inside `D:\experiments\orchestrator`.
> This file is the single source of truth for what Katana can do, how delegation works,
> and how the CLI, the Studio PromptBar, and external agents control it.

---

## 1. System Overview & Architecture

KATANA Studio is a local-first, multi-agent orchestration engine with a native Windows
desktop shell and a headless CLI. It exposes an **OpenAI-compatible gateway** so any
OpenAI SDK, agent framework, or plain HTTP client can drive the crew.

| Layer | Location | Responsibility |
|---|---|---|
| Desktop shell | `src-tauri/` (Tauri v2, Rust) | Native window, CLI entry point, gateway lifecycle |
| Frontend | `ui/` (React + TS + Vite + Tailwind + `@xyflow/react`) | Crew graph canvas, PromptBar, live telemetry |
| Gateway | `http://127.0.0.1:8787/v1` | OpenAI-compatible `/chat/completions`, `/models`, `/health` |
| Control API | `http://127.0.0.1:8787/api/*` | Crew, provider, roster, board, pipeline, control intents |
| State | `katana.db` (SQLite, resolved `data/katana.db`) | **Single source of truth** for providers, roster, crews, sessions, usage |
| Live sync | `ws://127.0.0.1:8787/api/ws` | Bidirectional event stream to every open Studio window |
| Local engine | Strata (`http://localhost:8080/v1`) | Local MoE inference (e.g. Qwen / DeepSeek checkpoints) |
| Cloud providers | OpenRouter, Venice | Architect / reviewer / cloud coder models |
| MCP hub | `src-tauri/src/mcp_hub.rs` | `stdio` / `sse` tool routing with role filtering |

### 1.1 Single source of truth

Everything durable lives in `katana.db`:

- `providers` — provider name, base URL, API key, enabled flag.
- `roster_models` — `(provider_id, model_slug, role_tag, enabled)` role assignments.
- `crews` — named `graph_json` documents (nodes + edges) rendered by the canvas.
- `sessions` / `messages` — chat + run history.
- `usage_logs` — per-request tokens, latency, cost, role.
- `board_tasks` — per-session project board tickets.
- `proposed_files` — safe-path file writes awaiting approval.
- `settings` — `workspace_dir`, `auto_approve_writes`, `max_rounds`, `active_crew`, etc.

The CLI and the desktop window **never maintain their own state**. A CLI mutation either
runs inside the already-running server (so it writes the same DB and broadcasts an event)
or writes the DB directly when no server is up (so the next Studio launch loads it).

### 1.2 Real-time sync contract

Every state mutation with user-visible impact emits an event on `/api/ws`:

| Event (`type`) | Payload | Consumer |
|---|---|---|
| `crewGraphUpdated` | `crew`, `graph`, `summary?` | Canvas re-renders nodes/edges immediately |
| `providersUpdated` | `summary?` | Provider vault / sidebar refresh + toast |
| `configUpdated` | `key`, `value`, `summary?` | Settings surfaces + toast |
| `sessionStateChanged` | `session_id`, `crew`, `summary?` | TopBar / active-crew display + toast |
| `externalRequestStarted` | `source`, `model`, `prompt` | Live "external client request active" banner (Cline / VSCode / Cursor / CLI) |
| `externalRequestFinished` | `source`, `ok`, `tokens` | Clears the external-request banner |
| `nodeStatus` | `node_id`, `status`, `detail?`, `provider?`, `model?` — model-driven nodes carry the resolved provider + model slug for per-step attribution | Live canvas + monitor |
| `routeCompleted` | `role`, `provider`, `model`, `tokens`, `latency_ms`, `cost_usd`, `task?` — one record per pipeline hop (emitted by the pipeline and the gateway); feeds the monitor's step table + per-model breakdown | Live canvas + monitor |
| `tokenDelta`, `wirePulse`, `breakpointPaused`, `boardUpdated` (tasks carry `provider`/`model`), `telemetryUpdated`, `pipelineStarted`, `pipelineFinished`, `failoverTriggered`, `mcpTool`, `log` | existing pipeline telemetry | Live canvas + monitor |

The frontend shows a subtle toast such as
`Synced from CLI: Added claude-haiku-latest to Hybrid Architect + Local Strata Swarm`.

### 1.3 Universal client protocol & delegation transparency

Any OpenAI-compatible client (VS Code, Cline, Cursor, scripts, the Studio PromptBar, or
`katana do`) talks to the same gateway. Responses stay strictly OpenAI-schema compatible:

- `stream: false` returns `choices[0].message.content` plus an optional
  `reasoning_content` field carrying the delegation trace.
- `stream: true` returns standard SSE chunks. Delegation narration is emitted both in
  `choices[0].delta.reasoning_content` and inside a `＜think … ＜/think＞`-style content
  block, followed by the clean final answer/code **outside** the think block.
- Client-supplied `tools` and `tool_choice` are forwarded unchanged. When Katana also
  has enabled MCP servers, their role-filtered tools are appended (client tools win on
  name collisions) so IDE tool loops and Katana MCP execution coexist.
- Every external request emits `externalRequestStarted` / `externalRequestFinished`, and
  any delegation emits `nodeStatus` / `wirePulse` / `tokenDelta` / `boardUpdated` so an
  open Studio window animates work triggered from another IDE.

---

## 2. Delegation & Routing Matrix

Katana decides who handles a request using this ordered matrix.

### 2.1 `Orchestrator`

- **Rule-based zero-token router first.** `router::classify` inspects the last user text:
  long prompts or complexity keywords (`architect`, `design`, `refactor`, `debug`,
  `review`, `spec`, `plan`, `implement`, `optimize`, `complex`, `analyze`, `system`,
  `distributed`) route to `architect`; everything else routes to `swarm`.
- **LLM conductor fallback.** If a route/model must be reasoned about (for example,
  natural-language studio control that deterministic patterns cannot parse), Katana asks
  the active `orchestrator` roster model for a strict JSON intent.
- The orchestrator never writes code. It selects a lane and emits routing pulses.

### 2.2 `ExaSearch`

- Triggered when the task requests live web grounding (`search`, `latest`, `news`,
  `/search`) or `enable_search: true` is passed to `/v1/chat/completions`.
- Uses the `exa` provider (`https://api.exa.ai`).
- Returns highlighted documents injected as a `system` message before the main call.
- Increments the MCP/search call telemetry counter.

### 2.3 `Architect`

- Triggered for deep design work (complexity classification, explicit `/architect`, or a
  crew graph architect node).
- Produces a Markdown blueprint **and** a structured fenced JSON ticket list:
  ```json
  [{ "id": "T1", "title": "Core API", "worker_node_id": "swarm-a",
     "instructions": "..." }]
  ```
- The ticket list is written to `board_tasks` and broadcast as `boardUpdated`.
- Model selection: node `data.model` + `data.provider`; if that provider has no key,
  Katana fails over to the enabled local Strata model for the role and emits
  `failoverTriggered`.

### 2.4 `DevSwarm`

- Executes 1..N tickets in parallel with `JoinSet`.
- Each ticket maps to a `worker_node_id`; workers can be any number of local Strata MoE
  models (`qwen4-35b-a3b-ud-iq4_xs`, `deepseek-v3.2-moe`, …) **plus** cloud coders
  (e.g. `qwen/qwen3-coder`, `deepseek/deepseek-chat`).
- Streams token deltas + throughput to the canvas (`tokenDelta`).
- Writes swarm output back to the session and usage log (`usage_logs`).
- **Autonomy retry:** a ticket whose reply contains no parseable file blocks (or that failed) is **not** treated as done — it is re-dispatched with explicit feedback (path-tagged fences required) until `max_rounds` is reached; if still unfinished the board closes it as `needs-revision` and the Run Summary says why. No silent no-ops.

### 2.5 `Reviewer`

- Inspects the combined swarm output against the architect blueprint.
- Returns `APPROVE:` or `REVISE:` (with required changes).
- `katana start` provisions a reviewer **by default** (the architect model; the
  local model with `--local`) so runs self-verify and iterate instead of
  declaring success unchecked — pass `--reviewer <model>` to change it or
  `--reviewer ""` to opt out.
- `max_rounds` (default `3`, stored in `settings` and `PipelineControl`) bounds the
  swarm → review loop. On `REVISE`, feedback is injected into the next swarm round.

### 2.6 `ImageStudio`

- Triggered by image intent (`/image`, `image`, `logo`, `art`).
- Calls the configured image model (Venice / OpenRouter multimodal).
- Saves decoded assets into `<workspace_dir>/assets/` using the safe-path guard.
- Records the generated asset as a `done` board task.

### 2.7 `McpHub`

- Central registry for `stdio` and `sse` MCP servers (`mcp_servers` table).
- `allowed_roles_json` filters which tools a role can call.
- Intercepts `tool_calls` in streaming and non-streaming completions, executes them,
  emits `mcpTool`, and seamlessly continues the completion.
- **Completion gate (Step 13):** after the internal tool rounds finish, the
  configured `verify_commands` (tests/linters) run in the workspace; failures are
  fed back as another tool round with the failure output (bounded by
  `max_tool_rounds`, default 8), and if still failing the answer ends with an
  honest `[Katana autopilot] VERIFICATION FAILED …` footer — tools are never
  left half-finished silently.
- Merges MCP tool definitions into client-supplied `tools` for every
  `/v1/chat/completions` request (role-filtered, client definitions win collisions).
- Tracks `mcp_calls` for telemetry.

### 2.9 `VerificationGate` (completion oracle)

Katana adopts the open-source agent community's answer to "how do we know it's
actually done" — Aider's `--test-cmd`/`--auto-test` loop and the *Ralph* loop
(ghuntley.com/ralph): **completion is proven by real tools, not by the model's
word.**

- Setting `verify_commands` (semicolon/newline-separated) configures shell
  commands run **in the workspace after every round that wrote files**, e.g.
  `python -m pytest -q`, `npm test`, `cargo test`, `npx tsc --noEmit`.
  `verify_timeout_secs` caps each run (default 300s).
- A failing command is **not** reported as success: its trimmed output is fed
  back to the swarm as `REVISE` feedback, and the run keeps iterating (bounded
  by `max_rounds`). At the cap the board closes the tickets as
  `needs-revision`, the verdict becomes `verification FAILED — …`, and the Run
  Summary shows the failing command + output excerpt.
- Configure it in plain English: `katana do "set verify command to npm test"`,
  `"verify with cargo test"`, `"disable verification"` — or via
  `POST /api/pipeline/config {"verify_commands": "..."}`. Every command run
  emits a `log` event (`verification: \`npm test\` — PASS/FAIL`).
- **Tool-call tasks are covered too.** When Katana itself executes tool calls
  (MCP / stdio tools), the same gate runs after the tool rounds; failures open
  another tool round containing the failure text (`max_tool_rounds`, default 8,
  clamp 1–20), and if it still fails the response ends with an honest
  `[Katana autopilot] VERIFICATION FAILED …` footer. Client-tools pass-through
  (IDE `write_to_file` / `execute_command` loops) is untouched — the IDE owns
  those rounds.

### 2.8 `ProjectFolder`

- Safe workspace writer. Every path is rejected if absolute, drive-qualified, or contains
  `..`.
- With `auto_approve_writes = true`, approved file blocks are written directly.
- Otherwise files are stored in `proposed_files` and shown in the right drawer for
  approval via `POST /api/board/apply-files`.
- Parses fenced blocks tagged with a path (` ```rust:src/main.rs `) or a preceding
  `// filepath: src/main.rs`.
- **Diff-first editing (Cline-style).** Before a ticket runs, every existing
  `target_files` entry is read and injected into the worker prompt as
  `[current file contents]` (line-numbered, sha256-tagged, capped at 60 KB).
  Workers must edit those files with `<<<<<<< SEARCH` / `=======` /
  `>>>>>>> REPLACE` blocks (or a unified `@@` hunk); new files are emitted whole.
  The applier tries an exact unique match, then trailing-whitespace-insensitive,
  then indentation-insensitive (carrying the source indent), and **refuses
  ambiguous (>1) or missing anchors** with a nearest-line hint. Line endings are
  preserved (CRLF stays CRLF) and every produced patch is saved to
  `.katana/patches/r<N>-<file>.diff` for inspection.
- **Self-repair loop.** A refused patch is returned to the worker on the next
  round as `PATCH FAILED — <applier reason>` (files are re-read every round), so
  anchors get corrected instead of the run ending in a silent merge conflict.

---

## 3. Command & Natural-Language Control Reference

### 3.1 CLI subcommands

| Command | Effect |
|---|---|
| `katana` | Launch the desktop Studio window |
| `katana app` / `launch` / `open` / `gui` | Launch the desktop window detached from the CLI |
| `katana start local monitor [--port] [--local-model] [--cloud-model] [--openrouter-key] [--launch-strata]` | Headless gateway + live routing dashboard. Defaults are read from `katana.db` (`monitor_port`, `monitor_local_model`, `monitor_cloud_model`, `monitor_launch_strata`) and are editable in **Studio → Monitor Settings**; flags override them. After Ctrl+C the gateway stops but the CLI console stays open (`open`/`v`, `local`/`l`, `status`, `quit`). Dashboard keys: **`l`** starts the local Qwen engine (`strata serve`), waits for health, resolves the real model slug and registers it in the roster for `swarm` + `architect` + `reviewer`, persisting `monitor_local_model`/`monitor_launch_strata` so later runs boot it automatically; **`v`** opens the KATANA Studio desktop window; **`x`** is the KILL SERVER button: it stops the gateway in own-server mode and POSTs `/api/server/shutdown` to the remote gateway when attached read-only. |
| `katana do "<instruction>"` | Parse & execute a natural-language Studio control command (daemon-first) |
| `katana crew list` | List crews in `katana.db` (or via a running server) |
| `katana crew use <name>` | Switch the active crew everywhere |
| `katana crew add-node --crew <name> --role <role> --model <slug>` | Add a crew node + roster model |
| `katana use <name>` | Alias for `crew use` |
| `katana providers list` | List providers |
| `katana providers add --name <n> --base-url <u> --api-key <k> [--disabled]` | Upsert a provider |
| `katana --help` | Print the command reference |

**Daemon-first rule:** every control CLI probes `http://127.0.0.1:8787/v1/health`.
If the Studio/daemon is live, it POSTs to `/api/control`, `/api/providers`, or
`/api/crews` so the running process updates SQLite **and** broadcasts
`crewGraphUpdated` / `providersUpdated` / `sessionStateChanged`. If not, it writes
`katana.db` directly so the next Studio launch picks up the change.

### 3.2 `/slash` prompt commands

| Slash | Routes to |
|---|---|
| `/architect` | Architect blueprint + tickets |
| `/image` | Image Studio |
| `/search` | Exa grounding → Architect |
| `/swarm` | DevSwarm direct execution |
| `/cycle` | Cycle the active crew preset / role model |
| `/stats` | Print live telemetry (tokens, local split, cost, MCP calls) |
| `/control` | Treat the remainder as a natural-language control intent |

### 3.3 Natural-language control intents (PromptBar / `/v1/chat/completions` / `katana do`)

Deterministic pattern matching runs first; an LLM JSON-intent fallback (active
orchestrator model) handles paraphrases.

| Intent | Example utterances | Mutation |
|---|---|---|
| Add worker/node | `add claude haiku to Hybrid Architect swarm`, `add a deepseek worker to the current swarm`, `add-node crew=... role=... model=...` | Resolves a fuzzy model slug (`~anthropic/claude-haiku-latest`, `deepseek/deepseek-chat`, local Strata slug), appends a `swarm`/`architect`/`reviewer` node, wires it into `graph_json`, adds a roster row, emits `crewGraphUpdated` |
| Swap / assign role model | `set architect to gemini neon`, `switch reviewer to local qwen`, `assign swarm to deepseek-v3.2-moe` | Updates the target node `data.model`/`data.provider` and the role's roster assignment |
| Remove node / scale swarm | `remove swarm-c from current crew`, `scale local swarm to 3 workers` | Deletes a node + its edges, or adds/removes swarm nodes to reach the requested count |
| Toggle breakpoints | `pause before swarm`, `disable breakpoints`, `enable breakpoints` | Sets/clears `meta.breakpoint` on architect→swarm edges |
| Workspace | `set workspace to D:\Projects\myapp` | Writes `settings.workspace_dir`, emits `configUpdated` |
| Approvals | `turn on auto approve writes`, `disable auto approve` | Writes `settings.auto_approve_writes`, emits `configUpdated`. **Autopilot:** switching it ON immediately flushes every file staged in the pending run (`proposed_files` → guarded write), then reports how many were applied — the command finishes the interrupted work instead of only acking. |
| Review rounds | `set max rounds to 5` | Updates `PipelineControl.max_rounds` + setting, emits `configUpdated` |
| Switch crew | `switch crew to Pure Local Strata Crew` | Sets `settings.active_crew`, emits `sessionStateChanged` + `crewGraphUpdated` |
| Trigger pipeline | Any non-control task (CLI `do` fallback) | `POST /api/pipeline/run` |

Every control command returns a crisp confirmation summarizing the exact mutation, e.g.:

```json
{
  "handled": true,
  "intent": "add_node",
  "message": "Added claude-haiku-latest (OpenRouter) to Hybrid Architect + Local Strata Swarm as swarm-d.",
  "crew": "Hybrid Architect + Local Strata Swarm",
  "graph": { "nodes": [], "edges": [] }
}
```

### 3.4 REST control surface

| Endpoint | Purpose |
|---|---|
| `POST /api/control` `{ "text": "..." }` | Parse + execute a natural-language control command |
| `GET/POST /api/providers` | Provider vault |
| `GET/POST /api/crews`, `POST /api/crews/import` | Crew graph CRUD |
| `POST /api/pipeline/config` | `max_rounds`, `auto_approve_writes`, `workspace_dir`, `active_crew`, per-node `model`/`breakpoint` |
| `GET/POST /api/monitor` | Headless monitor defaults (`port`, `local_model`, `cloud_model`, `launch_strata`) editable from Studio |
| `POST /api/server/shutdown` | **Kill switch**: gracefully stops the gateway — fired by the terminal monitor's `x` key (KILL SERVER), the Studio → Monitor Settings **Kill Server** button, or plain HTTP. Restart with `katana start`. |
| `GET /api/board`, `POST /api/board/apply-files` | Tickets + approved file writes |
| `GET /api/workspace/state`, `POST /api/workspace/checkpoint` | Git-backed file tracker: tracked files (git delta or mtime+SHA-256 fallback), `.katana/PLAN.md`, offload stats; lightweight checkpoint before swarm edits |
| `GET/POST /api/skills` | Inspect / add skill packs (`./skills/` + `<workspace>/.katana/skills/`) |
| `GET /api/ws` | Live event stream |

### 3.5 Active Context Offloading & File Tracking (Step 7)

Every model (local Qwen or cloud Gemini/Claude) across every client (VS Code / Cline /
CLI / Studio) keeps a lean, agile window via the workspace `.katana/` scratchpad:

| Path | Purpose |
|---|---|
| `.katana/PLAN.md` | Live structured Architect plan & checklist — survives all compactions; workers read it instead of chat history |
| `.katana/STATE.md` | Auto workspace/git snapshot (refreshed before each run + after ProjectFolder writes; tracks which node/model modified which file via `.katana/writes.log`) |
| `.katana/REPO_MAP.md` | Compact structural index (<1,200 tok): top-level signatures, recently-modified files first; skips `node_modules`/`target`/`.git`/`.katana` and honors `.gitignore` |
| `.katana/offload/` | Lossless disk storage for bulky tool outputs / search contexts / file reads |
| `.katana/memory/compacted_history.md` | Rolling recursive summary of compacted conversation turns |
| `.katana/skills/` | Workspace skill packs (merged with `./skills/`; `triggers:` frontmatter matching) |

- **Pointer + Preview offloading:** any MCP tool response, Exa search result, or tool
  message above 3,000 chars (~750 tok) is written in full to `.katana/offload/<tool>_<id>.txt`
  and replaced in-prompt with a <600-char stub:
  `[OFFLOADED to .katana/offload/<file> (<n> chars) | Preview: <first 10 lines> ... | Call katana_read_slice(path, start_line, end_line) to inspect more]`.
  Exact `tokens_saved` lands in `usage_logs` (role `context-offload`) and a `contextOffloaded`
  event is broadcast on `/api/ws`.
- **Two-stage compaction:** Stage 1 prunes consumed tool outputs older than the last 4
  turns into offload pointers; Stage 2 (estimated prompt > 75% of budget or > 12 messages)
  summarizes middle turns with the local Strata Qwen model into `compacted_history.md`,
  keeping system instructions, the summary pointer, and the last 4 turns verbatim.
- **Sub-agent isolation:** each DevSwarm worker receives ONLY `.katana/PLAN.md` +
  `.katana/REPO_MAP.md` + its ticket (+ reviewer feedback) — never raw chat history.
- **Built-in virtual MCP tools** (server `katana`, registered alongside external
  stdio/sse servers; client tools still win collisions): `katana_read_slice(path,
  start_line, end_line)`, `katana_search_offload(query)`, `katana_git_status()`,
  `katana_update_plan(markdown)` (syncs the UI Project Board when the plan carries a
  ticket JSON array). All `katana_*` calls dispatch internally via `serves_tool` /
  `execute_tool_calls`.
- **UI:** RightDrawer "Context & Files" tab + TopBar context popover show tracked
  changes, offload stats, PLAN preview, and active Skills/MCP connectors.

### 3.6 Universal Cross-Session Context — `.katana/CONTEXT.md` (Step 9)

A single, ultra-lean (≤ 800 tokens / ~3,200 chars) living state file shared by every
session, model, and external IDE — eliminating redundant file reads, preventing context
bloat, and preserving continuity across sessions. **Read `.katana/CONTEXT.md` FIRST in
any Katana workspace.**

Deterministic 6-section schema with per-section char budgets; overflow is auto-archived
to `.katana/memory/archive.md` so the file stays crisp and fast to parse:

| § | Section | Source |
|---|---|---|
| 1 | `ACTIVE OBJECTIVE & CONSTRAINTS` | workspace path, git branch/HEAD, current goal, project rules |
| 2 | `PINNED DECISIONS` | architectural choices that must not be re-debated (`katana_pin_decision`) |
| 3 | `LIVE CHECKLIST` | synced from `.katana/PLAN.md` / Project Board tickets |
| 4 | `RECENT DELTAS & HOT FILES` | auto from `git_tracker` diff + last-modified symbols |
| 5 | `OFFLOADED POINTERS` | index of `.katana/offload/*` (1-line desc + token size) |
| 6 | `SESSION HANDOFF NOTE` | last model/role used, next recommended step, open blockers |

- **Lifecycle hooks:** on session start/resume the file is loaded (auto-initialized if
  missing) and injected ONCE at the top system context of every `/v1/chat/completions`
  and `/api/pipeline/run` request (deduped when the client already sent it). It is
  refreshed in the background after every turn, pipeline stage (architect / swarm /
  project-folder), and file write — each refresh records which model acted and emits
  `contextUpdated` on `/api/ws`.
- **Virtual MCP tools:** `katana_pin_decision(decision)` pins durable decisions;
  `katana_update_context(goal, handoff_note, blockers)` updates the handoff state —
  both write through to `.katana/CONTEXT.md` without bloating chat history.
  `katana_read_slice` / `katana_search_offload` results carry a pointer back to
  §OFFLOADED POINTERS.
- **REST:** `GET /api/workspace/context` (text + live token count),
  `POST /api/workspace/context` (save user edits, capped),
  `POST /api/workspace/context/refresh` (compact & refresh).
- **UI:** RightDrawer "Context & Files" tab shows the live viewer/editor with a
  `612 / 800 tok` badge and a **Compact & Refresh Context** button.

### 3.7 Desktop & Browser Operator (Step 10)

Native Windows OS + browser execution for natural-language tasks (*"open notepad
and write this"*, *"draw the Mona Lisa in Paint"*, *"finish this form in my
browser"*). Built-in virtual MCP tools (server `katana`, alongside external MCP
servers; Playwright MCP pairs in when browser URLs/tabs are targeted):

| Tool | Purpose |
|---|---|
| `desktop_launch_app(app_name, args)` | Launch apps / open URLs; waits for the window handle (pid match) and focuses it |
| `desktop_type_text(text, clear_first)` | Type into the focused control; clipboard-paste fallback (Ctrl+V) for fast multi-paragraph writing |
| `desktop_ui_tree(window_title)` | UIA/Win32 walk returning clickable buttons, inputs, menus with exact bounding boxes |
| `desktop_click_and_key(x, y, button, double_click, hotkey, confirm)` | Calibrated clicks + hotkeys (Ctrl+S, Tab, Enter…) |
| `desktop_draw_strokes(strokes_json)` | Canvas box + polyline/Bezier strokes + RGB palette → smooth mouse-down/move/up (Paint sketching) |
| `desktop_screenshot(region)` | Capture active window / `rect:x,y,w,h` / screen → `.katana/offload/screen_<ts>.png`; pointer handed to Vision Architect/Reviewer (raw bytes never enter text context) |

- **Routing:** the Orchestrator rule engine classifies prompts mentioning local
  apps (`notepad`, `paint`, `screen`, `desktop`, `window`) or live browser tasks
  (`fill form`, `browser`, `click`, `webpage`) as intent `desktop` and runs the
  **DesktopOperator + Vision Reviewer** loop instead of the code pipeline.
- **Built-in crew 4:** `Desktop & Browser Operator` =
  Orchestrator → Vision Architect → DesktopOperator → Screenshot Reviewer.
- **Safety:** global `AtomicBool` kill-switch triggered by `Escape`, the TopBar
  amber **STOP** panic button, or `POST /api/operator/abort`; every action
  sequence checks it between steps. A **Katana Breakpoint Gate**
  (`breakpointPaused`) fires before clicking final form-submission controls
  (Submit / Pay / Send / Delete) unless `settings.auto_approve_desktop = true`
  (toggle via `POST /api/operator/config`) or an explicit `confirm: true`.
- **UI:** draggable `DesktopOperator` tool card (cyan dot + amber touch icon) in
  the Sidebar palette.

### 3.8 Resource Locks, Wave Scheduler & 3-Way Merge Guard (Step 11)

Parallel swarm workers, external IDE clients (VS Code / Cline), and Desktop
Operator tasks never overwrite or clash with each other.

- **Lease engine** (`lock_manager.rs`): thread-safe in-memory lease table with
  60s TTL (lazy expiry) + heartbeat renewal during streaming. Keys:
  `file:<rel_path>`, `symbol:<path>::<symbol>`, `desktop:io` (hardware mutex).
  `try_acquire` returns holder id / holder model / ticket / remaining TTL on
  contention; an RAII `LeaseGuard` releases on worker finish, error, or
  watchdog timeout so dead workers never leave stale locks. Exposed via
  `GET /api/locks`, `DELETE /api/locks/{id}` (Force Release), and `locksUpdated`
  events on `/api/ws`.
- **Wave scheduler**: every Architect ticket declares `target_files`; tickets
  are partitioned into conflict-free waves (greedy graph coloring over shared
  files). Wave 1 runs disjoint tickets concurrently; tickets sharing a file are
  deferred to Wave 2 and **preload Wave 1's updated file contents** before
  starting. The `[Scheduler] Wave N: worker -> files` trace streams over WS.
- **Optimistic write guard**: before ProjectFolder writes, the current disk
  SHA-256 is compared with the worker's lease `base_sha256`. Unchanged → clean
  write + release; externally modified → `git merge-file` 3-way merge (base
  snapshot in `.katana/merge_base/`); true conflicts are refused, routed to the
  Reviewer, and badged on the Project Board — manual edits are never clobbered.
- **Global awareness**: an `ACTIVE LOCKS / IN-FLIGHT WORK` block is injected
  into `.katana/CONTEXT.md` whenever leases are held, so external clients and
  newly spawned agents immediately see who is editing what. The RightDrawer
  "Context & Files" tab shows the live locks list with **Force Release**.

---

### 3.9 Production Hardening, Project Setup & Speed Layer (Step 12)

**Lease lifetime & live locks (review fixes).** Worker `LeaseGuard`s are returned
from each wave task and held alive through the Reviewer into ProjectFolder;
`guarded_file_write` consults the live lease first, then the held merge-base
records. Proposed-file diffs carry `base_sha256` + `base_snapshot` columns so
`POST /api/board/apply-files` runs the same optimistic-hash + 3-way merge guard
as auto-approve writes. `normalize_file_key()` is the single source of truth for
`file:` keys (`./`, `.\`, `/` variants collapse). Leases renew on a 20s
`tokio::time::interval` heartbeat while a worker streams, and every
acquire/release broadcasts `locksUpdated` on `/api/ws` so the RightDrawer Active
Locks panel refreshes live. `desktop_operator::run_loop` acquires the `desktop:io`
hardware mutex for its whole run.

**Scheduler trace.** `[Scheduler] Wave 1: <holder> -> <files> | Wave 2 (queued on
<shared files>): ...` is emitted as a `nodeStatus` event and forwarded verbatim
into the SSE `<think>` stream for external IDEs. Wave N>0 workers preload the
actual generated code/diffs of completed earlier-wave tickets (not just disk
contents) before starting.

**One-command project setup.** `katana init [--workspace <p>] [--name <n>]
[--openrouter-key <k>]` and `POST /api/project/init` create the `.katana/`
scratchpad (CONTEXT/PLAN/STATE/REPO_MAP/offload/memory/skills), run the initial
Personalized-PageRank repo index, store the OpenRouter key (arg → env → `.env`),
probe local Strata (`:8080`), bind `workspace_dir` in `katana.db`, mirror onto a
live daemon, and print a readiness summary.

**Crews as model slugs.** Every saved crew appears in `GET /v1/models` (slug =
lowercased name, non-alphanumerics → `-`; `katana/<slug>` and `crew/<slug>`
also accepted). `POST /v1/chat/completions` with a crew slug activates that crew
and runs its full multi-stage pipeline with per-hop `<think>` attribution.

**Natural-language crew builder.** `create crew <name>: stage 1 indexer <model>
assistant <model>; stage 2 taskmaster ...; stage 3 swarm m1, m2; stage 4
reviewer ...` (PromptBar / `katana do` / IDE chat) parses deterministically into
a saved graph with Pair/Assistant roles and multiple swarm workers, broadcasts
`crewGraphUpdated`, and exposes the new slug. Assistants post-process their
stage's primary output into a tight verified brief.

**Speed layer.** (1) KV-cache-aligned static-first prompt ordering: 100% static
prefix (system role + skills + MCP schemas + REPO_MAP) at byte offset 0, volatile
state (CONTEXT.md, ACTIVE LOCKS, STATE.md, turns) at the tail. (2) SimHash
semantic response cache (`response_cache` table, 15-min TTL): exact hit always,
hamming ≤ 2 when temperature ≤ 0.2; hits return in <5 ms with 0 tokens and emit
`cacheHit` + `usage_logs.tokens_saved`. (3) Surgical `<<<<<<< SEARCH / ======= /
>>>>>>> REPLACE` patches for existing files (exact + trimmed-whitespace match),
resolved against the merge base before the hash/3-way-merge check. (4)
Signature-folded `katana_read_slice` for code files (imports/types header +
verbatim range + one-line stubs for unrelated functions). (5) Strict role
`max_tokens` caps (indexer 600, architect 1200, reviewer 800, swarm 3000).
(6) Speculative TTFT racing for interactive `auto` streams: if local Strata has
no first response within `ORCH_HEDGE_MS` (default 1500 ms), the cloud fallback
fires concurrently; the first valid response wins and the losing HTTP future is
aborted (emits `failoverTriggered`).

## 4. Agent Operating Rules

Any agent working inside this repository should follow these rules:

1. **Drive the gateway, not a private model list.** Point OpenAI-compatible clients at
   `http://localhost:8787/v1`. Use `model: "auto"` for rule-based routing, a role alias
   (`architect`, `swarm`, `reviewer`, `image`), an explicit `provider!slug`, or a bare
   OpenRouter slug.
2. **Check tickets before writing code.** `GET /api/board` returns the active session
   `tasks` and `proposed_files`. Work the queued tickets assigned to your node id.
3. **Emit structured specs.** When acting as Architect, return a Markdown plan followed
   by a fenced JSON array of tickets with `id`, `title`, `worker_node_id`, `instructions`.
4. **Respect `ProjectFolder` safe paths.** Only relative paths under
   `settings.workspace_dir` are writable. Never emit absolute paths or `..`. Use:
   ```
   ```rust:src/feature.rs
   // content
   ```
   ```
   or a `// filepath: src/feature.rs` line above the fence.
5. **Never mutate the DB behind the server.** If the gateway is running, use
   `/api/control`, `/api/crews`, `/api/providers`, or `/api/pipeline/config` so the live
   canvas receives the matching event. Direct SQLite writes are only valid when no
   server is listening.
6. **Control the studio in plain English.** `katana do "add claude haiku to Hybrid
   Architect swarm"`, `katana do "pause before swarm"`, or the same text in PromptBar.
7. **Watch the event stream.** `/api/ws` is the authoritative live view of node status,
   breakpoints, board updates, and CLI-originated mutations.
8. **Prefer the visible terminal helper** for builds/tests in this repo (see `AGENTS.md`).
9. **End every run with a plain-language Run Summary.** The pipeline
   deterministically appends a `# Run Summary` block to every orchestrated
   final answer (`build_run_summary` in `src-tauri/src/pipeline.rs`, rendered
   by `orchestration_final` in `src-tauri/src/server.rs`). It contains three
   parts: (a) **What happened, in plain language** — a short paragraph of what
   was set up/done and the outcome, including files written/proposed;
   (b) **Agents & what they did** — one bullet per agent (orchestrator,
   architect, every swarm worker, reviewer, project-folder) with
   provider/model attribution; (c) **What each agent was thinking** — a
   one-line gist of each agent's reasoning, taken from the `Concluded:` line
   agents are prompted to end with (falling back to the first prose line of
   their output). Agents are prompted to close every hop with
   `Concluded: <one plain-language sentence>`. Never delete, shorten, reorder,
   or reformat this block in user-facing prose — telemetry stays in the
   `<think>` stream; the Run Summary is the answer's closer.

---

## 5. Safe defaults & failure behavior

- Cloud nodes with missing API keys fail over to the enabled local Strata model and emit
  `failoverTriggered` instead of producing an empty blueprint.
- Mid-stream stalls are aborted by the per-provider watchdog (`ORCH_*_STALL_SECS`).
- Tool-call loops are capped by `max_tool_rounds` (setting, default 8, max 20) and `max_rounds` for review — and are completion-gated by `verify_commands` (see §2.9): failing tests feed back into another tool round, and unresolved failures are appended to the answer as an honest footer, never silently dropped.
- A missing crew or node returns a clear control error instead of a partial mutation.
- Control changes are persisted before the event is broadcast, so an event always
  describes state that is already durable in `katana.db`.
