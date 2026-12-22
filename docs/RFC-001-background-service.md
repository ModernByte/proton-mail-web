# RFC-001: Proton Mail Background Service Architecture

- **Status:** Proposed
- **Date:** 2026-12-22
- **Scope:** `proton-mail-web`, `noctalia-proton-mail`
- **Target platform:** Linux, WebKitGTK, Tauri 2, Noctalia
- **Decision type:** Architecture

## 1. Summary

This RFC proposes evolving Proton Mail Web from a GUI-dependent application into a background-capable mail runtime with an optional graphical interface.

The primary objective is to allow the Noctalia plugin to access Proton Mail inbox state and execute mail actions without requiring the Proton Mail application window to be open.

The background runtime becomes the single owner of:

- Proton Mail WebView session;
- authentication state;
- inbox synchronization;
- local mail state;
- system notifications;
- IPC interface.

The Tauri GUI becomes an optional presentation layer. The Noctalia plugin becomes an independent client of the background runtime.

## 2. Current architecture

The current implementation consists of two repositories.

### proton-mail-web

- Tauri 2 application.
- WebKitGTK-based Proton Mail WebView.
- Persistent WebKit profile.
- JavaScript bridge (`ui/bridge.js`) communicating with Rust.
- Inbox snapshot written atomically to:

  `$XDG_DATA_HOME/dev.modernbyte.protonmail/inbox.json`
  (default: `~/.local/share/dev.modernbyte.protonmail/inbox.json`)

- System notifications through D-Bus.
- CLI actions:
  - `--compose`
  - `--mark-read`
  - `--open-message`
  - `--refresh-inbox`
  - `--open`

The application currently owns the active Proton Mail session and synchronization lifecycle.

### noctalia-proton-mail

- Noctalia plugin written in Luau.
- Reads the inbox snapshot.
- Displays unread count and inbox messages.
- Executes actions through the `proton-mail-web` CLI.
- Uses Noctalia service state to communicate between the plugin service, widget and panel.

### Current limitation

The plugin depends on the application process.

When the application is closed:

- inbox synchronization stops;
- the snapshot becomes stale;
- commands cannot reliably reach the application;
- the plugin loses access to fresh mail state.

## 3. Goals

1. Synchronize Proton Mail while the GUI window is not visible.
2. Preserve the existing WebKitGTK authentication mechanism.
3. Provide one authoritative owner of the Proton Mail session.
4. Allow multiple clients to access the same mail state.
5. Keep Noctalia independent of GUI lifecycle.
6. Preserve existing CLI commands during migration.
7. Provide safe local IPC.
8. Support automatic startup and restart through `systemd --user`.
9. Avoid storing authentication secrets in snapshots or logs.

## 4. Non-goals

This RFC does not propose:

- implementing a complete native Proton Mail API client immediately;
- reverse-engineering or depending on undocumented authentication internals;
- moving Proton authentication logic into Luau;
- introducing Redis, an HTTP server or a separate database server;
- implementing a complex event broker in the first release;
- requiring the Noctalia plugin to manage the service lifecycle.

## 5. Target architecture

```
                       Proton Mail
                            |
                            |
                    WebKitGTK WebView
                            |
                     ui/bridge.js
                            |
                            v
              +---------------------------+
              | Proton Mail Runtime       |
              |                           |
              | - WebView session owner   |
              | - Authentication state    |
              | - Inbox synchronization   |
              | - Notification handling   |
              | - Local state             |
              | - IPC server              |
              +---------------------------+
                     |             |
                     |             |
                Unix Socket    Optional GUI
                     |             |
              +------+-----+       |
              |            |       |
              v            v       v
         CLI Client   Noctalia   Tauri Window
```

The runtime must remain operational independently of whether its GUI window is visible.

### 5.1 Runtime ownership

The background runtime is the single owner of the WebKit profile and active Proton Mail session.

No other process should independently open or modify the same WebKit profile.

The runtime must:

- initialize the existing WebKit profile;
- load Proton Mail;
- maintain the JavaScript bridge;
- detect authentication state;
- synchronize inbox state;
- expose commands through IPC;
- optionally reveal the application window.

Closing the visible window must not terminate the runtime.

The explicit service shutdown command and systemd stop operation terminate the runtime.

### 5.2 Background WebView strategy

The first implementation should reuse the existing WebKitGTK-based authentication flow.

The WebView remains alive while its application window is hidden.

This avoids introducing a second authentication implementation and avoids transferring session tokens between unrelated processes.

The following behavior must be verified experimentally:

- WebKitGTK continues executing the required bridge logic while the window is hidden.
- Background timers are not throttled to an unacceptable level.
- Network requests continue to work.
- Proton session refresh remains functional.
- The WebKit profile remains consistent after service restart.

If hidden WebView execution proves unreliable, the background runtime must use an explicitly tested alternative. A fully headless WebKitGTK environment must not be assumed to work without validation.

