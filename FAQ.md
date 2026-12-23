# Frequently Asked Questions

## What is SimpleWarp?

A fork of [warpdotdev/warp](https://github.com/warpdotdev/warp) that runs entirely locally. See
[README.md](README.md).

## What does it drop?

Everything that needed a Warp-hosted service: login and accounts, Warp Drive sync, teams and
sharing, cloud and ambient agents, session sharing, telemetry, crash reporting, auto-update, the
MCP gallery, and the server-side AI harness. Computer use is gone too.

## Where does AI come from?

From your own provider key. The `local_inference` crate builds the requests and streams the
replies; the model calls tools (shell commands, file reads and edits, grep, glob) that the client
runs. The AI provider is the only network destination.

## What network traffic is left?

- Requests to the AI provider you configure.
- LSP server installs, only when you ask for one (downloads from GitHub or npm).
- `gh` polling for the current branch's pull request, only while a PR chip is visible.
- MCP servers you add yourself, including their OAuth callback on loopback.

Remote images named in markdown or notebooks are never fetched.

## How do I build and run it?

```bash
./script/bootstrap
cargo run
```

`script/bundle_simplewarp` builds a macOS `.app`. See [AGENTS.md](AGENTS.md) for the engineering
guide.

## macOS says it cannot verify the app

The macOS app is ad-hoc signed but not notarized by Apple, so Gatekeeper blocks the first launch of
a downloaded copy. Since macOS 15, right-click → **Open** no longer gets around it. Pick one:

- **Terminal:** move the app to `/Applications`, then clear the quarantine flag:

  ```bash
  xattr -dr com.apple.quarantine /Applications/SimpleWarp.app
  ```

- **System Settings:** open the app once and dismiss the warning, then go to **System Settings →
  Privacy & Security**, scroll to **Security** and click **Open Anyway** next to the SimpleWarp
  message.

You do this once per downloaded version. A build you make yourself opens directly.

## Does it update itself?

No. Check [Releases](https://github.com/wynn5a/simplewarp/releases/latest) for new versions.

## Can I still open old Warp data?

Saved conversations load. Cloud-object rows that only have a server id, team-owned rows and
preference objects are no longer loaded. [simplify-specs/plan-p2.md](simplify-specs/plan-p2.md)
records what changed.

## Licensing

The client is [AGPL v3](LICENSE-AGPL) and the UI framework crates (`warpui_core`, `warpui`) are
[MIT](LICENSE-MIT), as upstream. Using SimpleWarp as your terminal doesn't trigger AGPL's
obligations; they apply if you modify it and distribute or host the modified version.
