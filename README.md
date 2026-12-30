# Goggins

A global personal assistant with the standards of a Goggins-style coach: there for your good, not your comfort. It runs on your own Linux computer and answers from a desktop app and an Android app.

An AI playing a character, not the man: not affiliated with or endorsed by David Goggins.

## In short

- A Coordinator agent is responsible for your whole life. It decides, acts with tools, and answers in prose.
- It calls a Strategist only for really complex work, and a web Scout when it needs outside facts. You choose the model behind each.
- It builds the skills it lacks and changes its own code and memory.
- Every morning a spoken show covers what you promised, what you did, your day, your mail, the news, and your orders.
- A thin Rust host owns memory (Markdown and git), search, sources, the activity log and the API. The computer and Android share one Tauri 2 client.
- Personal memory does not live in this repository. It is in `~/.local/share/goggins/memory/`, with its own local git repository.

## How it fits together

- **The daemon** (`goggins serve`) holds the memory, the chats and the schedules. It runs the agents through your own subscriptions: `agy`, Claude Code, or both. There is no hosted service: without a daemon the apps do nothing.
- **The apps** talk only to your daemon: on the same computer, or from anywhere through your own [Tailscale](https://tailscale.com) network.

## Before you install

The agents run in a sandbox, and sensitive actions (payments, messages you did not ask for, public posts, account changes, privacy) wait for your OK. **Full rights**, off by default, removes both: the agents then run any command as your user, without asking, while they read untrusted text such as mail and web pages. It is in Settings.

What you ask, and the memory needed to answer, goes to the companies behind the models you use. See [privacy](docs/privacy.md).

## Install

Needs x86-64 Linux with systemd 256 or newer (Ubuntu 26.04, Fedora 41), `agy` or `claude` signed in, and `bwrap`, `espeak-ng`, `ffmpeg`, `git`, `unzip`, `xdg-dbus-proxy`.

From the release page:

1. Unpack `goggins-daemon-linux-x86_64.tar.gz` and run its `install.sh`.
2. Make the AppImage executable and open it. It finds the daemon on the same computer.
3. On Android, install the APK. On the computer run `tailscale serve --bg 7717`, then enter its `https://….ts.net` address and the output of `goggins token` in Settings, Connection.

The app and the daemon must be the same version.

The first use of voice downloads the speech models (about 730 MB) from Hugging Face; the wake word downloads its own from GitHub.

## Build

- Daemon: `cargo install --path . --root ~/.local --locked`
- Desktop app: `app/build-appimage.sh`, with the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/), `patchelf`, the GStreamer base and good plugins, and `cargo install tauri-cli`
- Android app: `cd app/src-tauri && cargo tauri android build --apk`
- Tests: `cargo test`, then `node app/tests/<suite>.mjs` with `PLAYWRIGHT_CORE` pointing at an installed `playwright-core`

goggins can change its own code only when it runs from a checkout: set `GOGGINS_REPO` to it in the service.

Publishing a version: [docs/release.md](docs/release.md).

## Licence

[AGPL-3.0-only](LICENSE). The wake word code in `crates/wake` comes from freefall and stays under the [MIT licence](crates/wake/LICENSE); the Overpass fonts are under the [Open Font License](app/src/brand/fonts/OFL.txt).
