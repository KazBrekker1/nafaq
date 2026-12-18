<p align="center">
  <img src="src-tauri/icons/source/nafaq-mark.svg" width="96" height="96" alt="Nafaq logo">
</p>

<h1 align="center">Nafaq</h1>

<p align="center">
  <strong>Peer-to-peer encrypted video calls, chat and file transfer.</strong><br>
  No accounts. No phone number. No servers storing your data.
</p>

<p align="center">
  <a href="https://github.com/KazBrekker1/nafaq/releases/latest"><img src="https://img.shields.io/github/v/release/KazBrekker1/nafaq?color=8B5CF6&label=release" alt="Latest release"></a>
  <a href="https://github.com/KazBrekker1/nafaq/releases"><img src="https://img.shields.io/github/downloads/KazBrekker1/nafaq/total?color=8B5CF6" alt="Downloads"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-8B5CF6" alt="License: AGPL-3.0"></a>
  <a href="https://github.com/KazBrekker1/nafaq/actions/workflows/ci.yml"><img src="https://github.com/KazBrekker1/nafaq/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/platforms-macOS%20%7C%20Windows%20%7C%20Linux%20%7C%20Android%20%7C%20Web%20PWA-8B5CF6" alt="Platforms: macOS, Windows, Linux, Android, Web PWA">
</p>

<p align="center">
  <a href="https://kazbrekker1.github.io/nafaq/">Website</a> ·
  <a href="https://kazbrekker1.github.io/nafaq/app/">Web App (PWA)</a> ·
  <a href="#download">Download</a> ·
  <a href="#how-to-use-it">How to use it</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#faq">FAQ</a>
</p>

<p align="center">
  <img src="site/assets/screenshots/home.png" alt="Nafaq desktop app: home screen with contacts online and recent conversations" width="900">
</p>

