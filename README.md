<p align="center"><img src="docs/images/banner.webp" alt="Goggins Mentor: it remembers what you said you would do." width="100%"></p>

<p align="center">
  <a href="https://github.com/Rayane0001/goggins-mentor/releases/latest"><img src="https://img.shields.io/github/v/release/Rayane0001/goggins-mentor?label=release&color=FFBE0B&labelColor=151514" alt="Latest release"></a>
  <a href="https://github.com/Rayane0001/goggins-mentor/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Rayane0001/goggins-mentor/ci.yml?branch=main&label=tests&labelColor=151514" alt="Tests"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-AGPL--3.0-FFBE0B?labelColor=151514" alt="Licence: AGPL-3.0"></a>
  <img src="https://img.shields.io/badge/runs%20on-Linux%20%2B%20Android-FFBE0B?labelColor=151514" alt="Runs on Linux and Android">
</p>

<p align="center">
  <a href="https://github.com/Rayane0001/goggins-mentor/releases/latest"><b>Download</b></a> ·
  <a href="#install">Install</a> ·
  <a href="#what-it-does">What it does</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="docs/privacy.md">Privacy</a>
</p>

**An AI mentor modelled on David Goggins, and a personal assistant that does real work.** It is there for your good, not your comfort. It remembers what you said you would do, does what it can for you, and holds you to the rest. It runs on your own computer, with your own AI subscriptions.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/today-dark.webp">
  <img src="docs/images/today-light.webp" alt="The Today screen: two promises are late, two are still ahead, with the latest activity beside them.">
</picture>

## It does not take your word for it

Say you are skipping the run, and it reads your own promises back to you before it answers. Every step it took is one click away.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/chat-dark.webp">
  <img src="docs/images/chat-light.webp" alt="A chat: told that the run is skipped, the mentor lists the excuses of the week and asks for a time.">
</picture>

## What it does

| | |
|---|---|
| **Keeps your promises in sight** | What you owe, what is late and what you kept, on one screen. |
| **Remembers** | Your goals, people, decisions and days, as plain Markdown files under git. Any change can be undone. |
| **Acts** | Searches the web, writes files, runs commands, and builds itself the skills it lacks. |
| **Wakes you with a show** | A spoken briefing every morning: what you promised, what you did, your day, your mail, the news, and your orders. |
| **Works on a schedule** | Give it something to do every day or every Monday, and it reports back. |
| **Listens and talks** | Speech is transcribed and spoken on your computer. Say "Hey Goggins" at your desk. |
| **Reads your sources** | Mail, calendar, news feeds, weather, bank statements, chat exports, meeting recordings. Each one is off until you set it up. |
| **Follows you** | Start a chat on the computer and finish it on the phone. Notes and messages typed offline are sent later. |

## In your pocket

<p align="center"><img src="docs/images/phone.webp" alt="The Android app: the promises you owe, a chat, and the morning show." width="100%"></p>

The Android app talks only to your own computer, through your private [Tailscale](https://tailscale.com) network.

## How it works

```mermaid
flowchart LR
  subgraph apps [Your devices]
    D[Desktop app]
    A[Android app]
  end
  subgraph pc [Your Linux computer]
    G[goggins daemon]
    M[(Memory<br>Markdown + git)]
    S[Sandboxed agents]
  end
  C[Claude Code or agy<br>your subscription]
  D --> G
  A -- Tailscale --> G
  G <--> M
  G --> S
  S --> C
```

- **The daemon** (`goggins serve`) holds the memory, the chats and the schedules. There is no hosted service: without your daemon, the apps do nothing.
- **A Coordinator** answers you and acts. It calls a **Strategist** for the really hard problems, a **Scout** for facts from the web, and a **Builder** for new skills. You choose the model behind each.
- **Your memory** stays in `~/.local/share/goggins/memory/`, in its own local git repository, never in this one.

## Safe by default

The agents run in a sandbox. Payments, messages you did not ask for, public posts, account changes and private data wait for your OK.

> [!WARNING]
> **Full rights**, in Settings, removes both. The agents can then run any command as you, without asking, while they read text from strangers such as mail and web pages. It is off until you turn it on.

What you ask, and the memory needed to answer, goes to the company behind the model you use. This project receives nothing: see [privacy](docs/privacy.md).

## Install

You need an x86-64 Linux with systemd 256 or newer (Ubuntu 26.04, Fedora 41), [Claude Code](https://claude.com/claude-code) or `agy` signed in, and these programs: `bwrap`, `espeak-ng`, `ffmpeg`, `git`, `unzip`, `xdg-dbus-proxy`.

**1. The daemon.** Download `goggins-daemon-linux-x86_64.tar.gz` from the [latest release](https://github.com/Rayane0001/goggins-mentor/releases/latest), then:

```sh
tar -xzf goggins-daemon-linux-x86_64.tar.gz
./goggins-daemon-linux-x86_64/install.sh
```

**2. The desktop app.** Download `goggins-x86_64.AppImage`, make it executable and open it. It finds the daemon by itself.

**3. The phone.** Install `goggins-android.apk`. On the computer, run:

```sh
tailscale serve --bg 7717
~/.local/bin/goggins token
```

In the app, open Settings, Connection, and enter the `https://….ts.net` address and the key that the second command printed.

The apps and the daemon must be the same version. The first use of voice downloads the speech models (about 730 MB).

## Build it yourself

| | |
|---|---|
| Daemon | `cargo install --path . --root ~/.local --locked` |
| Desktop app | `app/build-appimage.sh`, with the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/), `patchelf`, the GStreamer base and good plugins, and `cargo install tauri-cli` |
| Android app | `cd app/src-tauri && cargo tauri android build --apk` |
| Tests | `cargo test`, then `node app/tests/<suite>.mjs` with `PLAYWRIGHT_CORE` pointing at an installed `playwright-core` |
| The images above | `node app/tests/screenshots.mjs` |

Goggins can change its own code only when it runs from a checkout: set `GOGGINS_REPO` to it in the service. Publishing a version: [docs/release.md](docs/release.md).

## Licence

[AGPL-3.0-only](LICENSE). The wake word code in `crates/wake` comes from freefall and stays under the [MIT licence](crates/wake/LICENSE). The Overpass fonts are under the [Open Font License](app/src/brand/fonts/OFL.txt).

Goggins Mentor is an AI, not the man. It is not affiliated with or endorsed by David Goggins. The day shown in the images is made up.
