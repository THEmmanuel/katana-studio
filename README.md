# KATANA Studio

A multi-agent LLM **orchestration engine** with a Tauri desktop app and a headless,
OpenAI-compatible gateway. Katana routes work across a graph of agent nodes —
*orchestrator → architect → dev swarm → reviewer* — runs each hop against a local or
cloud model, edits real files on disk through a diff-first writer, and streams live
telemetry to a terminal monitor and a React canvas.

> Status: early / experimental. The edit-safety and routing guarantees below are
> covered by an offline end-to-end test suite, but treat it as a power tool.

## How it works

- **Pipeline** (`src-tauri/src/pipeline.rs`) — the architect turns a task into tickets,
  workers execute in conflict-free waves, a reviewer inspects diffs, and a verification
  gate runs your tests/linters before a run is called "done."
- **Edit engine** (`src-tauri/src/git_tracker.rs`) — existing files are changed with
  `SEARCH/REPLACE` (or unified-diff) patches applied against the current on-disk bytes,
  with exact → whitespace-insensitive → indent-insensitive matching, unique-anchor
  enforcement, and CRLF preservation. Every produced patch is saved under
  `.katana/patches/`.
- **Write safety** (`pipeline.rs`) — writes are verified by reading the file back, scoped
  to the paths a run actually ticketed, and full-file rewrites of existing files are
  refused in favour of a patch.
- **Providers & routing** (`providers.rs`, `router.rs`) — local (Strata/Qwen) and cloud
  (OpenRouter) models with automatic failover; credentials live in `katana.db`.
- **Gateway** (`server.rs`) — an OpenAI-compatible `/v1/chat/completions` endpoint plus a
  control API; plain edit prompts are routed into the pipeline automatically.

## Build

Requirements: Rust (stable), Node.js 18+, and the Tauri v2 prerequisites for your OS.

```bash
# frontend
cd ui && npm install && npm run build

# backend (release)
cd ../src-tauri && cargo build --release
```

The Studio window loads the built `ui/dist` bundle directly (no dev server needed);
this requires the `custom-protocol` Cargo feature, which is on by default.

## Run

```bash
# desktop app
./target/release/katana            # (or: katana app)

# headless gateway + live monitor
./target/release/katana start                 # provision crew, bind gateway, show dashboard
./target/release/katana start local monitor   # attach / observe an existing gateway
```

Monitor hotkeys: `1–5` switch tabs, `↑/↓` scroll, **`l`** starts the local Qwen engine and
registers it for the swarm, **`v`** opens the Studio window, **`x`** stops the gateway.

### Helper scripts (Windows / PowerShell)

- `scripts/install-katana-path.ps1` — copy the built binary onto `PATH`.
- `scripts/start-katana-monitor.ps1` — launch the gateway + dashboard in a visible window.
- `scripts/katana-proof.ps1` — end-to-end proof that edits land on disk.

## Configure providers

Keys are stored in `katana.db`, not in the repo. Add them out-of-band, e.g.:

```bash
katana providers add --name openrouter --base-url https://openrouter.ai/api/v1 --api-key <key>
```

Never commit `.env`, `*.db`, or key material — `.gitignore` excludes them.

## Tests

```bash
cd src-tauri && cargo test
```

The suite runs fully offline against built-in mock providers.

## License

MIT — see [LICENSE](LICENSE).
