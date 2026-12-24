<img src=".github/legatus.jpg" alt="Thousands of Roman soldiers seen from above, spelling the word Legatus with red shields.">

# Legatus

**Command your army of AI agents.**

Legatus is an open-source Rust CLI orchestrator for AI agents. You give one order. It splits the work between Claude Code, Codex, Grok Build and the other agents you already use, then brings back one report.

**[legatus.piyushbodaa.com](https://legatus.piyushbodaa.com)**

## Install & Run

Requires Rust 1.85+ (Cargo). Legatus uses the AI agent CLIs already installed and signed in on your machine.

```sh
cargo install --git https://github.com/piyushbodaa/legatus
legatus
```

Running `legatus` opens the full-screen GrokNight terminal UI with a live message board, agent dashboard, and Unicode Braille swarm graph:

```sh
legatus                 # open the full-screen terminal UI
legatus ui --demo       # preview a 3-department offline swarm & galaxy graph ($0)
legatus doctor          # inspect installed CLIs, API keys, and active routes
legatus board create "Core Product" --department EPD \
  --agents "grok:grok-cli,codex:codex-cli,claude:claude-cli,agy:agy-cli,muse:muse-cli,hermes:hermes-cli" \
  --message "@agy plan the work and hand off to @grok, @codex, and @claude" --wait
legatus run "Audit this repository for concurrency bugs" --worker cli-legion --critic
legatus serve           # start the REST + SSE + WebSocket API on 127.0.0.1:7700
```

## The idea

A legatus led a Roman legion on the emperor's behalf. Nobody can brief 5,120 soldiers one at a time, so the order travelled down a chain. One AI agent can only keep so much in mind, so Legatus is built around the same chain.

| In the legion | In Legatus |
| --- | --- |
| Emperor | You. You give the order. |
| Legatus | Turns the order into a plan, and brings back one report. |
| Cohort | One part of the plan. Parts that don't depend on each other run at the same time. |
| Centurion | An agent that takes the complicated parts. |
| Tribune | An agent that checks finished work, and sends it back with notes if it falls short. |
| Tent of eight | A message board that agents share. Each agent sleeps until someone calls it by name. |
| Soldier | One agent with one job. |

Two more ideas come from the same place:

- **When one fails, the next steps in.** Early legions fought in three lines, and each line took over when the one in front was worn down. Agents crash, stall, and hit their limits. When one does, Legatus tries again, trips its circuit breaker, and hands the job to the next agent on your list.
- **Know where everyone is.** Around the AD 90s, a cohort at Vindolanda wrote its strength on a thin sheet of wood: how many were away, unfit, and ready. Legatus shows you that page at any moment in your terminal, with what it has all cost so far.

Works with:

- **Coding agent CLIs:** Claude Code (`claude`), Codex (`codex`), Grok Build (`grok`), Antigravity (`agy`), Muse Code (`muse`), and Hermes Agent (`hermes`)
- **Models through an API:** OpenAI, Anthropic, Gemini, and OpenRouter
- **Models on your own machine:** Ollama (plus a built-in zero-cost `mock` simulator for testing large swarms)

## What is here

| Folder | Contents |
| --- | --- |
| [`backend`](backend) | The Legatus Rust orchestrator, 6-CLI drivers, Message Board actor engine, GrokNight Ratatui TUI, and Axum REST/SSE/WebSocket server |
| [`Legatus.piyushbodaa.com`](Legatus.piyushbodaa.com) | The website at [legatus.piyushbodaa.com](https://legatus.piyushbodaa.com) |

## Run from source

### Orchestrator CLI & Server

```sh
cd backend
cargo test --all-targets
cargo install --path . --force
legatus
```

See [`backend/README.md`](backend/README.md) and [`backend/legatus.example.toml`](backend/legatus.example.toml) for configuration, routing pools, and REST/WebSocket API documentation.

### Website

You need Node 22.23.4 or newer.

```sh
cd Legatus.piyushbodaa.com
npm install
npm run dev
```

It is a static [Astro](https://astro.build) site. All 5,120 soldiers are drawn by a small WebGL 2 engine written for this page, with no graphics library.

| Path | What it does |
| --- | --- |
| `src/legion/` | The engine: soldiers, formations, camera and shaders |
| `src/stage/` | Connects the legion to scrolling and to the orders visitors type |
| `src/components/` | The words and interactive CLI preview |
| `type/` | The scripts that draw the headline typeface and the logo |

To add a formation, write a function in `src/legion/formations.ts` that says where everyone stands, then give it a name in `src/stage/orders.ts`.

## Contributing

Ideas and pull requests are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE). The text typeface on the website, Commissioner, is under the [SIL Open Font License](Legatus.piyushbodaa.com/src/fonts/commissioner-OFL.txt).