## 6. Runtime components

The Rust implementation should gradually be separated into logical modules.

Proposed structure:

```
src/
├── main.rs
├── app/
│   ├── lifecycle.rs
│   └── window.rs
├── service/
│   ├── runtime.rs
│   ├── sync.rs
│   └── status.rs
├── proton/
│   ├── bridge.rs
│   ├── auth.rs
│   └── messages.rs
├── ipc/
│   ├── server.rs
│   ├── protocol.rs
│   └── handlers.rs
├── storage/
│   ├── snapshot.rs
│   └── database.rs
└── notifications/
    └── dbus.rs
```

This is a logical target structure, not a requirement to move every existing function in one commit.

### 6.1 Proton integration

`ui/bridge.js` remains the adapter between Proton Mail Web and Rust.

It is responsible for:

- detecting authentication state;
- collecting inbox metadata;
- reporting synchronization results;
- receiving commands that require page interaction;
- forwarding notification events.

The bridge must never expose authentication tokens through the public IPC protocol.

### 6.2 Synchronization

The runtime owns the synchronization lifecycle.

Initial synchronization behavior:

- refresh after successful authentication;
- periodic refresh every 20 seconds;
- refresh after relevant user actions;
- refresh after WebView focus or visibility changes;
- report authentication failures explicitly.

The synchronization interval should eventually be configurable.

Concurrent synchronization requests must be coalesced or serialized to prevent duplicate work.

## 7. Process lifecycle

The background runtime should be managed by `systemd --user`.

Expected lifecycle:

1. User starts a graphical session.
2. systemd starts the Proton Mail runtime.
3. Runtime initializes WebKitGTK and the existing profile.
4. Proton Mail is loaded.
5. Authentication state is checked.
6. Inbox synchronization starts.
7. The runtime continues working with no visible application window.
8. A client requests the GUI.
9. The runtime reveals its existing window.
10. Closing the window hides it without stopping synchronization.

The runtime must have exactly one active owner of the WebKit profile.

### 7.1 systemd integration

Proposed unit:

```ini
[Unit]
Description=Proton Mail Background Runtime
After=graphical-session.target

[Service]
Type=simple
ExecStart=%h/.local/bin/proton-mail-web --background
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
```

The final unit must be tested with the target desktop environment and its session environment. WebKitGTK requires a working graphical session; this is not a conventional headless server daemon.

## 8. IPC

The runtime should expose a local Unix Domain Socket.

Default location:

```
$XDG_RUNTIME_DIR/proton-mail/service.sock
```

The socket directory and socket must be accessible only to the current user.

Recommended permissions:

- runtime directory: `0700`;
- socket: `0600`.

The runtime must remove stale socket files safely during startup.

### 8.1 Protocol

Use JSON Lines initially: one JSON request per line and one JSON response per line.

Request:

```json
{
  "version": 1,
  "id": "request-123",
  "method": "inbox.get",
  "params": {
    "limit": 20
  }
}
```

Response:

```json
{
  "version": 1,
  "id": "request-123",
  "ok": true,
  "data": {
    "unreadCount": 2,
    "messages": []
  },
  "error": null
}
```

### 8.2 Initial methods

| Method             | Purpose                          |
| ------------------ | -------------------------------- |
| `service.status`   | Runtime and authentication state |
| `inbox.get`        | Retrieve inbox metadata          |
| `inbox.refresh`    | Request synchronization          |
| `message.markRead` | Mark a message as read           |
| `message.open`     | Open a message in the WebView    |
| `message.compose`  | Open the composer                |
| `app.show`         | Reveal the GUI window            |
| `app.hide`         | Hide the GUI window              |

Every request must have a bounded execution time and a predictable error response.

The protocol must be versioned from the beginning.

## 9. CLI compatibility

The existing `proton-mail-web` command-line interface must remain supported.

Existing commands should be mapped to IPC operations:

| Existing command      | Target operation   |
| --------------------- | ------------------ |
| `--compose`           | `message.compose`  |
| `--mark-read <id>`    | `message.markRead` |
| `--open-message <id>` | `message.open`     |
| `--refresh-inbox`     | `inbox.refresh`    |
| `--open`              | `app.show`         |

New machine-readable commands may be added:

```
proton-mail-web status --json
proton-mail-web inbox --json
proton-mail-web service status
proton-mail-web service start
```

CLI invocations must not independently perform Proton authentication or synchronize mail.

They are IPC clients of the runtime.

## 10. Storage

### 10.1 Compatibility phase

Keep the existing JSON snapshot:

```
$XDG_DATA_HOME/dev.modernbyte.protonmail/inbox.json
```

Default:

```
~/.local/share/dev.modernbyte.protonmail/inbox.json
```

The existing schema version 1 remains supported.

The snapshot is a read-only compatibility interface for external consumers.

The runtime remains its only writer.

### 10.2 Future storage

