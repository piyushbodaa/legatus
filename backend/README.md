# Legatus

The program itself: an interface for the terminal, a command line, and an HTTP server, all on top of one engine that starts agent CLIs, follows what they do, and keeps a record of it. It is written in Rust with Ratatui, Tokio, SQLite and Axum.

What it is for, and how to install it, is in the [main README](../README.md).

- [Words](#words)
- [The interface](#the-interface)
- [The command line](#the-command-line)
- [Plans in a file](#plans-in-a-file)
- [Settings](#settings)
- [Agent CLIs](#agent-clis)
- [HTTP API](#http-api)
- [Source](#source)

## Words

| Word | Meaning |
| --- | --- |
| **Order** | What you want done |
| **Campaign** | Everything that came of an order, and of the orders that followed it |
| **Camp** | Where you arrive: the cohorts that are ready, and the campaigns so far |
| **Cohort** | An agent CLI on this machine, such as Claude Code. Choose which ones take part |
| **Formation** | How the agents work together: legion, wedge, circle or open order |
| **Legatus** | The agent that plans the work and writes the report. It comes from the first cohort you chose |
| **Tribune** | A second agent that checks each piece of work, and sends it back if it falls short |
| **Dispatch** | What an agent reports back |
| **March** | Carrying out a plan from a file |
| **Drill** | The same as the real thing, with simulated agents |
| **Muster** | Seeing which agent CLIs are ready |
| **Recall** | Stopping what is running |

## The interface

```sh
legatus                       # open it
legatus "Fix the flaky test"  # open it with this order written down
legatus open                  # open it at the latest campaign
legatus drill                 # try it with simulated agents
```

Write an order at the bottom and press Enter. While agents work you can write the next one: it goes out as soon as this order is done.

| Key | What it does |
| --- | --- |
| `Enter` | Send the order, or open what is chosen |
| `Alt+Enter` | Start a new line |
| `Esc` | Go back |
| `↑` `↓` | Choose a campaign, an agent or a step |
| `PgUp` `PgDn` | Scroll. The wheel works too |
| `Shift+Tab` | Change the formation |
| `Tab` | Cohorts, the map, or the next agent |
| `Ctrl+o` | Take over an agent in its own CLI |
| `Ctrl+g` | The map |
| `Ctrl+t` | Choose cohorts |
| `Ctrl+y` | Copy the report |
| `Ctrl+p` `Ctrl+n` | Earlier orders |
| `Ctrl+c` | Clear. Twice: recall, or quit |
| `Ctrl+x` | All keys |

Type `/` for commands: `/formation`, `/cohorts`, `/tribune`, `/worktrees`, `/budget`, `/march`, `/recall`, `/map`, `/takeover`, `/notes`, `/copy`, `/enlist`, `/halt`, `/advance`, `/dismiss`, `/camp`, `/motion`, `/help` and `/quit`. The start of a name is enough.

Leaving the interface stops the agents that are still at work. It asks first.

Colours follow the terminal: true colour, 256 or 16 colours, and none with `NO_COLOR`. `/motion` turns animation off.

## The command line

| Command | What it does |
| --- | --- |
| `legatus order "…"` | Give an order and follow it here, without the full screen |
| `legatus march plan.json` | Carry out a plan that is written in a file |
| `legatus campaigns` | List campaigns, the latest first |
| `legatus report [id]` | Print a report. `--full` prints everything that happened |
| `legatus open [id]` | Open the interface at a campaign |
| `legatus recall [id]` | Stop a campaign, also one that another window is running |
| `legatus muster` | Show which agent CLIs are ready |
| `legatus drill` | Try everything with simulated agents |
| `legatus board …` | Script campaigns in open order |
| `legatus init` | Write a settings file to start from |
| `legatus serve` | Offer all of this over HTTP |

An id can be shortened to its beginning, and `last` is the latest campaign.

`order` takes these options. `march` takes those from `--with` on.

| Option | What it does |
| --- | --- |
| `-f`, `--formation` | `legion`, `wedge`, `circle` or `open` |
| `--after <id>` | Go on from an earlier campaign, with what it found out |
| `--size`, `--rounds` | How many agents a wedge has, and how many rounds a circle debates |
| `-w`, `--with claude,codex` | Which cohorts take part. The first one plans and reports |
| `-t`, `--tribune` | Have a second agent check each piece of work |
| `--worktrees` | Give each agent a git worktree of its own (alias `--worktree`) |
| `--budget 5` | Stop when this much has been spent, in US dollars |
| `--json` | Print nothing but the whole result, as JSON |

Global flags accepted before any subcommand: `-C` / `--dir <path>` (working folder), `--config <file>`, and `--db <file>`.

The report goes to standard output and everything else to standard error, so `legatus order "…" > report.md` leaves you with the report. The exit code is 0 when the order was carried out.

Budgets count what the CLIs report about their own cost. Some of them report only tokens, and those are not counted.

Open order from a script:

```sh
legatus board create "Billing" \
  --agents "ada:claude-cli:architect,ben:codex-cli:engineer,eve:grok-cli:reviewer" \
  --message "@ada plan the billing service, then hand over to @ben and @eve"
legatus board post <id> "@ben add the missing index"
legatus board graph          # who has written to whom
```

Agents only work while a command runs, so both of these wait until all is quiet.

## Plans in a file

A plan is a list of tasks. A task starts when everything it depends on is done, and gets what those tasks found out.

```json
[
  { "key": "survey", "title": "Find every use of the old client",
    "description": "List the files that import `http_v1`, and how each one uses it." },
  { "key": "server", "title": "Move the server over",
    "description": "Replace `http_v1` with `http_v2` under src/server.", "depends_on": ["survey"] },
  { "key": "worker", "title": "Move the worker over",
    "description": "Replace `http_v1` with `http_v2` under src/worker.", "depends_on": ["survey"] },
  { "key": "tests", "title": "Run all tests",
    "description": "Run the whole test suite, and fix what broke.", "depends_on": ["server", "worker"] }
]
```

A task may also have a `route` (who takes it), a `verification_criteria` (what the tribune looks for), a `use_worktree` and a `priority`. The file can also hold a whole request, with an `objective` and these `tasks`, as in `POST /api/v1/missions`.

## Settings

Legatus works without any. `legatus init` writes a [file](legatus.example.toml) that explains each setting and changes nothing until you do.

| What | Where |
| --- | --- |
| Settings | `./legatus.toml`, or else `~/.config/legatus/legatus.toml` (macOS: `~/Library/Application Support/legatus/legatus.toml`; Windows: `%APPDATA%\legatus\legatus.toml`), or the file named with `--config` |
| Records | `~/.local/share/legatus/legatus.db` (macOS: `~/Library/Application Support/legatus/legatus.db`; Windows: `%LOCALAPPDATA%\legatus\legatus.db`), or `./data/legatus.db` if that exists, or the file named with `--db` |

For safety when running inside untrusted repositories, an implicitly loaded `./legatus.toml` cannot override provider binaries, base URLs, headers, custom CLI commands, extra arguments, or permission-bypass flags (`yolo`, `dangerously_skip_permissions`, etc.). Pass `--config ./legatus.toml` (or `LEGATUS_CONFIG`) explicitly to opt into those settings.

| Variable | Meaning |
| --- | --- |
| `LEGATUS_CONFIG`, `LEGATUS_DB_PATH` | The same as `--config` and `--db` |
| `LEGATUS_HOST`, `LEGATUS_PORT` | Where `legatus serve` listens |
| `LEGATUS_LOG` | A file for messages that help to find a problem |
| `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY` | Turn on the models behind these APIs |
| `OLLAMA_HOST` | Turns on Ollama |

The `[providers]` and the `[routes]` are each taken as a whole: if you list one provider, the others no longer exist.

## Agent CLIs

Legatus runs each CLI in the mode its makers offer for scripts, and reads the events it writes. It uses the sign-in you already have.

| Cohort | How it is started | Session | Worktree |
| --- | --- | --- | --- |
| `claude` | `claude -p --output-format stream-json --verbose --include-partial-messages` | `--resume` | `--worktree` |
| `codex` | `codex exec --json -o <file> -` | `codex exec resume` | `--worktree` |
| `grok` | `grok --prompt-file <file> --output-format stream-json --include-partial-messages` | `--resume` | `--worktree` |
| `antigravity` | `agy --input-format stream-json --output-format stream-json` | `--conversation` | none |
| `muse` | `muse exec --json --prompt-file <file>` | `--session-id` | `--worktree create` |
| `hermes` | `hermes chat --query-file - --oneshot --format stream-json` | `--resume` | `--worktree` |
| `opencode` | `opencode run --format json` | `--session` | `--worktree` |

With worktrees on, a cohort that has none can plan and review, but does not do any of the work.

A second entry for the same CLI, such as `claude-cli-opus` next to `claude-cli`, is the senior of its cohort: it plans, reviews and reports.

When an agent fails, Legatus tries again, and then hands the job to the next cohort. One that keeps failing is left alone for a while.

> **Antigravity**: Google's official Antigravity FAQ & Terms of Service explicitly permit invoking the unmodified `agy` binary in headless mode (`agy -p` / `stream-json`) as a local subagent/worker on your own machine for single-user use. Legatus strictly adheres to this — it spawns only the official local binary and never extracts OAuth tokens, proxies raw inference, or pools accounts across users.

## HTTP API

```sh
legatus serve --host 127.0.0.1 --port 7700
```

The server has no sign-in. Whoever can reach it can start agents on your machine, so keep it on `127.0.0.1`, and only run it while you need it. Cross-origin requests are disallowed by default; set `[server] cors_origins` to allow specific origins.

Here a legion, wedge, circle or march is a *mission*, and a campaign in open order is a *board*.

| Method | Endpoint | Purpose |
| --- | --- | --- |
| `GET` | `/health` | Health, and the agent CLIs that are ready |
| `GET` | `/api/v1/providers` | All providers, whether they are ready, and what they are doing |
| `GET` | `/api/v1/routes` | Routes, and who is ready to take them |
| `GET` | `/api/v1/stats` | Totals |
| `POST` | `/api/v1/missions` | Start a mission (`?wait=true` waits for the report) |
| `GET` | `/api/v1/missions`, `/api/v1/missions/{id}` | List missions, or read one |
| `POST` | `/api/v1/missions/{id}/cancel`, `/replay` | Stop a mission, or do it again |
| `GET` | `/api/v1/missions/{id}/tasks`, `/runs`, `/events`, `/blackboard`, `/messages` | What is known about a mission |
| `PUT` | `/api/v1/missions/{id}/blackboard/{key}` | Write a shared blackboard entry on a mission |
| `POST` | `/api/v1/missions/{id}/messages` | Send a message to a mission's agents |
| `GET` | `/api/v1/missions/{id}/stream`, `/ws` | Live events, as SSE or over a WebSocket |
| `POST` | `/api/v1/boards` | Create a board and enlist agents (`?wait=true` waits until all is quiet) |
| `GET` | `/api/v1/boards`, `/api/v1/boards/{id}` | List boards, or read one with its agents and messages |
| `POST` | `/api/v1/boards/{id}/agents` | Enlist an agent |
| `POST` | `/api/v1/boards/{id}/agents/{handle}/stop` | Stop an agent |
| `GET`, `POST` | `/api/v1/boards/{id}/messages` | List messages, or post one (`?wait=true` waits until all is quiet) |
| `POST` | `/api/v1/boards/{id}/pause`, `/resume`, `/stop` | Halt, carry on, or stop everyone at once |
| `GET` | `/api/v1/boards/{id}/graph`, `/api/v1/graph` | Who has written to whom, on one board or on all |
| `GET` | `/api/v1/boards/{id}/stream`, `/ws` | Live events of a board |
| `GET` | `/api/v1/ws` | Live events of everything |

## Source

| Path | What it does |
| --- | --- |
| `src/army.rs` | Cohorts and formations: turns an order into a request for the engine |
| `src/orchestrator/` | Missions: planning, tasks and their dependencies, reviews, the report |
| `src/board.rs` | Open order: agents that sleep until they are named |
| `src/router/` | Who takes a job, and who steps in when that fails |
| `src/providers/` | One driver for each CLI and API. `cli.rs` runs any CLI, `tool.rs` puts tool calls into words, `drill.rs` is the simulation |
| `src/store.rs` | The record of everything, in SQLite |
| `src/tui/` | The interface. `model.rs` turns events into a campaign, `app.rs` handles keys, `draw/` paints |
| `src/cli/` | The command line |
| `src/api/` | The HTTP server |
| `tests/streams/` | What each CLI writes, for the tests of the drivers |

```sh
cargo run -- drill
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
```

The tests start no agents and cost nothing.
