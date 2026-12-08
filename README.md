<div align="center">

<img src="assets/icon.svg" width="96" alt="AI Slope icon">

# AI Slope

**Know what is left of your AI plans before you run out.**

A macOS menu bar app for people who code with Claude Code, ChatGPT (Codex) and Antigravity.

![macOS 13+](https://img.shields.io/badge/macOS-13%2B-black?logo=apple)
![Built with Rust](https://img.shields.io/badge/built%20with-Rust-orange?logo=rust)
![License: MIT](https://img.shields.io/badge/license-MIT-blue)

[Install](#install) · [What it shows](#what-it-shows) · [Alerts](#alerts) · [Build and run](#build-and-run) · [Privacy](#privacy) · [Support](#support)

</div>

<p align="center">
  <img src="docs/tour.gif" width="300" alt="A tour of AI Slope: every page drawing in, from plan limits and token use to history, sessions and the Mac's resources">
</p>

<p align="center">
  <img src="docs/tokenomics.png" width="270" alt="The Tokenomics tab: tokens today, and what is left of each plan">
  <img src="docs/detail.png" width="270" alt="A tool's page: plan limits, and daily cost for the last 7 days">
  <img src="docs/history.png" width="270" alt="History: 90 days of token use as stacked bars">
</p>

<p align="center">
  <img src="docs/sessions-window.png" width="820" alt="The sessions window: memory used by each AI session and app">
</p>

<p align="center">
  <img src="docs/sessions.png" width="270" alt="The Sessions tab: memory used by each AI tool">
  <img src="docs/system.png" width="270" alt="The System tab: free disk space, memory, processor and swap">
</p>

<p align="center"><sub>Screenshots show demo data.</sub></p>

## Why

AI coding plans come with limits that reset every few hours, every week or every month, and each tool counts them its own way. It is easy to hit a wall in the middle of work, or to let a week's limit expire unused.

Running several sessions at once adds a second problem: AI tools can drain your Mac's free memory, CPU and disk much faster than you expect.

AI Slope puts all of it in one place in your menu bar:

- **AI model usage**: what is left of every plan, whether your pace will outlast it, and what you used by day, model and project, priced at API rates.
- **A task manager for AI sessions**: every running session, what it is using, and what it left behind.
- **System resources**: the memory, CPU and disk your Mac has left, and how much of it your AI tools are taking.

It reads the logs these tools already keep on your Mac. Nothing leaves your machine unless you turn on sharing.

## What it shows

**Tokenomics**: AI model usage

- Tokens used today, and what they would cost at API list prices.
- What is left of each plan limit (5-hour, weekly, monthly), with a tick marking where an even pace would be.
- A page per tool: daily cost for the last 7 days, and the split by model, project and token type.
- History: daily use as bars or a calendar, and how full each limit was when it reset.
- Credit or monthly spend for API keys you add (OpenRouter, Anthropic, OpenAI).

**Sessions**: a task manager for your AI sessions

- Memory, CPU and disk used by each running AI session and everything it started: Claude Code, ChatGPT, Antigravity and Gemini CLI.
- Processes left behind by sessions that have ended.
- Optional notices to the sessions themselves when one uses heavy resources or leaves processes running. See [Telling sessions](#telling-sessions).

**System**: what your AI tools leave of your Mac

- How much of your memory the AI tools are using, as a share of your RAM. With several sessions open, this is what runs out first.
- Free disk space, memory pressure, processor load and swap.
- Free disk space in the menu bar, colored when it runs low.

## Alerts

AI Slope warns you once, then stays quiet until something changes.

- A plan limit that will run out before it resets, at your current pace.
- A plan limit that will reset with much of it unused.
- A limit running low, or one that a provider seems to have lowered.
- A single session spending a limit fast.
- Low disk space or memory.
- An API key's credit or budget running out.
- Good news: a limit that reset early, or a free reset banked for you.

Alerts appear as macOS notifications, a dot in the menu bar and a card in the app. Each one can be snoozed or closed. Quiet hours hold notifications until morning.

## Telling sessions

AI Slope can tell an AI session that it is using heavy resources, or that it left processes running, so the session can report it to you. It is one switch in the sessions window, and each row also has a **Tell session** button.

Every notice tells the session to stop, pause or change nothing until you approve it. Command lines quoted in a notice have anything that looks like a key, token or password taken out.

How a notice reaches each tool:

| Tool | Delivered by | Covers |
|---|---|---|
| Claude Code | The companion Claude Code mod, `mod/session-resources` | Heavy use and leftover processes |
| ChatGPT (Codex) | A hook, `hooks/codex-hooks.json` | Heavy use |
| Antigravity | A hook, `hooks/antigravity-hooks.json` | Heavy use |

To set up the mod, open Settings in AI Slope, then AI usage, and click **Set up…** under "Claude Code mod". AI Slope shows the command it will run, copies the mod to its data folder and registers it with Claude Code. New Claude Code sessions then load it. `--set-up-claude-mod` on the command line does the same.

Without the app's button, one line in Claude Code installs it from this repository:

```
/plugin install session-resources --marketplace erdemozkan/AISlope
```

The mod's own [README](mod/session-resources/README.md) says what else it does.

To set up the hooks:

1. Copy `target/AI Slope.app` to `/Applications`, or edit the path in the two hook files to where your app is.
2. Copy `hooks/codex-hooks.json` to `~/.codex/hooks.json` and `hooks/antigravity-hooks.json` to `~/.gemini/config/hooks.json`. If you already have a hooks file there, merge the entries into it.
3. In Codex, run `/hooks` and trust the new hook. Codex ignores it until you do.

A tool gets notices only after its hook has run once, so send it one message after setting up.

## Install

AI Slope is in beta. Download `AI-Slope-0.1.0-beta.dmg` from [Releases](https://github.com/erdemozkan/AISlope/releases), open it and drag AI Slope to Applications. It runs on Apple silicon and Intel Macs with macOS 13 or later.

This beta is not signed by Apple yet, so the first time you open it macOS says it can't check it. To open it anyway:

1. Open AI Slope once and click **Done** on the warning.
2. In System Settings, open **Privacy & Security**, scroll down and click **Open Anyway** next to AI Slope.

Or, in Terminal:

```bash
xattr -dr com.apple.quarantine "/Applications/AI Slope.app"
```

A signed and notarized build follows shortly.

AI Slope lives in the menu bar: it has no Dock icon and no window until you click it.

## Requirements

- macOS 13 or later.
- Rust 1.85 or later, and the Xcode command line tools, to build it.
- At least one of Claude Code, ChatGPT (its Codex coding agent) or Antigravity. Gemini CLI sessions show in the Sessions tab too.

## Build and run

```bash
git clone https://github.com/erdemozkan/AISlope.git
cd AISlope
scripts/bundle.sh
open "target/AI Slope.app"
```

`scripts/bundle.sh` builds a release binary and wraps it as `target/AI Slope.app`. Add `--universal` for a build that runs on both Apple silicon and Intel.

The script signs the app with an Apple Development identity if your Mac has one, and ad hoc otherwise (`AISLOPE_SIGN_ID=-` forces ad hoc). With an ad hoc signature, macOS asks for Keychain access again after every rebuild.

To make a disk image to install from, run `scripts/dmg.sh`. It builds the app for both kinds of Mac and writes `target/AI Slope <version>.dmg`, holding the app and a shortcut to Applications. With a Developer ID Application certificate in your Keychain the image is signed for other people's Macs, and the script prints the notarizing step. Without one, the image opens on your own Mac only.

Run the tests with:

```bash
cargo test
```

## Where the numbers come from

| Source | What is read |
|---|---|
| Claude Code | `~/.claude/projects/**/*.jsonl` for tokens; running `claude` processes for sessions |
| ChatGPT | Codex's logs, `~/.codex/sessions/**/rollout-*.jsonl`, for tokens and the plan limit |
| Antigravity | Its own records for tokens; its local hub (`agy --hub`) for plan limits |
| API keys | Each provider's own usage API, every 15 minutes |

Costs are estimates: tokens multiplied by the provider's API list prices. A flat-rate plan is not billed this way.

## Privacy

- Everything is read and kept on your Mac, in `~/Library/Application Support/DiskBar/`.
- API keys are stored in the macOS Keychain, never in files, and are sent only to their own provider.
- The Antigravity hub token is read when needed, sent only to `127.0.0.1`, and never stored.
- **Sharing is off by default.** If you turn it on in Settings, AI Slope sends daily token and request totals per tool and model once a day, under a random id, for the public averages at [bristolwrites.com/aislope](https://bristolwrites.com/aislope). It never sends project names, prompts, costs or account details. You can delete what was sent from Settings.

To see exactly what would be sent:

```bash
target/release/aislope --share-preview
```

## Command line

The same binary prints its data, for scripts and other tools.

| Flag | Prints |
|---|---|
| `--usage-json` | Tokens, costs and plan limits, as JSON |
| `--history-json` | The daily record, as JSON |
| `--sessions` | Running Claude sessions and their resource use, as text |
| `--json` | Every AI session and its processes, as JSON |
| `--share-preview` | What sharing would send, as JSON |
| `--print` | Disk, memory and swap figures, as text |
| `--hook codex` or `--hook antigravity` | For that tool's hook: the notices queued for the session it runs in |
| `--help` | All options |

## Known limits

- Claude's 5-hour and weekly limits are not in Claude Code's logs. They come from the companion Claude Code mod in `mod/session-resources`, while a Claude Code session with the mod is running. Without it, Claude's tokens and costs show, but its limit bars stay empty and Claude sessions get no notices.
- ChatGPT and Antigravity sessions are told about heavy use only: processes they leave running can't be traced back to them yet.
- macOS only.
- Internally the app still uses its first name, DiskBar, for its bundle id, data folder and executable, so that existing settings carry over.

## Support

AI Slope is free. If it saves you a surprise limit or a full disk, you can [support it on Ko-fi](https://ko-fi.com/bristolwrites/goal?g=0).

## License

[MIT](LICENSE).
