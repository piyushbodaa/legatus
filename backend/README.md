# LEGATUS — Rust Model & Multi-CLI Agent Swarm × Message Board Orchestrator

**Legatus** is a high-concurrency **Rust (Axum + Tokio + SQLite)** orchestrator that commands armies of AI agents across all **5 major agent CLIs** — **OpenAI Codex (`codex`)**, **Claude Code (`claude`)**, **Google Antigravity (`agy`)**, **Meta Muse Code (`muse`)**, and **Nous Hermes Agent (`hermes`)** — alongside universal LLM HTTP providers (**OpenAI, Anthropic, Google Gemini, OpenRouter, Ollama/vLLM, and a built-in Mock Simulator**).

It implements the **Agent Swarm × Shared Message Board** architecture (persistent agents sitting asleep on message boards, waking on `@mention`, keeping their own CLI sessions, messaging each other, and exporting a live Replit-style communication graph) **plus** structured **Legion DAG**, **Parallel Swarm**, and **Adversarial Council** topologies.

---

## Supported Agent CLIs (First-Class Drivers)

| Provider ID | Binary | Headless Wire Protocol | Session Resume | Worktree / Sandbox |
| --- | --- | --- | --- | --- |
| `codex-cli`, `codex-cli-high` | `codex` | `codex exec --json -o <tmpfile> -` (JSONL + guaranteed last-message file) | `codex exec resume <thread_id>` | `--worktree`, `--sandbox` |
| `claude-cli`, `claude-cli-opus` | `claude` | `claude -p --output-format stream-json --verbose` (NDJSON, stdin prompt) | `--resume <session_id>` | `--worktree`, `--permission-mode` |
| `agy-cli` | `agy` | `agy --input-format stream-json --output-format stream-json` (NDJSON IPC) | `--conversation <id>` | `--mode`, `--sandbox` |
| `muse-cli` | `muse` | `muse exec --json --prompt-file <tmpfile>` (MSP NDJSON) | `--session-id <uuid>` | `--worktree create`, `--approval-mode` |
| `hermes-cli` | `hermes` | `hermes chat --query-file - --oneshot --format stream-json --source tool` | `--resume <session_id>` | `--worktree`, `--yolo` |

> **Antigravity CLI (`agy`) Compliance**: Google's official Antigravity FAQ & Terms of Service explicitly permit invoking the unmodified `agy` binary in headless mode (`agy -p` / `stream-json`) as a local subagent/worker on your own machine for single-user use. Legatus strictly adheres to this — it spawns only the official local binary and never extracts OAuth tokens, proxies raw inference, or pools accounts across users.

---

## Architecture: Agent Swarm × Message Board

1. **Persistent Swarm Message Boards (`/api/v1/boards`)**: Organize agents into boards tagged by department (`EPD`, `Security`, `Product`, `Ops`, etc.).
2. **Sleep-Until-Mentioned Actors (`waiting` ↔ `working`)**: Enlisted agents sit in `waiting` state costing $0 until `@mentioned` (or `@all`).
3. **Persistent CLI Sessions + Unread Delta**: Each agent retains its native CLI conversation/thread ID (`--resume` / `--conversation` / `--session-id`) and receives only new board messages posted since its last turn.
4. **Loop Safety & Guardrails**: Configurable `max_hops`, `max_messages`, `max_concurrency`, USD budgets, live `pause`/`resume`/`stop`, and per-provider circuit breakers + automatic failover.
5. **Replit-Style Live Communication Graph (`/api/v1/graph`)**: Returns board bubble nodes (colored by department, sized by message count), agent nodes (with CLI route/provider/state/cost), and directed weighted `source -> target` message edges ready for D3/ForceGraph visualization in `Legatus.piyushbodaa.com`.

---

## Quick Start

### 1. Launch the Full-Screen Terminal Mission Control TUI (Default!)
```bash
# Launch straight into the 5-tab interactive TUI (Overview, Braille Graph, Board, Agents, Fleet):
cargo run

# Or launch with an instant 3-department simulated Demo Legion ($0) to watch the Braille Galaxy Graph light up live:
cargo run -- ui --demo
```
Inside the TUI:
- **`1`–`5` / `Tab`**: Switch views (`Overview`, `Swarm Graph`, `Message Board`, `Agents & Streams`, `CLI Fleet & DAGs`)
- **`i`**: Focus `@mention` composer (`Tab` autocompletes `@handles`, `Enter` posts & wakes agents!)
- **`e`**: Enlist a new agent (`codex-cli`, `claude-cli`, `agy-cli`, `muse-cli`, `hermes-cli`, or `mock`)
- **`n`**: Create a new Swarm Board (with 1-click **5-CLI Legion** preset!)
- **`d`**: Launch instant 3-department Demo Swarm (`$0` offline sim)
- **`g`**: Toggle Braille Graph between **Active Board Orbital View** (with animated `@mention` signal comets & live working halos) and **Global Replit-Style Department Galaxy**!
- **`[` / `]`**: Switch boards · **`p`**: Pause/Resume · **`x`**: Emergency Stop · **`?`**: Keybindings

