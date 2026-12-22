# Changelog

## 0.2.5 — 2026-12-22

### Fixed
- opening a message now uses unencoded Proton IDs in the route path,
  matching the web client and opening the selected message;
- `"Mark as read"` now recognizes successful batch responses
  (`Responses[].Response.Code = 1000`) even when the outer API envelope has
  `Code = 1001`, and refreshes the inbox snapshot.

## 0.2.4 — 2026-12-22

### Added
- include all supplied desktop social preview asset formats (PNG, WebP, JPEG)
  and show the preview in the README.

## 0.2.3 — 2026-12-22

### Changed
- Migrated the project to the ModernByte organization and updated repository,
  badge, release, and installation links.
- Translated user-facing documentation, metadata, and strings to English.
- Removed the internal architecture planning document from the repository.

## 0.2.2 — 2026-12-22

### Fixed
- `unreadCount`/`totalCount` are taken from Inbox (`LabelID=0`) without
  summing unrelated labels (correct unread count instead of 99+).
- Writing to stderr no longer crashes the process when the pipe is closed —
  launching the app from the Noctalia panel no longer opens a white window and
  exits.

## 0.2.1 — 2026-12-22

### Fixed
- README installation example with `VERSION`/`PREFIX`: variables are passed to
  `bash`, not `curl`.

## 0.2.0 — 2026-12-22

### Added
- background runtime: `--background`, `--hide`, `--quit`/`--exit`;
- systemd user unit `contrib/systemd/user/proton-mail-web.service`;
- local Unix Domain Socket IPC (JSON Lines v1) and CLI client:
  `status`, `inbox`, `service status|start|stop`;
- `--version` command;
- one-line installation through `install.sh`, CI, and README badges.

### Fixed
- Proton sign-in in Tauri: `window.isTauri` no longer selects the native
  `ChildClientID` and the `Invalid selector` error;
- capture of auth headers for `fetch(URL)` requests;
- snapshot path respects `XDG_DATA_HOME`;
- handling `unloading` resets the JS bridge readiness.
