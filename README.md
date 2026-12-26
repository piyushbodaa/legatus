<img src=".github/legatus.jpg" alt="Thousands of Roman soldiers seen from above, spelling the word Legatus with red shields.">

# Legatus

**Command your army of AI agents.**

You give one order. Legatus splits the work between Claude Code, Codex, Grok Build and the other agents you already use, shows you what each of them is doing, and brings back one report.

**[legatus.piyushbodaa.com](https://legatus.piyushbodaa.com)**

<img src=".github/legatus-cli.gif" alt="Legatus in a terminal. An order goes out, a plan of five tasks appears, agents from different CLIs work on them side by side, and one report comes back.">

## Install

You need at least one agent CLI that is installed and signed in.

```sh
curl -fsSL https://legatus.piyushbodaa.com/install | sh
legatus
```

Or build from source with [Rust](https://rustup.rs) 1.89+:

```sh
cargo install --quiet --locked --git https://github.com/piyushbodaa/legatus
```

To look around first, run `legatus drill`. It plays a whole campaign with simulated agents. Nothing is read or changed.

## Give an order

Run `legatus` in your project, write what you want, and press Enter. One agent makes a plan, the others each take a part, and you can watch any of them, or take one over in its own CLI.

| Key | What it does |
| --- | --- |
| `Enter` | Send the order, or open what is chosen |
| `↑` `↓` | Choose a campaign, an agent or a step |
| `Shift+Tab` | Change the formation |
| `Ctrl+t` | Choose which cohorts take part |
| `Ctrl+g` | See the map: who waits for whom |
| `Ctrl+o` | Take over: open an agent's own CLI, in the same session |
| `Ctrl+c` twice | Recall everyone. When nobody is at work, leave |
| `/` | All commands |
| `Ctrl+x` | All keys |

Everything also works without the full screen:

```sh
legatus order "Find out why the login test is flaky, and fix it"
legatus order "Review the last commit" --formation wedge --with claude,codex
legatus order "Write the release notes" --after last > notes.md   # the latest of this project
legatus campaigns      # what has been done so far
legatus report last    # read a report again
legatus muster         # which agent CLIs are ready
```

## Formations

A formation is how the agents work together.

| Formation | What happens |
| --- | --- |
| **Legion** | One agent plans, the others each take a part. Parts that don't wait for each other run at the same time. |
| **Wedge** | Several agents take the same order, each from its own angle. |
| **Circle** | Agents debate in rounds, then settle on an answer. |
| **Open order** | Agents stay, talk to each other, and sleep until somebody calls them by name: `@codex look at this`. |

If you already have a plan, write it in a file and let them march: `legatus march plan.json`.

## The idea

A legatus led a Roman legion on the emperor's behalf. Nobody can brief 5,120 soldiers one at a time, so the order travelled down a chain. One AI agent can only keep so much in mind, so Legatus is built around the same chain.

| In the legion | In Legatus |
| --- | --- |
| Emperor | You. You give the order. |
| Legatus | The agent that turns the order into a plan, and writes the report. |
| Tribune | A second agent that checks finished work, and sends it back with notes if it falls short. You decide whether there is one. |
| Cohort | All agents of one kind, such as Claude Code or Codex. |
| Soldier | One agent with one part of the plan. |
| Camp | Where you arrive: the cohorts that are ready, and the campaigns so far. |
| Campaign | Everything that came of an order. |

Two more ideas come from the same place:

- **When one fails, the next steps in.** Early legions fought in three lines, and each line took over when the one in front was worn down. Agents crash, stall, and hit their limits. When one does, Legatus tries again, and then hands the job to the next cohort.
- **Know where everyone is.** Around the AD 90s, a cohort at Vindolanda wrote its strength on a thin sheet of wood: how many were away, unfit, and ready. Legatus shows you that page at any moment, with the time and the tokens it has all taken so far.

## Works with

- **Agent CLIs:** Claude Code (`claude`), Codex (`codex`), Grok Build (`grok`), Antigravity (`agy`), Muse Code (`muse`), Hermes Agent (`hermes`) and OpenCode (`opencode`). Legatus starts the real program with your own sign-in, and never touches your credentials. Any other command that takes a prompt and prints an answer can be added in the settings.

Agents work in the folder where you start Legatus, with nobody there to answer their questions. What they may do without asking is up to the settings for each CLI. As they come, agents may edit files and run commands, within the limits of each CLI's own automatic mode. So start from a clean branch, or give each agent a git worktree of its own with `/worktrees`. Each part then starts with the changes of the parts it needs, and the report names the branch that has everything, for you to merge. Worktrees start from your last commit, so commit first what the agents should see.

## What is here

| Folder | Contents |
| --- | --- |
| [`backend`](backend) | Legatus itself, in Rust. Its [README](backend/README.md) covers every command and setting |
| [`Legatus.piyushbodaa.com`](Legatus.piyushbodaa.com) | The website at [legatus.piyushbodaa.com](https://legatus.piyushbodaa.com) |

## Run from source

### Legatus

```sh
cd backend
cargo run -- drill
cargo test --all-targets
```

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
| `src/components/` | The words, and the preview of the terminal |
| `type/` | The scripts that draw the headline typeface and the logo |

To add a formation, write a function in `src/legion/formations.ts` that says where everyone stands, then give it a name in `src/stage/orders.ts`.

## Contributing

Ideas and pull requests are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE). The text typeface on the website, Commissioner, is under the [SIL Open Font License](Legatus.piyushbodaa.com/src/fonts/commissioner-OFL.txt).
