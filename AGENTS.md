# KATANA Studio — Project Rules

> **Read first:** [`docs/KATANA_SPEC.md`](docs/KATANA_SPEC.md) is the canonical specification
> for Katana's capabilities, the universal gateway (`http://127.0.0.1:8787/v1`), delegation
> transparency, CLI/slash/natural-language controls, and the `/api/ws` live-sync contract.
>
> **In any Katana workspace, read `.katana/CONTEXT.md` FIRST** — the universal
> cross-session state file (≤ 800 tok, 6 fixed sections) shared by every session, model,
> and external IDE. Pin durable decisions with `katana_pin_decision` and update handoff
> state with `katana_update_context` instead of re-deriving context from chat history.

Native Windows desktop app for multi-agent LLM orchestration.
- `src-tauri/` — Tauri v2 (Rust) desktop shell, target `x86_64-pc-windows-msvc`.
- `ui/` — React + TypeScript + Vite + Tailwind + `@xyflow/react` frontend.
- Design reference: `stitch-code/stitch-code.txt.txt` (dark-mode tokens, 4-zone layout).

## RULE: Run every shell command in a visible terminal

**All shell commands MUST be executed through the visible-terminal helper so the user can
watch them run in a real terminal window. Each command launches a NEW terminal instance.**

Do NOT run commands directly in the hidden shell. Instead wrap every command:

```powershell
& "D:\experiments\orchestrator\scripts\run-visible.ps1" -Command "<the command>" -Workdir "<working dir>"
```

- `-Command` is the command string to run (any PowerShell / native command).
- `-Workdir` is the directory to run it in (defaults to the current directory).
- The helper opens a fresh visible PowerShell window, streams the command's output to a log,
  waits for it to finish, then prints the captured output back — so results are still returned.

### Examples

```powershell
# Build check
& "D:\experiments\orchestrator\scripts\run-visible.ps1" -Command "cargo check" -Workdir "D:\experiments\orchestrator\src-tauri"

# Install deps
& "D:\experiments\orchestrator\scripts\run-visible.ps1" -Command "npm install" -Workdir "D:\experiments\orchestrator\ui"

# Short positional form (current directory)
& "D:\experiments\orchestrator\scripts\run-visible.ps1" "git status"
```

### Notes
- Long-running builds (cargo, npm, tauri) stay visible in the window for their whole duration.
- If a command must run silently for internal bookkeeping only, it is the sole exception —
  everything the user cares about (builds, installs, tests, git) goes through the helper.

## RULE: Read the Katana specification before changing orchestration

Every AI agent or developer working in this repository MUST read
[`docs/KATANA_SPEC.md`](docs/KATANA_SPEC.md). It documents Katana's full capabilities,
the delegation/routing matrix, the REST + WebSocket control surface, the natural-language
control commands, and the agent operating rules (gateway endpoint, board tickets,
ProjectFolder safe paths, structured task specs).

## RULE: Every run ends with a plain-language Run Summary

Every orchestrated Katana run MUST end its user-facing answer with the
deterministic `# Run Summary` block (rule 9 in `docs/KATANA_SPEC.md` §4,
implemented by `build_run_summary` in `src-tauri/src/pipeline.rs` and rendered
by `orchestration_final` in `src-tauri/src/server.rs`). It shows, in plain
language:

1. **What happened** — a short paragraph summarizing what was set up/done and
   the outcome (files written/proposed, review verdict).
2. **Agents & what they did** — one bullet per agent with provider/model
   attribution (orchestrator, architect, each swarm worker, reviewer,
   project-folder).
3. **What each agent was thinking** — a one-line gist of each agent's
   reasoning, taken from the `Concluded:` line every agent is prompted to end
   with.

Agents are prompted to close every hop with `Concluded: <one plain-language
sentence>`. Never strip, shorten, or reformat the Run Summary — the user reads
it first and the telemetry second.

## RULE: Kill switch for the gateway

The gateway can be stopped from three places, all firing
`POST /api/server/shutdown`:

- the terminal monitor's **`x` key (KILL SERVER)** — stops the gateway in
  own-server mode and kills the remote gateway when attached read-only;
- **Studio → Monitor Settings → Kill Server** button;
- plain HTTP (`curl -X POST http://127.0.0.1:8787/api/server/shutdown`).

Restart afterwards with `katana start` (or the Studio session toggle).
