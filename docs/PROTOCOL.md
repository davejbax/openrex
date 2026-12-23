# How Rex clients talk to Rex servers

This is what OpenRex relies on. It describes API revision 31 (Rex 1.0.1).
When in doubt, the server's own documentation is authoritative:

```sh
curl --unix-socket /run/rex/server.sock http://rex/llms.txt    # prose
curl --unix-socket /run/rex/server.sock http://rex/api/help    # JSON schemas
```

## Sources

Everything OpenRex depends on is documented in one of these public sources:

- the documentation every Rex server serves (`/llms.txt`, `/api/help`);
- the `rex` CLI's help (`rex --help`, `rex <command> --help`, `rex skill
  show`) and the JSON that `rex server status --json` prints;
- Ghostty's open-source code (MIT), for the snapshot format, which Rex's
  docs say the terminal stream starts with.

Behavior was confirmed by testing OpenRex against Rex servers. Where OpenRex
makes its own choice (how it uses SSH, how it scrolls full-screen programs,
reading `client.key` text as empty for Ctrl combinations), this document
says so.

## Model

- A **session** groups related work. It has **windows** (tabs).
- A window has a **layout**: a tree of splits whose leaves are **blocks**.
  It may also have floating **layers**. Layout geometry comes as
  `[x, y, w, h]` fractions of the window.
- A **block** is one application, today a terminal
  (`creator_name = com.superlogical.terminal`, flavor
  `com.superlogical.terminal.shell` for a shell).
- A **client** is a connected program. A client that **owns** a block decides
  its terminal size.

## Reaching a server

The server answers HTTP on the address clients connect to: a Unix socket, or
a named pipe on Windows (`/llms.txt`, "Endpoints"). `rex server status` prints
the address on its `endpoint` line, and with `--json` lists every listener,
primary first (`server.status` in `/llms.txt`). A server that a `rex` command
started puts its address in its terminals' `REX_SERVER`. Over a socket or a
pipe, any host name works in a URL.

OpenRex finds the local server from `REX_SERVER`, or else by running
`rex --autostart=false server status --json` and taking the primary
endpoint. It accepts named pipes written `\\.\pipe\<name>` (Windows' own
form) or `npipe:////./pipe/<name>` (Docker's URL form); Rex's docs don't fix
a URL form for pipes.

### Over TCP

`server.status` documents listener endpoints such as `127.0.0.1:7297` and
`tailnet://:7297`, and `rex server run --help` documents `--extra-listen`
with `http`, `tailnet`, and `tailnet-serve` endpoints, `--tailscale` (an
embedded tailnet node), and `--allow-anonymous` (required for plain TCP
listeners, which can't identify callers). Clients are told apart by
transport: `unix`, `named_pipe`, `tcp`, `tailscale`, or `pairing`, and a
caller a listener doesn't admit gets status 403 (`/llms.txt`).

`rex --help` says a server value with a port is always an address, never an
SSH destination, and OpenRex follows that. Its handling of addresses is its
own: `host:port` tries TLS and falls back to plain HTTP if the server
doesn't speak TLS; `https://host[:port]` (or `wss://`) requires TLS;
`http://host:port` never uses it. TLS trusts the system's certificate store
plus Mozilla's roots, and never falls back to plain HTTP over a certificate
problem. Over TCP, OpenRex sends the real `host:port` in requests.

How to put a server behind Tailscale Serve (or another HTTPS front end) is
up to the server's owner; see `rex server run --help` for the listener
types.

### Over SSH (OpenRex's own design)

`rex server start --json` starts the server if needed and prints the same
JSON as `rex server status --json` (both documented by `--help`). OpenRex:

1. Runs that on the remote machine with `ssh host sh -c '…'`, through the
   user's login shell so that `rex` is on the PATH their profile sets (or
   `status` instead of `start` when autostart is off), and takes the primary
   `unix` listener's path from the JSON.
2. Opens each WebSocket over its own `ssh -T -W <socket> host` process (an
   SSH stream-local forward on stdin/stdout). Nothing listens locally,
   which matters on a shared Windows machine, and it uses the user's normal
   OpenSSH configuration and agent.

## Control connection

`GET /api/control`, WebSocket subprotocol `rex.control.v1`. Every message is
one JSON object in a text frame.

1. Client sends `{"type":"hello","api_revision":31,"client":{"kind":"app","platform":"windows","name":"OpenRex","version":"…"}}`
   within 5 s, uncompressed, under 512 bytes. Add `reconnect_token` to
   resume a dropped client (kept for 60 s).
2. Server replies `{"type":"welcome","protocol":"rex.control.v1","client":{"id":…,"reconnect_token":…,"resumed":…},"limits":{"max_message_bytes":1048576},…}`.
3. Requests: `{"type":"request","id":"<unique>","method":"session.list","payload":{…}}`.
   Responses: `{"type":"response","id":…,"seq":N,"payload":{…}}` or with
   `"error":{"code","message","status"}`. Responses may come out of order,
   except that a fixed set of methods (`client.key`, `block.event`, layout
   and focus changes) run in arrival order per connection.
