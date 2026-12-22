# Proton Mail Web

[![Version](https://img.shields.io/github/v/release/code-warlord-dev/proton-mail-web?label=version)](https://github.com/code-warlord-dev/proton-mail-web/releases)
[![CI](https://github.com/code-warlord-dev/proton-mail-web/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/code-warlord-dev/proton-mail-web/actions/workflows/ci.yml)
[![License](https://img.shields.io/github/license/code-warlord-dev/proton-mail-web)](LICENSE)

Бесплатная нативная обёртка веб-версии [Proton Mail](https://mail.proton.me)
на Tauri 2 + системный WebKitGTK (без Chromium/Electron). Вместо платного
официального десктоп-клиента Proton Mail для Linux открывает веб-клиент в
отдельном окне со своим профилем, системными уведомлениями, снимком входящих
для панели Noctalia и CLI-действиями.

## Возможности

- отдельное окно с собственным профилем WebKitGTK
  (`$XDG_DATA_HOME/dev.modernbyte.protonmail/webkit/`, по умолчанию
  `~/.local/share/...`) — сессия Proton сохраняется между запусками;
- обёртка не выставляет `window.isTauri`, чтобы Proton не принимал
  сторонний Tauri-WebView за нативный десктоп-клиент и не ломал вход
  ошибкой `Invalid selector` (workaround для
  [ProtonMail/WebClients#532](https://github.com/ProtonMail/WebClients/issues/532));
- внутренние домены Proton (`*.proton.me`, `*.protonmail.com` и др.)
  открываются в окне, внешние ссылки — в системном браузере через `xdg-open`;
- вложения скачиваются в `~/Downloads` (или `$XDG_DOWNLOAD_DIR`) с
  автоматическим суффиксом ` (1)`, ` (2)` при совпадении имён;
- один экземпляр (`tauri-plugin-single-instance`): повторный запуск
  поднимает и фокусирует существующее окно; закрытие окна скрывает его,
  а не завершает процесс — синхронизация и снимок продолжают работать;
- фоновый запуск без видимого окна: `proton-mail-web --background`
  (окно можно показать позже командой `--open`);
- локальный Unix-сокет IPC для CLI и внешних клиентов (см. раздел IPC);
- перехват `window.Notification` из веб-клиента и показ системных
  уведомлений через D-Bus `org.freedesktop.Notifications` с иконкой
  `proton-mail-web` и кнопками «Открыть в приложении» / «Прочитано»
  (клик по телу уведомления тоже открывает письмо);
- снимок входящих для сторонних панелей:
  `$XDG_DATA_HOME/dev.modernbyte.protonmail/inbox.json` (по умолчанию
  `~/.local/share/...`; атомарная запись, режим `0600`, до 50 писем);
- CLI-действия для панели [Noctalia](https://github.com/noctalia-dev):
  `--compose`, `--mark-read [<id>]`, `--open-message <id> [--conversation-id <cid>]`,
  `--refresh-inbox`, `--open`, `--hide`, `--background`, `--quit`.

## Установка

Одной строкой (собирает release из последнего релиза и ставит в
`~/.local/bin`, ярлык и иконки в `~/.local/share`):

```bash
curl -fsSL https://raw.githubusercontent.com/code-warlord-dev/proton-mail-web/main/install.sh | bash
```

Можно задать версию и префикс:

```bash
VERSION=v0.2.0 PREFIX="$HOME/.local" \
  curl -fsSL https://raw.githubusercontent.com/code-warlord-dev/proton-mail-web/main/install.sh | bash
```

Зависимости: `curl`, `tar`, `rust` (`cargo`), `webkit2gtk-4.1`, `gtk3`
(в Arch Linux: `pacman -S rust pkgconf webkit2gtk-4.1 gtk3`). Скрипт
попробует доустановить недостающие пакеты через `pacman`/`apt-get`.

### Сборка из исходников

```bash
cargo build --release
./target/release/proton-mail-web --version
```

Ручная установка в систему:

```bash
install -Dm755 target/release/proton-mail-web /usr/local/bin/proton-mail-web
install -Dm644 proton-mail-web.desktop \
  /usr/share/applications/proton-mail-web.desktop
install -Dm644 icons/proton-mail.svg \
  /usr/share/icons/hicolor/scalable/apps/proton-mail-web.svg
```

Запуск: `proton-mail-web` или пункт «Proton Mail» в меню приложений. Первый
запуск открывает страницу входа Proton; после входа сессия сохраняется.

### Фоновый runtime и systemd --user

Обёртку можно запускать как пользовательский сервис без видимого окна:

```bash
mkdir -p ~/.config/systemd/user
cp contrib/systemd/user/proton-mail-web.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now proton-mail-web.service
```

Управление:

```bash
systemctl --user status proton-mail-web
systemctl --user restart proton-mail-web
journalctl --user -u proton-mail-web -f
proton-mail-web --open    # показать окно
proton-mail-web --hide    # скрыть окно
proton-mail-web --quit    # штатно остановить runtime
```

Сервис должен запускаться в графической сессии (WebKitGTK требуется рабочий
Wayland/X11 и `DBUS_SESSION_BUS_ADDRESS`).

## CLI

Команды можно вызывать и при уже запущенном приложении: если runtime
запущен, CLI отправляет запрос в локальный Unix-сокет; если нет — для
совместимости запускает приложение с нужным действием.

| Команда | Действие |
|---|---|
| `proton-mail-web --open` | показать и сфокусировать окно |
| `proton-mail-web --hide` | скрыть окно, оставив runtime работать |
| `proton-mail-web --background` | запустить без видимого окна (фоновый runtime) |
| `proton-mail-web --quit` | штатно завершить фоновый runtime |
| `proton-mail-web --compose` | открыть форму нового письма |
| `proton-mail-web --mark-read [<id>]` | отметить письмо прочитанным (без id — все непрочитанные входящие) |
| `proton-mail-web --open-message <id> [--conversation-id <cid>]` | открыть письмо |
| `proton-mail-web --refresh-inbox` | обновить снимок входящих |
| `proton-mail-web status [--json]` | состояние runtime и авторизации |
| `proton-mail-web inbox [--limit N] [--json]` | письма из текущего снимка |
| `proton-mail-web service status \| start \| stop` | управление фоновым runtime |
| `proton-mail-web --version` | версия приложения |

## IPC

Runtime слушает локальный Unix-сокет:

```
$XDG_RUNTIME_DIR/proton-mail/service.sock
```

Каталог имеет права `0700`, сокет — `0600`. Протокол — JSON Lines,
версия `1`:

```json
{"version":1,"id":"request-1","method":"service.status","params":{}}
{"version":1,"id":"request-1","ok":true,"data":{...},"error":null}
```

Методы: `service.status`, `service.shutdown`, `inbox.get`, `inbox.refresh`,
`message.markRead`, `message.open`, `message.compose`, `app.show`,
`app.hide`. Ошибки возвращаются в `error.code`/`error.message`
(`INVALID_REQUEST`, `UNSUPPORTED_PROTOCOL_VERSION`, `SERVICE_UNAVAILABLE`).

## Снимок входящих

Файл `$XDG_DATA_HOME/dev.modernbyte.protonmail/inbox.json` (по умолчанию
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
      "sender": "Отправитель",
      "senderEmail": "sender@example.com",
      "subject": "Тема письма",
      "unread": true,
      "time": 1766390000000
    }
  ]
}
```

Обновляется после входа в аккаунт каждые 20 секунд, при фокусе/возврате на
вкладку и после действий (`--refresh-inbox`, отметка о прочтении). В поле
`error` может появляться `"auth"`, если сессия Proton истекла.

## Ограничения

- офлайн-режим Proton (service worker) в WebKitGTK может быть недоступен;
- `mailto:` обёртка не регистрирует;
- WebAuthn/аппаратные ключи зависят от версии WebKitGTK и окружения;
  вход по паролю и TOTP работает;
- уведомления зависят от D-Bus-демона уведомлений (например, Noctalia).

## История изменений

См. [CHANGELOG.md](CHANGELOG.md).

## Лицензия

MIT — см. [LICENSE](LICENSE).
