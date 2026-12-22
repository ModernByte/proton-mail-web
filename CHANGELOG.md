# Changelog

## 0.2.2 — 2026-12-22

### Fixed
- `unreadCount`/`totalCount` берутся из Inbox (`LabelID=0`) без суммирования
  чужих меток (вместо 99+ теперь корректное число непрочитанных);
- запись в stderr больше не роняет процесс при закрытом pipe — запуск
  приложения из панели Noctalia больше не приводит к белому окну и выходу.

## 0.2.1 — 2026-12-22

### Fixed
- пример установки с `VERSION`/`PREFIX` в README: переменные передаются
  в `bash`, а не в `curl`.

## 0.2.0 — 2026-12-22

### Added
- фоновый runtime: `--background`, `--hide`, `--quit`/`--exit`;
- systemd user unit `contrib/systemd/user/proton-mail-web.service`;
- локальный Unix Domain Socket IPC (JSON Lines v1) и CLI-клиент:
  `status`, `inbox`, `service status|start|stop`;
- команда `--version`;
- установка одной строкой через `install.sh`, CI и бейджи в README;
- RFC-001 по архитектуре фонового runtime.

### Fixed
- вход Proton в Tauri: `window.isTauri` больше не приводит к нативному
  `ChildClientID` и ошибке `Invalid selector`;
- захват auth-заголовков для запросов `fetch(URL)`;
- путь snapshot учитывает `XDG_DATA_HOME`;
- обработка `unloading` сбрасывает готовность JS-моста.
