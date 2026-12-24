<img src=".github/legatus.jpg" alt="Thousands of Roman soldiers seen from above, spelling the word Legatus with red shields.">

# Legatus

**Command your army of AI agents.**

Legatus is an open-source orchestrator for AI agents. You give one order. It splits the work between Claude Code, Codex and the other agents you already use, then brings back one report.

**[legatus.piyushbodaa.com](https://legatus.piyushbodaa.com)**

> [!NOTE]
> Legatus is in development, and there is nothing to install yet. This repository holds the website for now. The orchestrator is being written in Rust and will join it here. Watch the repository to hear about the first release.

## The idea

A legatus led a Roman legion on the emperor's behalf. Nobody can brief 5,120 soldiers one at a time, so the order travelled down a chain. One AI agent can only keep so much in mind, so Legatus is designed around the same chain.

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

- **When one fails, the next steps in.** Early legions fought in three lines, and each line took over when the one in front was worn down. Agents crash, stall, and hit their limits. When one does, Legatus tries again, then hands the job to the next agent on your list.
- **Know where everyone is.** Around the AD 90s, a cohort at Vindolanda wrote its strength on a thin sheet of wood: how many were away, unfit, and ready. Legatus should show you that page at any moment, with what it has all cost so far.

It is being built to work with:

- **Coding agents:** Claude Code, Codex, Antigravity, Muse Code, and Hermes Agent
- **Models through an API:** OpenAI, Anthropic, Gemini, and OpenRouter
- **Models on your own machine:** Ollama

## What is here

| Folder | Contents |
| --- | --- |
| [`Legatus.piyushbodaa.com`](Legatus.piyushbodaa.com) | The website |

## Run the website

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
| `src/components/` | The words |
| `type/` | The scripts that draw the headline typeface and the logo |

To add a formation, write a function in `src/legion/formations.ts` that says where everyone stands, then give it a name in `src/stage/orders.ts`.

## Contributing

Ideas and pull requests are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE). The text typeface on the website, Commissioner, is under the [SIL Open Font License](Legatus.piyushbodaa.com/src/fonts/commissioner-OFL.txt).
