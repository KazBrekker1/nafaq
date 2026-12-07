# Contributing to Nafaq

Thanks for helping. Bug reports, fixes and ideas are all welcome.

## Reporting bugs

[Open an issue](https://github.com/KazBrekker1/nafaq/issues/new/choose) with your platform, Nafaq version (shown on Home and in Settings) and what happened. For call or connection problems, attach the log from **Settings → Copy log**; it has connection and media statistics and Node IDs, never message text or media.

Security problems go through [SECURITY.md](SECURITY.md), not public issues.

## Development setup

You need [Bun](https://bun.sh), [Rust](https://rustup.rs) (stable) and the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your OS. For Android: Java 17, the Android SDK and NDK 26.1.

```bash
bun install
bun run tauri:dev
```

## Project layout

| Path | What's there |
| --- | --- |
| `app/` | The interface: Nuxt 4 pages, components and composables |
| `app/composables/media/` | Camera and microphone capture, playback, the media socket to Rust |
| `src-tauri/src/` | The Rust backend: Iroh node, connections, calls, DMs, presence, codecs, storage |
| `src-tauri/src/connection/` | Connection manager and DM delivery |
| `src-tauri/gen/android/` | Android project (foreground call service, bridge) |
| `deploy/iroh-relay/` | The relay deployment |
| `docs/` | Goals, design references, relay docs |
| `site/` | The website (GitHub Pages) |

## Before you open a pull request

```bash
bun run nuxt typecheck
bun run test
cd src-tauri && cargo test
```

- Keep pull requests focused on one change.
- Commit messages follow [Conventional Commits](https://www.conventionalcommits.org): `fix(call): …`, `feat(dm): …`.
- Read [`docs/GOALS.md`](docs/GOALS.md). Nafaq stays standalone: no accounts, no signaling or message servers, no public relay fallback.
- UI changes should keep the existing look (dark neutral, violet accent, flat surfaces) and work on phones and wide desktops.

## Testing calls without a second device

`src-tauri/src/media_bot.rs` runs a headless call peer that sends a test tone and a moving video pattern:

```bash
cd src-tauri && cargo test media_bot -- --ignored --nocapture
# in another terminal: the app joins the bot's call automatically
NAFAQ_DEV_AUTOJOIN="$(cat /tmp/nafaq-bot-ticket.txt)" bun run tauri:dev
```

## Releases

Maintainers release by bumping the version (`bunx bumpp`) and pushing a commit to `main` whose message contains `[build]`. GitHub Actions builds every platform, signs the updates and publishes the release.

## License

By contributing, you agree that your contributions are licensed under the [AGPL-3.0](LICENSE).
