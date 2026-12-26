# OpenRex

An open source Windows, Linux, and Android client for [Rex](https://www.superlogical.com/rex/docs/what-is-rex), the
terminal multiplexer. This is **solely intended to be a stop-gap**
for users already working with Rex, until the official clients
for Windows, Linux, and Android are released: it is feature-incomplete
and has only a fraction of the care that is being poured into the real Rex client.

OpenRex connects to a Rex server, on another machine
over SSH or on this one, lets you open an existing session or start a new
one, and shows its terminals live. Terminal emulation is
[libghostty-vt](https://github.com/ghostty-org/ghostty), the same engine the
Rex server uses, so OpenRex restores each terminal from the server's Ghostty
snapshot exactly.

It's written in Rust and also builds and runs on Linux and macOS.

![OpenRex showing a Rex session](docs/screenshot.png)

## Features

- Connect over SSH (`ssh://user@host`, a host, or an `~/.ssh/config`
  alias) using Windows' built-in OpenSSH client, your keys, and your agent;
  over TCP or TLS (`host:7297`, `https://box.tailnet.ts.net:7297`), such as
  a server behind Tailscale Serve; or to a local server (named pipe or Unix
  socket).
- Pick a session, or create one. Recent servers are remembered.
- Live terminals: full-fidelity output via libghostty-vt, colors, styles,
  wide characters, cursor styles, scrollback (Shift+PageUp/PageDown, mouse
  wheel), Rex themes.
- Mouse support for programs that ask for it (vim, htop, tmux, less): the
  wheel, clicks and drags go to the program. Hold Shift to select text or
  scroll the scrollback instead.
- Programs can copy to your clipboard (OSC 52), as Claude Code, Neovim and
  tmux do, even though they run on the server.
- Keys go through Rex's `client.key`, so your Rex key bindings and the
  terminal's keyboard modes (including the kitty protocol) work.
- Tabs (the session's windows) and split layouts, as the server lays them
  out. Click to focus; your window size wins when OpenRex has focus.
- Survives dropped connections: control connections reconnect and continue
  the same client; terminal streams resume where they left off.

### On Android

OpenRex runs on phones and tablets (Android 8 and later), laid out for
touch and small screens:

- Connect over TCP or TLS, such as to a server behind Tailscale Serve
  (`box.tailnet.ts.net:7297`). Android has no `ssh`, so SSH addresses
  aren't available there.
- A bar of extra keys sits above the keyboard: Esc, Tab, Ctrl and Alt
  (tap one, then a key, for Ctrl+C and the like), arrows, Home/End,
  PgUp/PgDn, the `| - / ~` that phone keyboards hide, **Kbd** to bring the
  keyboard back, and **≡**, a menu for what desktop shortcuts do (new tab,
  split, close pane, next pane, copy, paste, text size, sessions).
- Tap a pane to focus it and type. Drag to scroll back (in full-screen
  programs, the drag goes to the program as mouse wheel). Long-press to
  select a word, drag to extend it, and lift to copy. Pinch to change the
  text size.
- When the session's splits would leave a pane too small to use (under 30
  columns or 6 rows, as in a phone in portrait), OpenRex shows the focused
  pane full size and a **pane 1/3 ▸** button that moves to the next. This
  applies to small windows on desktops too.
- Back leaves the session (it keeps running) and then the server.
- A hardware keyboard works as on a desktop, Ctrl and Alt included.

Settings are kept in the app's private storage; logs go to logcat
(`adb logcat -s OpenRex`).

### Shortcuts

| Keys | Action |
| --- | --- |
| Ctrl+Shift+T | New tab |
| Ctrl+Shift+E / Ctrl+Shift+O | Split right / below |
| Ctrl+Shift+W | Close pane |
| Ctrl+Tab, Ctrl+Shift+Tab, Ctrl+PageUp/PageDown | Switch tabs |
| Drag, double-click, triple-click | Select text, a word, a line (add Shift in programs that use the mouse) |
| Ctrl+C (with a selection), Ctrl+Shift+C | Copy |
| Right-click | Copy the selection, or paste if there's none (Shift+right-click in programs that use the mouse) |
| Ctrl+V, Ctrl+Shift+V, Shift+Insert | Paste |
| Middle-click (Linux) | Paste the last text you selected (the primary selection) |
| Shift+PageUp/PageDown/Home/End | Scroll back |
| Ctrl+= / Ctrl+- / Ctrl+0 | Font size |
| Ctrl+Shift+S | Back to the session list (the session keeps running) |

## Using it

```text
openrex                              # launcher
openrex ssh://me@devbox              # connect, then pick a session
openrex devbox --session work        # straight into a session (ID or label)
openrex devbox --new                 # straight into a new session
openrex box.tailnet.ts.net:7297      # a server over TCP/TLS, not SSH
```

### Connecting over TCP and Tailscale

As with `rex --server`, an address with a port always means a network
address, never SSH (for SSH on another port, write `ssh://host:2222`).
OpenRex tries TLS first and uses plain HTTP only if the server doesn't speak
TLS. `https://host[:port]` insists on TLS and `http://host:port` never uses
it. TLS trusts the Windows certificate store, and a certificate problem is
an error, never a reason to drop to plain HTTP.

The server side decides who gets in:

- **Tailscale Serve:** `rex server run --help` lists a `tailnet-serve`
  listener for use with the machine's own Tailscale; see it and Tailscale's
  documentation for setting up Serve. Serve's HTTPS certificate is for the
  machine's full `*.ts.net` name, so connect with that name.
- **Tailscale listener:** `--extra-listen tailnet://:7297`, or `--tailscale`
  for Rex's own tailnet node. Your Windows machine needs Tailscale signed in
  as a user the server admits.
- **Plain TCP:** `--extra-listen http://ADDR:7297 --allow-anonymous`. Anyone
  who can connect gets full access, so only use it on a network you trust.

A "didn't let this client in (403)" error means the server's access rules
don't admit you.

SSH runs in batch mode (no password prompts), so use key or agent
authentication. On Windows, enable the "OpenSSH Authentication Agent"
service and `ssh-add` your key, or put an `IdentityFile` in
`%USERPROFILE%\.ssh\config`. OpenRex runs `rex` on the remote machine
through your login shell, so it needs to be on the PATH your profile sets
(or set `remote_rex` to its full path).

Settings live in `%APPDATA%\OpenRex\config.json`:

```json
{
  "font_size": 11.0,
  "font_path": "C:\\Windows\\Fonts\\CascadiaMono.ttf",
  "ssh_program": "C:\\Windows\\System32\\OpenSSH\\ssh.exe",
  "ssh_args": ["-i", "C:\\Users\\me\\.ssh\\id_ed25519"],
  "remote_rex": "/opt/rex/bin/rex",
  "ctrl_v_paste": true
}
```

With `ctrl_v_paste` off, Ctrl+V goes to programs instead (Vim uses it for
block selection); Ctrl+Shift+V and Shift+Insert still paste. Ctrl+C without
a selection always goes to the program.

Set `OPENREX_LOG_FILE=C:\path\openrex.log` and `RUST_LOG=debug` to get logs.

## Building

You need Rust (1.88+) and [Zig](https://ziglang.org/download/) 0.17, which
builds libghostty-vt.

### On Windows

```powershell
.\scripts\build-libghostty.ps1            # once: builds libghostty-vt
cargo build --release
.\target\release\openrex.exe
```

### Cross-compiling from Linux or macOS

```sh
rustup target add x86_64-pc-windows-gnu
cargo install cargo-zigbuild
scripts/build-libghostty.sh x86_64-pc-windows-gnu
cargo zigbuild --release --target x86_64-pc-windows-gnu
# -> target/x86_64-pc-windows-gnu/release/openrex.exe (self-contained)
```

### For the machine you're on

```sh
scripts/build-libghostty.sh
cargo run -- ssh://me@devbox
```

### For Android

You need the Android SDK (`ANDROID_HOME`) with NDK r29 (`sdkmanager
"ndk;29.0.14206865" "platforms;android-35" "build-tools;35.0.0"`), Java
17+, Zig, and cargo-ndk:

```sh
cargo install cargo-ndk
rustup target add aarch64-linux-android x86_64-linux-android
scripts/build-android.sh release
adb install android/app/build/outputs/apk/release/app-release.apk
```

That builds libghostty-vt and `libopenrex_android.so` for each ABI
(`ABIS="arm64-v8a"` for phones only; x86_64 is for the emulator and
Chromebooks), then the APK with Gradle. The app is a NativeActivity with no
Java of its own: `android/` only packages the library. Release APKs are
signed with the debug key unless `OPENREX_KEYSTORE` (and its passwords and
alias, see `android/app/build.gradle.kts`) points at your own.

### Headless mode

`openrex SERVER --session S --screenshot out.png --type 'ls\n'` connects
without a window, types, saves a screenshot, and prints each terminal's
text. It's how the UI is tested on machines without a display.

## Layout

| Crate | What it is |
| --- | --- |
| `crates/rex-client` | The Rex protocol: control and data connections, transports (Unix socket, named pipe, `ssh -W`), and the terminal stream's message filter |
| `crates/ghostty-vt-sys` | Raw bindings to libghostty-vt (generated, committed) |
| `crates/ghostty-vt` | Safe wrapper: terminal, snapshot decoder, render state |
| `crates/openrex` | The app: launcher, session controller, panes, renderer, input, touch |
| `crates/openrex-android` | The Android library (`libopenrex_android.so`) the APK loads |
| `android/` | The Gradle project that packages the APK |

`docs/PROTOCOL.md` explains how Rex clients and servers talk.

### Why Cargo and not Bazel

Cargo already builds incrementally and caches per crate, the project is a
small Rust workspace, and the one non-Rust dependency (libghostty-vt) has to
be built by Zig's own build system anyway. Bazel (with rules_rust and a Zig
toolchain) would add a lot of setup for little gain at this size. It would
start paying off with remote caching across a team or many more languages.

## License

MIT or Apache-2.0, at your option. The bundled JetBrains Mono font is under
the SIL Open Font License 1.1 (`crates/openrex/assets/fonts/OFL.txt`).
libghostty-vt is MIT-licensed.

OpenRex isn't affiliated with Superlogical, the makers of Rex.