SQLite may become the primary local state store after the service architecture is stable.

Potential data:

- message metadata;
- conversation identifiers;
- read/unread state;
- synchronization checkpoints;
- account connection state;
- local cache metadata.

SQLite migration is deliberately excluded from the first background-runtime milestone.

### 10.3 Secret handling

Authentication material must not be written to:

- `inbox.json`;
- IPC responses;
- application logs;
- diagnostic reports.

The first implementation should preserve the existing WebKit profile as the session owner.

Any future native credential storage must use an appropriate desktop secret store and have an explicit lifecycle and migration strategy.

## 11. Authentication state

The runtime must expose explicit authentication states:

- `unknown`
- `checking`
- `authenticated`
- `auth_required`
- `error`

An expired or invalid session must not trigger an endless retry loop.

When authentication is required:

1. Runtime reports `auth_required`.
2. Noctalia displays an appropriate status.
3. User explicitly opens the application.
4. User completes authentication.
5. Runtime detects the authenticated state.
6. Synchronization resumes.

The runtime must not silently copy or export session credentials from WebView to the plugin.

## 12. Error handling and observability

Expected error categories:

- `SERVICE_UNAVAILABLE`
- `AUTH_REQUIRED`
- `NETWORK_ERROR`
- `SYNC_FAILED`
- `MESSAGE_NOT_FOUND`
- `INVALID_REQUEST`
- `UNSUPPORTED_PROTOCOL_VERSION`
- `INTERNAL_ERROR`

Logs must contain useful operational context without authentication secrets or message contents.

The runtime should expose:

- runtime uptime;
- last successful synchronization;
- last synchronization error;
- current authentication state;
- current inbox freshness.

## 13. Security requirements

1. IPC is local-only.
2. Socket permissions restrict access to the current user.
3. Request parameters are validated.
4. Message identifiers are treated as untrusted input.
5. Authentication tokens are never exposed through CLI output.
6. Snapshot permissions remain `0600`.
7. Temporary snapshot files are created securely.
8. Logs must not contain raw authorization headers or cookies.
9. The runtime must not execute arbitrary shell commands from IPC requests.

## 14. Migration plan

### M1 — Background runtime proof of concept

- Add a background startup mode.
- Keep the WebView alive without a visible window.
- Preserve the current bridge and snapshot.
- Verify synchronization after hiding the window.
- Verify authentication after closing and reopening the GUI window.

**Acceptance:** inbox updates continue while the GUI is hidden.

### M2 — Runtime lifecycle

- Implement single runtime ownership.
- Add explicit hide/show behavior.
- Add clean shutdown.
- Add systemd user unit.
- Test recovery after process failure.

**Acceptance:** the runtime starts and stops predictably without creating duplicate WebKit profile owners.

### M3 — IPC server

- Add Unix Domain Socket.
- Implement protocol version 1.
- Implement status, inbox and action methods.
- Preserve existing CLI behavior through IPC.

**Acceptance:** CLI actions work while no visible window is open.

### M4 — Noctalia migration

- Replace direct application-dependent commands with IPC-backed CLI operations.
- Preserve snapshot compatibility.
- Add explicit `auth_required` and `service_unavailable` states.

**Acceptance:** Noctalia displays fresh state and executes supported actions without opening the GUI.

### M5 — GUI integration

- Make the GUI an optional presentation layer.
- Ensure GUI actions use the same runtime.
- Ensure closing the window does not stop synchronization.

**Acceptance:** GUI and Noctalia operate on the same runtime and state.

### M6 — Storage evolution

- Evaluate SQLite.
- Define migration and rollback.
- Preserve snapshot compatibility until all consumers are migrated.

**Acceptance:** no data loss and no breaking changes to existing plugin integrations.

## 15. Critical acceptance tests

The architecture is not considered complete until these tests pass:

1. Start runtime without opening a visible window.
2. Authenticate through the existing Proton WebView flow.
3. Verify inbox synchronization.
4. Hide the GUI window.
5. Verify synchronization continues.
6. Execute `markRead` without opening the GUI.
7. Execute `refresh` without opening the GUI.
8. Open the GUI through IPC.
9. Close the GUI window and verify runtime remains alive.
10. Restart the runtime and verify session recovery.
11. Simulate expired authentication and verify `auth_required`.
12. Verify Noctalia handles service unavailability without crashing.

## 16. Final decision

The project will evolve toward a single background-capable Proton Mail runtime with:

- WebKitGTK as the initial authentication and Proton integration host;
- Rust as the owner of runtime state and synchronization;
- Unix Domain Socket as the local IPC transport;
- CLI as the compatibility and automation interface;
- JSON snapshot as a transitional read-only interface;
- Tauri GUI as an optional presentation layer;
- Noctalia as an independent client.

The migration must preserve the currently working integration at every stage.

No native Proton API replacement, SQLite migration or complex event system should be introduced before the background runtime and authentication lifecycle are proven.
