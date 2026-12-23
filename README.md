<div align="center">

<img src="app/channels/stable/icon/no-padding/256x256.png" alt="SimpleWarp icon" width="128">

# SimpleWarp

### Beautiful. Agent-native. Private.

**The terminal you love, with an agent that answers only to you.**<br>
No account. No cloud. No telemetry.

[![Latest release](https://img.shields.io/github/v/release/wynn5a/simplewarp?label=release&color=b24a1b)](https://github.com/wynn5a/simplewarp/releases/latest)
![Platforms](https://img.shields.io/badge/macOS%20%C2%B7%20Linux%20%C2%B7%20Windows-111211)
[![License](https://img.shields.io/badge/license-AGPL%20v3%20%2B%20MIT-6b6f68)](#license)

[**⬇ Download**](https://github.com/wynn5a/simplewarp/releases/latest) &nbsp;·&nbsp;
[What's new](#whats-new) &nbsp;·&nbsp;
[Build it](#build-it) &nbsp;·&nbsp;
[FAQ](FAQ.md)

<a href=".github/assets/simplewarp-intro.mp4">
  <img src=".github/assets/simplewarp-intro.webp" alt="SimpleWarp, a 46-second introduction filmed from the real app" width="100%">
</a>

<sub>▶ 46 seconds, filmed from the real app. Click to watch with sound.</sub>

</div>

## Beautiful.

**A terminal you'll want to look at all day.** Written in Rust, drawn on the GPU. Every command is
its own block. Every theme is yours to change.

<img src=".github/assets/simplewarp-themes.webp" alt="Nine SimpleWarp themes side by side" width="100%">

## Agent-native.

**Ask on the line where you type commands.** It reads your code, runs your tests, finds the bug and
fixes it. You decide what needs your approval.

<img src=".github/assets/simplewarp-agent.webp" alt="The agent proposes a one-line fix as a diff and waits for approval" width="100%">

- **Your key, your model.** Anthropic, OpenAI, Google, or any OpenAI-compatible endpoint, even one
  on your own machine.
- **Plug in your tools.** MCP servers work out of the box.

## Private.

**Your terminal is none of our business.** There is no sign-in screen, and nothing to opt out of.

| 0 | 940,000 | 100% |
|:---:|:---:|:---:|
| accounts, trackers, crash reports | lines of cloud-only code, deleted | of your sessions and history, on your own disk |

Prompts go straight to the model you pick, with nothing in between.
[See every connection it can make →](FAQ.md#what-network-traffic-is-left)

## What's new

### 🤖 A new local agent

Rebuilt natively in Rust, and the whole loop runs on your machine. It remembers every step, compacts
long conversations by itself, takes your steering mid-task and shrugs off rate limits.

### ⚡ A new terminal protocol: OSC 7501

Stop checking tabs. Programs now tell SimpleWarp what they're doing: **working, blocked, done or
failed**, right on the tab. Look away, and you get a notification the moment one needs you. Claude
Code speaks it natively, and any script can with a single escape sequence.
[Read the spec →](https://www.superlogical.com/rex/docs/build/program-status)

### 🎨 A new icon, a new brand

One terminal, split by a warp curve, in weathered rust orange. SimpleWarp finally looks like itself.

### And more

- **OpenAI Responses API.** Now supported for custom endpoints.
- **Context at a glance.** Live capsules show how full the context is. Click to compact.
- **Your next command, already waiting.** Learned from your own history. No model, no network.

## Get it

**[Download the latest release](https://github.com/wynn5a/simplewarp/releases/latest)** for macOS
(Apple silicon), Linux or Windows (x86_64). Add your API key in **Settings → SimpleWarp Agent**, and
go.

> **On macOS**, run this once after moving the app to `/Applications`
> ([why?](FAQ.md#macos-says-it-cannot-verify-the-app)):
>
> ```bash
> xattr -dr com.apple.quarantine /Applications/SimpleWarp.app
> ```

## Build it

```bash
./script/bootstrap   # once
cargo run
```

Want to hack on it? Start with [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md).

## Thank you, Warp

SimpleWarp is a fork of [Warp](https://github.com/warpdotdev/warp), and nearly everything good in it
was built by the Warp team. They reimagined what a terminal could be, then opened the source. This
project exists only because they did.

If you want accounts, team sharing, cloud agents or a supported, auto-updating app,
**[get Warp](https://www.warp.dev)**. It is a wonderful product.

To the Warp team: thank you for building it, and for sharing it. 🧡

The local agent's design comes from [pi](https://github.com/badlogic/pi-mono). Thank you, too.

## License

[AGPL v3](LICENSE-AGPL), with the UI framework (`warpui_core` and `warpui`) under
[MIT](LICENSE-MIT), same as upstream. "Warp" is a trademark of its owners; SimpleWarp is an
independent fork, not affiliated with or endorsed by Warp. Found a vulnerability? See
[SECURITY.md](SECURITY.md).