4. Events: `{"type":"event","seq":N,"payload":{"type":…,"payload":…}}`.
   Session events arrive wrapped as `session_event` with a `session_id`.
   `session_view_changed` carries only a revision; fetch `session.view` when
   it is newer than the view you have.

The server pings every 120 s; clients should answer and may ping too.

### Methods OpenRex uses

| Method | Purpose |
| --- | --- |
| `session.list` | Sessions for the picker |
| `session.create` | New session with one shell window |
| `session.attach` / `session.detach` | Receive a session's events; required before data streams |
| `session.view` | Windows, layouts, blocks, focus, zoom |
| `session.own_block` (`mode: "take"`) | Make our size win |
| `com.superlogical.terminal.resize` | `args: {columns, rows, cell_width_px, cell_height_px}` |
| `client.key` | Key presses; the server encodes them for the terminal's modes |
| `com.superlogical.terminal.write` | `args: {data}`: mouse reports for programs that asked for them |
| `com.superlogical.terminal.clipboard_read` | `args: {id, offset}`: text a program copied that was too large for its `clipboard_written` event |

A program that copies with OSC 52 runs on the server, so Rex sends attached
clients a `clipboard_written` block event with the `text` (or, when it's
too large, its `id` and `bytes`, to read in parts with `clipboard_read`),
and the client puts it on the user's clipboard. OpenRex does.
| `block.event` | `paste` with `{"text": "..."}` |
| `session.new_window`, `session.new_split`, `block.close`, `session.focus_*` | Tabs and panes |
| `data.connect` | One-time ticket for a data stream |

`client.key` takes the **physical** key as a W3C `KeyboardEvent.code` in
snake_case (`key_a`, `arrow_up`, `enter`), the modifiers held, joined with
`+` in the order `shift, ctrl, alt, super, caps_lock, num_lock, shift_side,
ctrl_side, alt_side, super_side` (a `_side` name means the right-hand key),
`consumed_mods`, the `text` the key typed, `unshifted_codepoint`,
`composing`, and `action` (`press`/`repeat`/`release`). OpenRex reads "the
text the key typed" as empty for Ctrl combinations, so Ctrl+C is
`{key: "key_c", mods: "ctrl", text: "", unshifted_codepoint: 99}`; testing
confirms the server then sends the program the control character.

### Mouse (OpenRex's own design)

Rex's docs list `wheel` and `mouse` as `block.event` types but don't
document their payloads, so OpenRex doesn't send them. It handles the mouse
the way a local terminal emulator does, from the terminal state its own
libghostty-vt copy rebuilds from the stream:

- A program that turned on mouse reporting (DEC modes 1000/1002/1003, in
  X10, UTF-8, SGR, URxvt, or SGR-pixels format) gets wheel, click, and
  drag reports, encoded by libghostty-vt's mouse encoder and typed with
  `com.superlogical.terminal.write`, whose `data` the docs say "can hold
  escape sequences". Shift+click still selects text, and Shift+wheel still
  scrolls the scrollback.
- Otherwise, on the alternate screen with "alternate scroll" (DEC mode
  1007) on, the wheel sends Up and Down arrows through `client.key`.
- Otherwise the wheel scrolls the local scrollback.

The server's own terminal never sees these as mouse events, only as typed
input, which is what a program in a terminal receives either way.

## Data connections

`GET /api/data`, subprotocol `rex.data.terminal.v1`, binary frames, never
compressed. One per visible terminal.

| Message | Bytes | Layout (little-endian) |
| --- | --- | --- |
| HELLO (client) | 17 | `0x01`, 16-byte ticket (base64url-decoded) |
| RESUME (client) | 25 | `0x02`, 16-byte reconnect token, u64 bytes received |
| WELCOME (server) | 32 | `0x81`, 16-byte reconnect token, 3 zero bytes, u32 resume window ms, u64 channel nonce |
| REJECT (server) | 2 | `0x82`, reason (`0x01` bad ticket … `0x07` wrong subprotocol) |

After WELCOME every binary frame is stream bytes. The terminal stream is:

1. A **Ghostty snapshot** of the terminal's full state including
   scrollback, in Ghostty's snapshot format (its envelope starts with the
   magic `GHOSTSNP`; see `src/terminal/snapshot/envelope.zig` in Ghostty's
   source). libghostty-vt's
   `ghostty_snapshot_decoder_*` restores it; `SOURCE_OFFSET` at FINISH says
   where the snapshot ends.
2. Then raw program output, interleaved with Rex messages as APC sequences
   `ESC _ rex1;<nonce>;<json> ESC \` (nonce in decimal; ignore others):
   - `resize` `{cols, rows, cell_width_px, cell_height_px, owner}`: apply at
     exactly this point in the stream (the server's terminal reflowed here).
   - `theme` `{foreground, background, cursor, palette: ["i=RRGGBB"], scheme}`:
     colors left out are built-in.
   - `child_exited` `{exit_code}`.

The client sends nothing after the handshake; input goes over the control
connection. Close codes: 1000 stream ended, 4000 block closed, 1013 start
over with a new ticket, anything else (or a drop) → RESUME within 60 s with
the exact count of stream bytes consumed.