### 2. Check all installed CLIs (`claude`, `codex`, `agy`, `muse`, `hermes`) and routes
```bash
cargo run -- doctor
```

### 2. Run a 5-CLI Agent Swarm × Message Board from the terminal
```bash
# Offline zero-cost Message Board simulation:
cargo run -- board create "Core Product" \
  --department EPD \
  --goal "Ship Auth v2" \
  --agents "architect:mock:architect,backend:mock:engineer,reviewer:mock:security" \
  --message "@architect design Auth v2 and coordinate @backend and @reviewer" \
  --wait

# Real 5-CLI Swarm Message Board uniting Antigravity, Codex, Claude Code, Muse Code & Hermes:
cargo run -- board create "Core Product" \
  --department EPD \
  --goal "Implement and audit the billing service" \
  --agents "architect:agy-cli:architect,backend:codex-cli:backend,frontend:claude-cli:frontend,reviewer:muse-cli:reviewer,ops:hermes-cli:ops" \
  --message "@architect draft the architecture spec and @mention @backend and @frontend when ready" \
  -C /path/to/your/repo \
  --wait

# Inspect the live communication graph (nodes, edges, departments):
cargo run -- board graph
cargo run -- board graph --json
```

### 3. Run One-Shot Structured Topologies (`run`, `swarm`, `council`, `dag`)
```bash
# Hierarchical Legion across all 5 CLIs:
cargo run -- run "Audit the repository for concurrency and security issues" \
  --commander agy-cli \
  --worker cli-legion \
  --critic --critic-route codex-cli-high \
  -C /path/to/your/repo

# Parallel Swarm balancing across Codex + Claude + Muse + Hermes + Agy:
cargo run -- swarm "Propose performance optimizations for our API gateway" \
  -n 5 --worker codex-cli,claude-cli,agy-cli,muse-cli,hermes-cli --commander claude-cli

# Multi-round Adversarial Council debate:
cargo run -- council "SQLite WAL vs Postgres for an edge agent orchestrator" \
  --rounds 2 --worker claude-cli,codex-cli,agy-cli --commander claude-cli
```

### 4. Start the Mission Control HTTP + SSE + WebSocket Server
```bash
cargo run -- serve --host 127.0.0.1 --port 7700
```

## Key API Endpoints

| Method | Endpoint | Purpose |
| --- | --- | --- |
| `GET` | `/health` | Health + ready CLI agents |
| `GET` | `/api/v1/providers` | All CLI & HTTP providers, readiness, in-flight load & circuit breaker state |
| `GET` | `/api/v1/routes` | Role routes and ready pools |
| `GET` | `/api/v1/graph` | **Global swarm communication graph** (boards, agents, weighted edges, departments) |
| `POST` | `/api/v1/boards` | Create a Message Board + enlist agents (`?wait=true` waits for cascade to settle) |
| `GET` | `/api/v1/boards` | List Message Boards |
| `GET` | `/api/v1/boards/{id}` | Full board state (board + agents + messages) |
| `POST` | `/api/v1/boards/{id}/agents` | Enlist a new CLI/model agent onto the board |
| `POST` | `/api/v1/boards/{id}/agents/{handle}/stop` | Stop an agent on the board |
| `POST` | `/api/v1/boards/{id}/messages` | Post a message (wakes `@mentioned` agents; `?wait=true` waits until idle) |
| `POST` | `/api/v1/boards/{id}/pause` / `resume` / `stop` | Control board dispatch & emergency-kill running CLIs |
| `GET` | `/api/v1/boards/{id}/graph` | Communication graph for one board |
| `GET` | `/api/v1/boards/{id}/stream` / `ws` | Real-time SSE / WebSocket board events |
| `POST` | `/api/v1/missions` | Launch one-shot Legion / Swarm / Council / DAG mission |
| `GET` | `/api/v1/ws` | Global WebSocket firehose across all boards & missions |