Nafaq (Arabic نفق, "tunnel") is a free, open-source app for **private video calls, voice calls, messaging and file sharing directly between devices**. Your identity is a key generated on your own device, so there is no sign-up, no phone number and no email. Calls and messages travel over an end-to-end encrypted [Iroh](https://iroh.computer) QUIC connection, straight from your device to theirs whenever the network allows. Your contacts and conversations live only on your device.

It runs on **macOS, Windows, Linux, Android, and as a Browser / iOS Safari PWA** (powered by Rust, [Tauri](https://tauri.app), and [Iroh WebAssembly](crates/nafaq-wasm)).

<table>
  <tr>
    <td><img src="site/assets/screenshots/chat.png" alt="Chat with a file offer and a delivered file transfer"></td>
    <td><img src="site/assets/screenshots/contacts.png" alt="Contacts with online presence, a message request and a contact's full Node ID"></td>
    <td><img src="site/assets/screenshots/settings.png" alt="Settings: identity, encrypted backup, devices and call quality"></td>
  </tr>
  <tr>
    <td align="center">Chat and file transfer</td>
    <td align="center">Contacts and requests</td>
    <td align="center">Identity and settings</td>
  </tr>
</table>

## Features

- **Video and audio-only voice calls**, one-to-one or small groups. Start a voice call without waking your camera, or jump straight into video. The person you're watching comes through in HD (up to 720p) and everyone else as thumbnails. Quality adapts per person, so one weak connection doesn't drag down the whole call. Data saver mode, echo cancellation, audio output selection, keyboard shortcuts (`M` mute, `V` video, `C` chat, `F` fullscreen), and active speaker highlighting included.
- **Direct messages and persistent Group DMs** that wait and deliver when peers come online, with delivery status, **reply/quote**, **single-message delete**, **in-chat search**, clickable links, and **local call history** (missed/answered/ended call events in the timeline).
- **Voice notes**: record and send push-to-talk audio messages with inline playback.
- **File transfer** of any size, peer to peer, with progress, accept/decline, **cancel/resend**, and **offline offer queueing** when your contact is away.
- **Browser & iOS Safari PWA**: run Nafaq directly at [`kazbrekker1.github.io/nafaq/app/`](https://kazbrekker1.github.io/nafaq/app/) with an in-browser Iroh 1.6 WebAssembly node and IndexedDB persistence for direct messaging, voice notes, and group chats — interoperates directly with desktop and Android peers, and installs to your iPhone/iPad home screen via **Share → Add to Home Screen** (live A/V calls require the native apps).
- **Contacts by QR code or ticket.** Scan or paste, no directory or lookup service.
- **Online presence** for your contacts, shared only with them.
- **Message requests**: people who aren't in your contacts land in Requests until you accept. Block anyone.
- **Encrypted identity backup** with a passphrase, so you can move your identity to a new device.
- **Runs in the background**: closing the window keeps Nafaq in the system tray on desktop (optionally starting at login), and Android has a background mode. You get notifications for calls, messages and files while it runs.
- **Signed automatic updates** on desktop and Android.

## Download

Get the latest version from the [**Releases page**](https://github.com/KazBrekker1/nafaq/releases/latest).

| Platform | File to pick |
| --- | --- |
| macOS, Apple Silicon (M1 and later) | `Nafaq_<version>_aarch64.dmg` |
| macOS, Intel | `Nafaq_<version>_x64.dmg` |
| Windows 10/11 | `Nafaq_<version>_x64-setup.exe` (or the `.msi`) |
| Linux | `.AppImage` (any distro), `.deb` (Debian/Ubuntu) or `.rpm` (Fedora) |
| Android 7+ | `nafaq-v<version>-universal-release.apk` |
| Web / iPhone / iPad (PWA) | Open [`https://kazbrekker1.github.io/nafaq/app/`](https://kazbrekker1.github.io/nafaq/app/) in Safari/Chrome → **Add to Home Screen** (messaging, voice notes & group chats; live A/V calls require native apps) |

The apps aren't signed by Apple or Microsoft yet, so the first launch shows a warning:

- **macOS:** open the app once, then go to **System Settings → Privacy & Security** and click **Open Anyway**.
- **Windows:** on the SmartScreen prompt, click **More info → Run anyway**. Allow network access if Windows Firewall asks; it lets calls connect directly.
- **Android:** allow your browser or file manager to install apps when asked.

After that, Nafaq updates itself and the updates are verified with the project's signing key.

## How to use it

1. **Pick a name.** Open Nafaq and set your display name in **Settings**. Your **Node ID** (the public half of your device key) is your address.
2. **Add a contact.** In **Contacts → Add**, scan the other person's QR code or paste their Node ID. Show them your QR code (or copy your ID) so they add you too.
3. **Chat, voice notes, groups and files.** Open a conversation and type, record a voice note, or attach a file. Reply to messages, search chat history, or create a persistent **Group DM** with multiple contacts. Messages and file offers sent while someone is offline are queued and delivered when they come back.
4. **Call.** Press **Voice Call** or **Video Call** on a contact and they get a ringing invite. Or press **Start** on Home and share the call ticket or QR code with anyone, including people who aren't your contacts. They paste or scan it under **Join**.
5. **Use on iPhone / iPad or any browser.** Open [`https://kazbrekker1.github.io/nafaq/app/`](https://kazbrekker1.github.io/nafaq/app/) — your identity key and messages are stored locally in IndexedDB, and you can import/export the same encrypted identity backup as desktop and Android.
6. **Back up your identity.** **Settings → Export backup** creates a passphrase-protected backup you can import on another device.

Both people need Nafaq running to talk, though not open on screen: on desktop it stays in the tray when you close the window, and on Android you can turn on background mode in **Settings**. There's no push server, so nothing wakes Nafaq once it's fully quit.

## How it works

```
 Your device                                         Their device
 ┌───────────────┐   QUIC, end-to-end encrypted   ┌───────────────┐
 │ Nafaq         │ ◄────────────────────────────► │ Nafaq         │
 │ key + SQLite  │        direct when possible     │ key + SQLite  │
 └───────┬───────┘                                 └───────┬───────┘
         │          ┌─────────────────────────┐            │
         └─────────►│ relay (fallback only)   │◄───────────┘
                    │ forwards encrypted bytes│
                    └─────────────────────────┘
```

- **Identity:** each install generates an Ed25519 key pair. The public key is your Node ID. Peers authenticate each other by key, not by a server.
- **Connection:** Nafaq uses [Iroh](https://iroh.computer), which dials peers by Node ID, punches through NATs and firewalls for a direct connection, and falls back to a relay when a direct path is impossible.
- **Encryption:** every connection is QUIC with TLS 1.3 between the two device keys, so calls, messages and files are end-to-end encrypted.
- **Media:** audio and video are captured in the app, encoded in Rust (Opus and H.264), and sent as QUIC datagrams (audio) and streams (video). Group calls are a full mesh: everyone connects to everyone. Each sender encodes a high and a low quality layer, and receivers only get the high one for the person they're watching.
- **Storage:** contacts, messages and settings are stored in a local SQLite database on your device. Nothing is stored on a server.

### What the relay can and can't see

By default Nafaq uses [`iroh-relay.sanad.ink`](deploy/iroh-relay), run by the project, and you can switch to your own self-hosted HTTPS relay (`iroh-relay v1.6+`, Protocol V3) in **Settings → Relay** without rebuilding the app. It helps devices find a path to each other and forwards traffic when no direct path works.

- It **can** see that two Node IDs are exchanging encrypted packets, their IP addresses, and how much data they send.
- It **can't** read calls, messages or files, and it stores no accounts, contacts or message history.

There is no signaling server, contact directory or message server. The relay is plain [iroh-relay](https://github.com/n0-computer/iroh); its deployment is in [`deploy/iroh-relay`](deploy/iroh-relay) and setup instructions are in [`docs/SELF_HOSTING_RELAY.md`](docs/SELF_HOSTING_RELAY.md).

## FAQ

<details>
<summary><strong>Is it really peer to peer?</strong></summary>

Yes. Once connected, media and messages go straight between devices whenever the network allows. If both sides are behind strict firewalls, traffic goes through the relay, still end-to-end encrypted.
</details>

<details>
<summary><strong>Does it work across different networks, like Wi-Fi and mobile data?</strong></summary>

Yes. Devices on different networks connect directly when NAT traversal succeeds, or through the relay when it doesn't. Nafaq reconnects after network changes and sleep.
</details>

<details>
<summary><strong>Do I need an account, a phone number or an email?</strong></summary>

No. Your identity is a key created on your device. Back it up from Settings if you want to keep it when you change devices.
</details>

<details>
<summary><strong>How many people can join a call?</strong></summary>

Group calls are a mesh, so every participant sends to every other one. You see the person you're watching in HD and the rest as thumbnails, which keeps bandwidth down, but it still works best for small groups of a few people.
</details>

<details>
<summary><strong>Is there an iPhone version?</strong></summary>

Yes — via the **Web App (PWA)** at [`https://kazbrekker1.github.io/nafaq/app/`](https://kazbrekker1.github.io/nafaq/app/). Open it in Safari on iPhone or iPad and tap **Share → Add to Home Screen** to install it as a standalone app without the App Store. It runs a real Iroh 1.6 WebAssembly node in the browser, stores your key and messages locally in IndexedDB, and supports direct messages, voice notes, and group chats directly with desktop and Android Nafaq installs over the end-to-end encrypted relay path (live A/V calls require the native apps).
</details>

<details>
<summary><strong>Why does my computer warn me when I install it?</strong></summary>

The builds aren't signed with paid Apple or Microsoft certificates yet. The [Download](#download) section shows how to open it. Every release is built by GitHub Actions from this repository.
</details>

<details>
<summary><strong>Can I self-host my own relay?</strong></summary>

Yes. Follow [`docs/SELF_HOSTING_RELAY.md`](docs/SELF_HOSTING_RELAY.md) to run `iroh-relay v1.6+` over HTTPS, then add it in **Settings → Relay**. Contacts on different relays reach each other via `nafaq:<id>@<host>` addresses, and private family/team relays support Bearer tokens with one-tap **Share Relay QR** onboarding.
</details>

<details>
<summary><strong>Is it free?</strong></summary>

Yes, free and open source under the AGPL-3.0 license.
</details>

## Building from source

You need [Bun](https://bun.sh) and [Rust](https://rustup.rs) (stable), plus the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your OS. For Android, also Java 17, the Android SDK and NDK 26.1.

```bash
bun install
bun run tauri:dev            # desktop, hot reload
bun run tauri:build          # desktop installers
bun run tauri:android:dev    # Android, device connected
bun run tauri:android:build  # Android APK/AAB
bun run wasm:build           # Browser/PWA Iroh WebAssembly bindings
bun run generate             # Static PWA bundle (.output/public)
```

Tests:

```bash
bun run test                                  # frontend (Vitest)
cd src-tauri && cargo test                    # backend, including networked scenarios
cd crates/nafaq-protocol && cargo test        # shared wire protocol unit tests
cd crates/nafaq-wasm && cargo test            # Wasm protocol unit tests
```

| Part | Technology |
| --- | --- |
| App shell | Tauri 2 (Rust) |
| Interface | Nuxt 4, Vue 3, Nuxt UI |
| Networking | Iroh (QUIC), iroh-gossip, iroh-blobs |
| Media | Opus, OpenH264 |
| Storage | SQLite |

Project goals and non-goals are in [`docs/GOALS.md`](docs/GOALS.md).

## Contributing

Bug reports and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first. For call problems, **Settings → Copy log** gives a diagnostic log you can attach to an issue.

To report a security vulnerability, don't open a public issue; see [SECURITY.md](SECURITY.md).

## License

[GNU Affero General Public License v3.0](LICENSE). You may use, modify and share Nafaq, and if you distribute a modified version, or run it as a network service, you must publish your changes under the same license.
