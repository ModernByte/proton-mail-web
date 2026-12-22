# Proton Mail Web

[![Version](https://img.shields.io/github/v/release/ModernByte/proton-mail-web?label=version)](https://github.com/ModernByte/proton-mail-web/releases)
[![CI](https://github.com/ModernByte/proton-mail-web/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/ModernByte/proton-mail-web/actions/workflows/ci.yml)
[![License](https://img.shields.io/github/license/ModernByte/proton-mail-web)](LICENSE)

A free native web wrapper for [Proton Mail](https://mail.proton.me) built with
Tauri 2 and the system WebKitGTK (no Chromium/Electron). Instead of the paid
official Proton Mail desktop client on Linux, it opens the web client in a
separate window with its own profile, desktop notifications, an inbox snapshot
for Noctalia, and CLI actions.

![Proton Mail Web desktop preview](proton-mail-web-social-preview.webp)

## Features

- separate window with its own WebKitGTK profile
  (`$XDG_DATA_HOME/dev.modernbyte.protonmail/webkit/`, defaults to
  `~/.local/share/...`) — the Proton session persists between launches;
- does not expose `window.isTauri`, so Proton does not treat the third-party
  Tauri WebView as its native desktop client or break sign-in with
  `Invalid selector` (workaround for
  [ProtonMail/WebClients#532](https://github.com/ProtonMail/WebClients/issues/532));
- internal Proton domains (`*.proton.me`, `*.protonmail.com`, and others) open
  in the window; external links open in the system browser via `xdg-open`;
- attachments are downloaded to `~/Downloads` (or `$XDG_DOWNLOAD_DIR`) with an
  automatic ` (1)`, ` (2)` suffix when names collide;
- single instance (`tauri-plugin-single-instance`): relaunching raises and
  focuses the existing window; closing the window hides it instead of stopping
  the process, so synchronization and the snapshot keep working;
- background startup without a visible window:
  `proton-mail-web --background` (`--open` shows the window later, `--hide`
  hides it, `--quit` stops the runtime);
- local Unix domain socket IPC for the CLI and external clients (see IPC);
- intercepts `window.Notification` from the web client and shows desktop
  notifications through D-Bus `org.freedesktop.Notifications` with the
  `proton-mail-web` icon and "Open in app" / "Mark as read" actions (clicking
  the notification body also opens the message);
- inbox snapshot for third-party panels:
  `$XDG_DATA_HOME/dev.modernbyte.protonmail/inbox.json` (defaults to
  `~/.local/share/...`; atomic write, mode `0600`, up to 50 messages);
- CLI actions for the [Noctalia](https://github.com/noctalia-dev) plugin:
  `--compose`, `--mark-read [<id>]`, `--open-message <id> [--conversation-id <cid>]`,
  `--refresh-inbox`, `--open`, `--hide`, `--background`, `--quit`.

## Installation

One-line install (builds the latest release and installs the binary to
`~/.local/bin`, plus the desktop entry and icons under `~/.local/share`):

```bash
curl -fsSL https://raw.githubusercontent.com/ModernByte/proton-mail-web/main/install.sh | bash
```

Use a specific version or prefix if needed:

```bash
curl -fsSL https://raw.githubusercontent.com/ModernByte/proton-mail-web/main/install.sh \
  | VERSION=v0.2.4 PREFIX="$HOME/.local" bash
```

Requirements: `curl`, `tar`, `rust` (`cargo`), `webkit2gtk-4.1`, and `gtk3`
(on Arch Linux: `pacman -S rust pkgconf webkit2gtk-4.1 gtk3`). The script tries
to install missing packages through `pacman` or `apt-get`.

### Build from source

```bash
cargo build --release
./target/release/proton-mail-web --version
```

Manual system-wide installation:

```bash
install -Dm755 target/release/proton-mail-web /usr/local/bin/proton-mail-web
install -Dm644 proton-mail-web.desktop \
  /usr/share/applications/proton-mail-web.desktop
install -Dm644 icons/proton-mail.svg \
  /usr/share/icons/hicolor/scalable/apps/proton-mail-web.svg
```

Run `proton-mail-web` or choose "Proton Mail" from the application menu. The
first launch opens the Proton sign-in page; the session is saved after sign-in.

### Background runtime and `systemd --user`

The wrapper can run as a user service without a visible window:

```bash
mkdir -p ~/.config/systemd/user
cp contrib/systemd/user/proton-mail-web.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now proton-mail-web.service
```

Management commands:

```bash
systemctl --user status proton-mail-web
systemctl --user restart proton-mail-web
journalctl --user -u proton-mail-web -f
proton-mail-web --open    # show the window
proton-mail-web --hide    # hide the window
proton-mail-web --quit    # stop the runtime cleanly
```

The service must start inside a graphical session: WebKitGTK requires a working
Wayland/X11 display and `DBUS_SESSION_BUS_ADDRESS`. The provided unit expects
the default install path `~/.local/bin/proton-mail-web`; edit `ExecStart` if
you installed the binary elsewhere.

## CLI

Commands can be called while the application is running: when the runtime is
active, the CLI sends a request to the local Unix socket; otherwise, action
flags launch the application with the requested action for compatibility.

| Command | Action |
|---|---|
| `proton-mail-web --open` | show and focus the window |
| `proton-mail-web --hide` | hide the window, leaving the runtime running |
| `proton-mail-web --background` | start without a visible window (background runtime) |
| `proton-mail-web --quit` | stop the background runtime cleanly |
| `proton-mail-web --compose` | open the new message composer |
| `proton-mail-web --mark-read [<id>]` | mark a message as read (without an id: all unread inbox messages) |
| `proton-mail-web --open-message <id> [--conversation-id <cid>]` | open a message |
| `proton-mail-web --refresh-inbox` | refresh the inbox snapshot |
| `proton-mail-web status [--json]` | runtime and authentication status |
| `proton-mail-web inbox [--limit N] [--json]` | messages from the current snapshot |
| `proton-mail-web service status \| start \| stop` | manage the background runtime |
| `proton-mail-web --version` | application version |

## IPC

The runtime listens on a local Unix socket:

```
$XDG_RUNTIME_DIR/proton-mail/service.sock
```

The directory has mode `0700` and the socket mode `0600`. The protocol is JSON
Lines, version `1`:

```json
{"version":1,"id":"request-1","method":"service.status","params":{}}
{"version":1,"id":"request-1","ok":true,"data":{...},"error":null}
```

Methods: `service.status`, `service.shutdown`, `inbox.get`, `inbox.refresh`,
`message.markRead`, `message.open`, `message.compose`, `app.show`, and
`app.hide`. Errors are returned in `error.code` / `error.message`
(`INVALID_REQUEST`, `UNSUPPORTED_PROTOCOL_VERSION`, `SERVICE_UNAVAILABLE`).

## Inbox snapshot

The file is `$XDG_DATA_HOME/dev.modernbyte.protonmail/inbox.json` (defaults to
`~/.local/share/dev.modernbyte.protonmail/inbox.json`):

```json
{
  "schemaVersion": 1,
  "updatedAt": 1766390400000,
  "connected": true,
  "unreadCount": 2,
  "totalCount": 48,
  "messages": [
    {
      "id": "message-id",
      "conversationId": "conversation-id",
      "sender": "Sender",
      "senderEmail": "sender@example.com",
      "subject": "Message subject",
      "unread": true,
      "time": 1766390000000
    }
  ]
}
```

It is refreshed after sign-in every 20 seconds, on window focus or visibility
changes, and after actions (`--refresh-inbox`, marking messages as read). The
`error` field may contain `"auth"` when the Proton session has expired.

## Limitations

- Proton offline mode (service worker) may not work in WebKitGTK;
- `mailto:` links are not registered by the wrapper;
- WebAuthn/hardware keys depend on the WebKitGTK version and environment;
  password and TOTP sign-in work;
- notifications depend on a D-Bus notification daemon (for example Noctalia).

## Changelog

See [CHANGELOG.md](CHANGELOG.md).

## License

MIT — see [LICENSE](LICENSE).

---

**Modern Byte** — *The Art Of Code In Every Byte*

Developed by [@CodeWarlord](https://t.me/CodeWarlord)
