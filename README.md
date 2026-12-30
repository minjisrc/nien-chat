# nien-chat

**A lightweight, native Twitch chat client for Linux, written in Rust.**

No Electron, no embedded browser. Just a GPU-rendered window built to stay lean, even in busy channels full of animated emotes.

![Chat with tabs, mentions and the emote picker](docs/screenshots/chat.png)

*Screenshots use demo data.*

## Why nien-chat?

Memory use is a design constraint here, not an afterthought:

- **Virtualized chat and emote picker:** only what is on screen gets laid out and drawn.
- **Byte-limited image cache:** 64 MiB of textures by default, with idle images released.
- **Lazy loading:** emotes download only when they are visible, and are cached on disk.
- **Bounded history:** each channel keeps a fixed number of messages.

Measured during development on one machine (NVIDIA GTX 1060). Your numbers will differ, and newer features may have changed them:

| Scenario | Memory (RSS) |
|---|---|
| 1 channel, 1,000 messages | ~125 MiB |
| 6 channels | ~170 MiB |
| 1,400+ images loaded | ~210–250 MiB |

## Features

**Chat**
- Multiple channels in reorderable tabs, with recent history
- Replies, mentions, highlight words and ignored users
- Text selection across messages (emotes included) and `Ctrl+F` filtering
- Subscription, raid and moderation notices
- User cards with account details, notes and past messages

**Emotes**
- Twitch, 7TV, BetterTTV and FrankerFaceZ, animated and zero-width
- Picker with sections, search, keyboard navigation and favorites
- Live 7TV updates, bits emotes and badges
- `:` and `Tab` autocompletion

**Moderation**
- Ban, timeout, unban, delete and clear, for moderators and broadcasters
- Viewer list (`Ctrl+U`)

**Make it yours**
- Dark, Light, Nord, Dracula, Gruvbox and Catppuccin themes
- Any installed font, adjustable text and emote size
- Optional Vim keys
- Import your open channels from Chatterino

## Settings

![Settings window with themes and fonts](docs/screenshots/settings.png)

## Install

You need a recent stable Rust toolchain and OpenGL 2.1 or newer.

**Arch Linux**

```bash
sudo pacman -S --needed base-devel pkgconf cmake rustup libxkbcommon libxkbcommon-x11 wayland libglvnd mesa fontconfig xdg-utils noto-fonts-cjk
rustup default stable
```

**Debian / Ubuntu** (install Rust with [rustup](https://rustup.rs))

```bash
sudo apt install build-essential pkg-config cmake libxkbcommon-dev libwayland-dev libgl1-mesa-dev fontconfig xdg-utils fonts-noto-cjk
```

**Build and run**

```bash
git clone https://github.com/minjisrc/nien-chat.git
cd nien-chat
cargo build --release
./target/release/twitch-chat channel1,channel2
```

Optional arguments: `twitch-chat [channels] [max_messages] [image_MiB]`.

You can read chat without an account. To send messages, open **⚙ → Account → Log in with Twitch**.

## Shortcuts

| Keys | Action |
|---|---|
| `Ctrl+1` … `Ctrl+9` | Switch tab |
| `Ctrl+Shift+PageUp/PageDown` | Move tab |
| `Ctrl+H` | Show or hide tabs |
| `Ctrl+E` | Emote picker |
| `Ctrl+F` | Filter messages |
| `Ctrl+U` | Viewer list |
| `Ctrl+,` | Settings |
| `Ctrl` + mouse wheel | Resize chat |
| `/help` | Chat commands |

## Privacy

- Login uses Twitch's device code flow. The app never sees your password.
- Your token stays on your computer, unencrypted, readable only by your user. Messages you send are also saved there.
- Emotes and GIFs load from Twitch, 7TV, BetterTTV, FrankerFaceZ and GIPHY, which see your IP.
- Recent history comes from [recent-messages.robotty.de](https://recent-messages.robotty.de) (disable with `TWITCH_CHAT_NO_HISTORY=1`), and past subscriptions from [api.ivr.fi](https://api.ivr.fi).

## Status

Early version, Linux only. Bug reports and ideas are welcome.

---

*nien-chat is an independent project. It is not affiliated with or endorsed by Twitch.*

## License

[MIT](LICENSE)
