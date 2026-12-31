# Privacy

Goggins has no server of its own, no account, no analytics and no advertising. Its author receives nothing.

## The apps

- They send what you type, say, attach or capture to the daemon you paired them with, over HTTPS, and to no one else.
- The pairing key and a copy of the chats stay in the app's private storage, excluded from Android backups. Uninstalling removes them.
- **Microphone:** used only while you talk, or while the wake word is on (desktop). When the daemon cannot be reached, the phone's own speech recognition is used, under the terms of whoever provides it.
- **Notifications:** if you give the app notification access in Android's settings, it keeps the last 200 in memory until you tap Sync, then sends them to your daemon.
- **SMS and call log:** read only when you tap Sync, after Android asks you, and sent to your daemon.

## The daemon

- Memory, chats, files and imported sources stay on the computer that runs it, until you delete them.
- To answer, it sends your request and the memory it needs to the model provider you chose (Google through `agy`, Anthropic through Claude Code), under your own account and their terms. If you allow screen access, that includes a picture of your screen when you ask for it.
- The sources you configure (mail, calendar, feeds, weather) are contacted directly.
- Speech models are downloaded from Hugging Face and GitHub. Speech is transcribed and spoken on that computer.

## Contact

Open an issue on the project's GitHub page.
