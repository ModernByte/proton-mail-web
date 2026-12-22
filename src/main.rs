#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use javascriptcore::ValueExt;
use notify_rust::{Hint, Notification, NotificationResponse, Timeout, Urgency};
use serde_json::{json, Value};
use tauri::webview::{DownloadEvent, NewWindowResponse, PermissionKind, PermissionResponse};
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindowBuilder};
use webkit2gtk::{
    UserContentInjectedFrames, UserContentManagerExt, UserScript, UserScriptInjectionTime,
    WebViewExt,
};

macro_rules! elog {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

const START_URL: &str = "https://mail.proton.me";
const BRIDGE_HANDLER: &str = "protonMail";
const APP_ID: &str = "proton-mail-web";
const NOTIFICATION_TIMEOUT_MS: u32 = 15_000;
const MAX_SNAPSHOT_MESSAGES: usize = 50;

/// Домены, которые открываются внутри окна. Всё остальное (ссылки в письмах)
/// уходит в системный браузер.
const INTERNAL_DOMAINS: &[&str] = &[
    "proton.me",
    "protonmail.com",
    "protonvpn.com",
    "protoncalendar.com",
    "protondrive.com",
    "protonpass.com",
    "protonapps.com",
];

static NEW_WINDOW_SEQ: AtomicUsize = AtomicUsize::new(1);

fn is_internal(url: &Url) -> bool {
    match url.scheme() {
        "about" | "blob" | "data" => true,
        "https" | "http" => url
            .host_str()
            .map(|host| {
                INTERNAL_DOMAINS
                    .iter()
                    .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
            })
            .unwrap_or(false),
        _ => false,
    }
}

fn open_external(url: &Url) {
    let _ = Command::new("xdg-open").arg(url.as_str()).spawn();
}

fn downloads_dir() -> PathBuf {
    std::env::var_os("XDG_DOWNLOAD_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
                .join("Downloads")
        })
}

fn unique_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("download");
    let extension = path.extension().and_then(|value| value.to_str());
    for index in 1..1000 {
        let name = match extension {
            Some(extension) => format!("{stem} ({index}).{extension}"),
            None => format!("{stem} ({index})"),
        };
        let candidate = dir.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(file_name)
}

fn download_destination(suggested: &Path, url: &Url) -> PathBuf {
    let dir = downloads_dir();
    let _ = fs::create_dir_all(&dir);
    let file_name = suggested
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            url.path_segments()
                .and_then(|mut segments| segments.next_back())
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "proton-download".to_string())
        .replace('/', "_")
        .replace('\\', "_");
    unique_path(&dir, &file_name)
}

// ── CLI-действия (вызываются из панели Noctalia) ────────────────────────────

#[derive(Debug, Clone)]
enum CliAction {
    Compose,
    MarkRead(String),
    OpenMessage {
        id: String,
        conversation_id: Option<String>,
    },
    RefreshInbox,
}

#[derive(Debug, Default)]
struct ParsedCli {
    actions: Vec<CliAction>,
    focus: bool,
    background: bool,
    hide: bool,
    quit: bool,
}

fn parse_cli_args(args: impl IntoIterator<Item = String>) -> ParsedCli {
    let args: Vec<String> = args.into_iter().collect();
    let mut parsed = ParsedCli::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--compose" => {
                parsed.actions.push(CliAction::Compose);
                parsed.focus = true;
            }
            "--mark-read" => {
                let mut id = "__grouped__".to_string();
                if let Some(next) = args.get(index + 1) {
                    if !next.starts_with("--") {
                        id = next.clone();
                        index += 1;
                    }
                }
                parsed.actions.push(CliAction::MarkRead(id));
            }
            "--open-message" => {
                if let Some(next) = args.get(index + 1) {
                    if !next.starts_with("--") {
                        let id = next.clone();
                        index += 1;
                        let mut conversation_id = None;
                        if args.get(index + 1).map(|value| value == "--conversation-id").unwrap_or(false) {
                            if let Some(value) = args.get(index + 2) {
                                if !value.starts_with("--") {
                                    conversation_id = Some(value.clone());
                                    index += 2;
                                }
                            }
                        }
                        parsed.actions.push(CliAction::OpenMessage { id, conversation_id });
                        parsed.focus = true;
                    }
                }
            }
            "--refresh" | "--refresh-inbox" => {
                parsed.actions.push(CliAction::RefreshInbox);
            }
            "--open" => {
                parsed.focus = true;
            }
            "--hide" => {
                parsed.hide = true;
            }
            "--quit" | "--exit" => {
                parsed.quit = true;
            }
            "--background" => {
                parsed.background = true;
            }
            _ => {}
        }
        index += 1;
    }
    parsed
}

// ── Фоновый воркер: D-Bus-уведомления и снимок входящих ────────────────────

enum WorkerEvent {
    Notify {
        client_id: String,
        title: String,
        body: String,
        tag: String,
    },
    NotificationClose {
        client_id: String,
    },
    Snapshot(Value),
}

struct Inner {
    app: AppHandle,
    tx: Sender<WorkerEvent>,
    ready: AtomicBool,
    pending: Mutex<VecDeque<CliAction>>,
    /// clientId из JS → D-Bus id уведомления.
    notifications: Mutex<HashMap<String, u32>>,
    snapshot_path: PathBuf,
    last_snapshot: Mutex<Option<Value>>,
    started_at: i64,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0)
}

fn sanitize_snapshot(message: &Value) -> Value {
    let updated_at = message
        .get("updatedAt")
        .and_then(Value::as_i64)
        .unwrap_or_else(now_ms);
    let connected = message
        .get("connected")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let unread_count = message
        .get("unreadCount")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .clamp(0, i32::MAX as i64);
    let total_count = message
        .get("totalCount")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .clamp(0, i32::MAX as i64);

    let messages: Vec<Value> = message
        .get("messages")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .take(MAX_SNAPSHOT_MESSAGES)
                .filter_map(|item| {
                    let id = item.get("id")?.as_str()?.trim();
                    if id.is_empty() {
                        return None;
                    }
                    let conversation_id = item
                        .get("conversationId")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                        .unwrap_or(id);
                    let sender = item
                        .get("sender")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .chars()
                        .take(300)
                        .collect::<String>();
                    let sender_email = item
                        .get("senderEmail")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .chars()
                        .take(320)
                        .collect::<String>();
                    let subject = item
                        .get("subject")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .chars()
                        .take(500)
                        .collect::<String>();
                    let unread = item
                        .get("unread")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let time = item.get("time").and_then(Value::as_i64).unwrap_or(0);
                    Some(json!({
                        "id": id,
                        "conversationId": conversation_id,
                        "sender": sender,
                        "senderEmail": sender_email,
                        "subject": subject,
                        "unread": unread,
                        "time": time,
                    }))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut snapshot = json!({
        "schemaVersion": 1,
        "updatedAt": updated_at,
        "connected": connected,
        "unreadCount": unread_count,
        "totalCount": total_count,
        "messages": messages,
    });
    if let Some(error) = message.get("error").and_then(Value::as_str) {
        if !error.is_empty() {
            snapshot["error"] = json!(error.chars().take(80).collect::<String>());
        }
    }
    snapshot
}

fn write_snapshot(path: &Path, message: &Value) -> std::io::Result<()> {
    let snapshot = sanitize_snapshot(message);
    let bytes = serde_json::to_vec(&snapshot).map_err(std::io::Error::other)?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp = parent.join(".inbox.json.tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    drop(file);
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn show_notification(inner: &Arc<Inner>, client_id: String, title: String, body: String, tag: String) {
    let title = if title.trim().is_empty() {
        "Proton Mail".to_string()
    } else {
        title
    };
    let body = if body.trim().is_empty() {
        "Новое письмо".to_string()
    } else {
        body
    };

    let mut notification = Notification::new();
    notification
        .appname("Proton Mail")
        .summary(&title)
        .body(&body)
        .icon(APP_ID)
        .hint(Hint::DesktopEntry(APP_ID.to_string()))
        .hint(Hint::Category("email.arrived".to_string()))
        .urgency(Urgency::Normal)
        .timeout(Timeout::Milliseconds(NOTIFICATION_TIMEOUT_MS))
        // Невидимая кнопка по умолчанию: клик по телу уведомления открывает
        // письмо в приложении. Две видимые кнопки рисует Noctalia.
        .action("default", "Открыть письмо")
        .action("open-in-app", "Открыть в приложении")
        .action("mark-read", "Прочитано");

    match notification.show() {
        Ok(handle) => {
            let dbus_id = handle.id();
            if let Ok(mut map) = inner.notifications.lock() {
                map.insert(client_id.clone(), dbus_id);
            }

            let inner_for_wait = inner.clone();
            let cid_for_wait = client_id.clone();
            let tag_for_wait = tag.clone();
            let _ = thread::Builder::new()
                .name("proton-mail-notify-wait".into())
                .spawn(move || {
                    let action_taken = Arc::new(AtomicBool::new(false));
                    let action_flag = action_taken.clone();
                    let inner_for_handler = inner_for_wait.clone();
                    let cid_for_handler = cid_for_wait.clone();
                    let tag_for_handler = tag_for_wait.clone();

                    let _ = handle.wait_for_response(move |response: &NotificationResponse| {
                        let action = match response {
                            NotificationResponse::Default => Some("open"),
                            NotificationResponse::Action(name) if name == "mark-read" => {
                                Some("mark-read")
                            }
                            NotificationResponse::Action(name)
                                if name == "open-in-app" || name == "default" =>
                            {
                                Some("open")
                            }
                            NotificationResponse::Action(_) => Some("open"),
                            NotificationResponse::Reply(_) => None,
                            NotificationResponse::Closed(_) => None,
                        };

                        if let Ok(mut map) = inner_for_handler.notifications.lock() {
                            map.remove(&cid_for_handler);
                        }

                        if let Some(action) = action {
                            action_flag.store(true, Ordering::SeqCst);
                            if action == "open" {
                                focus_main_window(&inner_for_handler.app);
                            }
                            send_bridge_event(
                                &inner_for_handler,
                                json!({
                                    "type": "notification-action",
                                    "clientId": cid_for_handler,
                                    "action": action,
                                    "tag": tag_for_handler,
                                }),
                            );
                        }
                    });

                    if let Ok(mut map) = inner_for_wait.notifications.lock() {
                        map.remove(&cid_for_wait);
                    }
                    if !action_taken.load(Ordering::SeqCst) {
                        send_bridge_event(
                            &inner_for_wait,
                            json!({
                                "type": "notification-closed",
                                "clientId": cid_for_wait,
                            }),
                        );
                    }
                });
        }
        Err(error) => {
            elog!("[proton-mail-web] не удалось показать уведомление: {error}");
        }
    }
}

fn close_notification(inner: &Arc<Inner>, client_id: &str) {
    let dbus_id = inner
        .notifications
        .lock()
        .ok()
        .and_then(|mut map| map.remove(client_id));
    let Some(dbus_id) = dbus_id else {
        return;
    };

    let result = zbus::block_on(async {
        let connection = zbus::Connection::session().await?;
        connection
            .call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "CloseNotification",
                &dbus_id,
            )
            .await
    });
    if let Err(error) = result {
        // Уведомление могло уже закрыться после действия пользователя.
        elog!("[proton-mail-web] CloseNotification({dbus_id}): {error}");
    }
}

fn spawn_worker(rx: Receiver<WorkerEvent>, inner: Arc<Inner>) {
    let _ = thread::Builder::new()
        .name("proton-mail-worker".into())
        .spawn(move || {
            while let Ok(event) = rx.recv() {
                match event {
                    WorkerEvent::Notify {
                        client_id,
                        title,
                        body,
                        tag,
                    } => show_notification(&inner, client_id, title, body, tag),
                    WorkerEvent::NotificationClose { client_id } => {
                        close_notification(&inner, &client_id)
                    }
                    WorkerEvent::Snapshot(value) => {
                        if let Err(error) = write_snapshot(&inner.snapshot_path, &value) {
                            elog!("[proton-mail-web] запись снимка входящих: {error}");
                        }
                    }
                }
            }
        });
}

// ── Мост Rust ↔ JS ─────────────────────────────────────────────────────────

fn focus_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn hide_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
}

fn send_bridge_event(inner: &Arc<Inner>, payload: Value) {
    let script = format!(
        "window.__protonMailWebBridge && window.__protonMailWebBridge.receive({});",
        payload
    );
    if let Some(window) = inner.app.get_webview_window("main") {
        if let Err(error) = window.eval(script) {
            elog!("[proton-mail-web] eval: {error}");
        }
    }
}

fn cli_payload(action: &CliAction) -> Value {
    match action {
        CliAction::Compose => json!({"type": "cli", "action": "compose"}),
        CliAction::MarkRead(id) => {
            json!({"type": "cli", "action": "mark-read", "id": id})
        }
        CliAction::OpenMessage {
            id,
            conversation_id,
        } => json!({
            "type": "cli",
            "action": "open-message",
            "id": id,
            "conversationId": conversation_id.clone().unwrap_or_default(),
        }),
        CliAction::RefreshInbox => json!({"type": "cli", "action": "refresh-inbox"}),
    }
}

fn send_cli_action(inner: &Arc<Inner>, action: &CliAction) {
    send_bridge_event(inner, cli_payload(action));
}

fn dispatch_cli(inner: &Arc<Inner>, parsed: ParsedCli) {
    if parsed.quit {
        inner.app.exit(0);
        return;
    }
    if parsed.focus {
        focus_main_window(&inner.app);
    }
    if parsed.hide {
        hide_main_window(&inner.app);
    }
    if parsed.actions.is_empty() {
        return;
    }
    if inner.ready.load(Ordering::SeqCst) {
        for action in &parsed.actions {
            send_cli_action(inner, action);
        }
        return;
    }
    let mut queue = match inner.pending.lock() {
        Ok(guard) => guard,
        Err(_) => return,
    };
    if inner.ready.load(Ordering::SeqCst) {
        drop(queue);
        for action in &parsed.actions {
            send_cli_action(inner, action);
        }
        return;
    }
    queue.extend(parsed.actions);
}

fn handle_ready(inner: &Arc<Inner>) {
    if inner.ready.swap(true, Ordering::SeqCst) {
        return;
    }
    elog!("[proton-mail-web] page bridge ready");
    let pending: Vec<CliAction> = match inner.pending.lock() {
        Ok(mut queue) => queue.drain(..).collect(),
        Err(_) => Vec::new(),
    };
    for action in pending {
        send_cli_action(inner, &action);
    }
}

fn as_string(message: &Value, key: &str, limit: usize) -> String {
    message
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(limit)
        .collect()
}

fn handle_bridge_message(inner: &Arc<Inner>, message: &Value) {
    let kind = message.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "ready" => handle_ready(inner),
        "notify" => {
            let client_id = as_string(message, "clientId", 64);
            if client_id.is_empty() {
                return;
            }
            let _ = inner.tx.send(WorkerEvent::Notify {
                client_id,
                title: as_string(message, "title", 300),
                body: as_string(message, "body", 1200),
                tag: as_string(message, "tag", 256),
            });
        }
        "notification-close" => {
            let client_id = as_string(message, "clientId", 64);
            if !client_id.is_empty() {
                let _ = inner
                    .tx
                    .send(WorkerEvent::NotificationClose { client_id });
            }
        }
        "snapshot" => {
            let snapshot = sanitize_snapshot(message);
            if let Ok(mut guard) = inner.last_snapshot.lock() {
                *guard = Some(snapshot);
            }
            let _ = inner.tx.send(WorkerEvent::Snapshot(message.clone()));
        }
        "unloading" => {
            inner.ready.store(false, Ordering::SeqCst);
        }
        "log" => {
            let text = as_string(message, "message", 400);
            if !text.is_empty() {
                elog!("[proton-mail-web:page] {text}");
            }
        }
        _ => {}
    }
}

/// Tauri 2 defines `window.isTauri = true` as a non-configurable property in
/// its own init script, which runs before any `initialization_script`. Proton
/// treats that generic marker as its own native desktop client and creates the
/// auth session fork with a native ChildClientID, breaking login with
/// "Invalid selector" (ProtonMail/WebClients#532). Remove Tauri's user scripts
/// and install only the document-start scripts we need, so Proton sees the
/// normal web client identity.
fn replace_scripts(manager: &webkit2gtk::UserContentManager, source: &str) {
    manager.remove_all_scripts();
    let script = UserScript::new(
        source,
        UserContentInjectedFrames::TopFrame,
        UserScriptInjectionTime::Start,
        &[],
        &[],
    );
    manager.add_script(&script);
}

fn register_bridge(
    webview: tauri::webview::PlatformWebview,
    inner: Arc<Inner>,
    start_url: Url,
) {
    let webview = webview.inner();
    let Some(manager) = webview.user_content_manager() else {
        elog!("[proton-mail-web] нет UserContentManager у WebView");
        return;
    };
    replace_scripts(&manager, include_str!("../ui/bridge.js"));
    if !manager.register_script_message_handler(BRIDGE_HANDLER) {
        elog!("[proton-mail-web] не удалось зарегистрировать обработчик {BRIDGE_HANDLER}");
        return;
    }
    manager.connect_script_message_received(Some(BRIDGE_HANDLER), move |_manager, result| {
        let Some(raw) = result
            .js_value()
            .filter(ValueExt::is_string)
            .map(|value| value.to_str().to_string())
        else {
            return;
        };
        if let Ok(message) = serde_json::from_str::<Value>(&raw) {
            handle_bridge_message(&inner, &message);
        }
    });
    webview.load_uri(start_url.as_str());
}

/// Internal child windows also need Tauri's `isTauri` marker stripped before
/// the Proton page loads, but they do not get the bridge (as before).
fn prepare_child_webview(webview: tauri::webview::PlatformWebview, url: Url) {
    let webview = webview.inner();
    let Some(manager) = webview.user_content_manager() else {
        elog!("[proton-mail-web] нет UserContentManager у дочернего WebView");
        return;
    };
    replace_scripts(
        &manager,
        "try { Object.defineProperty(window, 'isTauri', { configurable: true, enumerable: true, writable: true, value: false }); } catch (_) {}",
    );
    webview.load_uri(url.as_str());
}

// ── Локальный IPC (Unix Domain Socket, JSON Lines) ──────────────────────────

fn runtime_socket_path() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!(
                "proton-mail-{}",
                std::env::var("USER").unwrap_or_else(|_| "user".to_string())
            ))
        });
    base.join("proton-mail").join("service.sock")
}

fn ipc_response(id: Value, ok: bool, data: Value, error: Value) -> Value {
    json!({
        "version": 1,
        "id": id,
        "ok": ok,
        "data": data,
        "error": error,
    })
}

fn ipc_error(id: Value, code: &str, message: &str) -> Value {
    ipc_response(
        id,
        false,
        Value::Null,
        json!({"code": code, "message": message}),
    )
}

fn default_snapshot() -> Value {
    json!({
        "schemaVersion": 1,
        "updatedAt": 0,
        "connected": false,
        "unreadCount": 0,
        "totalCount": 0,
        "messages": [],
    })
}

fn current_snapshot(inner: &Arc<Inner>) -> Value {
    inner
        .last_snapshot
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .unwrap_or_else(default_snapshot)
}

fn service_status(inner: &Arc<Inner>) -> Value {
    let snapshot = current_snapshot(inner);
    let connected = snapshot
        .get("connected")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let error = snapshot
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("");
    let ready = inner.ready.load(Ordering::SeqCst);
    let authentication = if connected {
        "authenticated"
    } else if error == "auth" {
        "auth_required"
    } else if ready {
        "unknown"
    } else {
        "checking"
    };
    let gui_visible = inner
        .app
        .get_webview_window("main")
        .and_then(|window| window.is_visible().ok())
        .unwrap_or(false);
    json!({
        "service": "running",
        "ready": ready,
        "authentication": authentication,
        "connected": connected,
        "guiVisible": gui_visible,
        "unreadCount": snapshot.get("unreadCount").cloned().unwrap_or(json!(0)),
        "totalCount": snapshot.get("totalCount").cloned().unwrap_or(json!(0)),
        "updatedAt": snapshot.get("updatedAt").cloned().unwrap_or(json!(0)),
        "error": if error.is_empty() { Value::Null } else { json!(error) },
        "uptimeMs": now_ms().saturating_sub(inner.started_at),
    })
}

fn ipc_required_id(params: &Value, key: &str) -> Result<String, (&'static str, String)> {
    let value = params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if value.is_empty() {
        return Err(("INVALID_REQUEST", format!("{key} is required")));
    }
    if value.len() > 1024 || value.chars().any(|ch| ch.is_control()) {
        return Err(("INVALID_REQUEST", format!("{key} is invalid")));
    }
    Ok(value.to_string())
}

fn dispatch_ipc_method(
    inner: &Arc<Inner>,
    method: &str,
    params: &Value,
) -> Result<Value, (&'static str, String)> {
    match method {
        "service.status" => Ok(service_status(inner)),
        "service.shutdown" => {
            let app = inner.app.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(150));
                let _ = fs::remove_file(runtime_socket_path());
                app.exit(0);
            });
            Ok(json!({"stopping": true}))
        }
        "inbox.get" => {
            let limit = match params.get("limit") {
                None | Some(Value::Null) => MAX_SNAPSHOT_MESSAGES,
                Some(value) => match value.as_u64() {
                    Some(limit) => limit.clamp(1, MAX_SNAPSHOT_MESSAGES as u64) as usize,
                    None => {
                        return Err((
                            "INVALID_REQUEST",
                            "limit must be a positive integer".to_string(),
                        ))
                    }
                },
            };
            let mut snapshot = current_snapshot(inner);
            if let Some(messages) = snapshot.get_mut("messages").and_then(Value::as_array_mut) {
                messages.truncate(limit);
            }
            Ok(snapshot)
        }
        "inbox.refresh" => {
            dispatch_cli(
                inner,
                ParsedCli {
                    actions: vec![CliAction::RefreshInbox],
                    ..Default::default()
                },
            );
            Ok(json!({"queued": true}))
        }
        "message.markRead" => {
            let id = match params
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                Some(value)
                    if value.len() <= 1024 && !value.chars().any(|ch| ch.is_control()) =>
                {
                    value.to_string()
                }
                Some(_) => return Err(("INVALID_REQUEST", "id is invalid".to_string())),
                None => "__grouped__".to_string(),
            };
            dispatch_cli(
                inner,
                ParsedCli {
                    actions: vec![CliAction::MarkRead(id.clone())],
                    ..Default::default()
                },
            );
            Ok(json!({"queued": true, "id": id}))
        }
        "message.open" => {
            let id = ipc_required_id(params, "id")?;
            let conversation_id = match params
                .get("conversationId")
                .or_else(|| params.get("conversation_id"))
            {
                None | Some(Value::Null) => None,
                Some(Value::String(text)) => {
                    let value = text.trim();
                    if value.is_empty() {
                        None
                    } else if value.len() > 1024 || value.chars().any(|ch| ch.is_control()) {
                        return Err(("INVALID_REQUEST", "conversationId is invalid".to_string()));
                    } else {
                        Some(value.to_string())
                    }
                }
                Some(_) => {
                    return Err((
                        "INVALID_REQUEST",
                        "conversationId must be a string".to_string(),
                    ))
                }
            };
            dispatch_cli(
                inner,
                ParsedCli {
                    actions: vec![CliAction::OpenMessage { id, conversation_id }],
                    focus: true,
                    ..Default::default()
                },
            );
            Ok(json!({"queued": true}))
        }
        "message.compose" => {
            dispatch_cli(
                inner,
                ParsedCli {
                    actions: vec![CliAction::Compose],
                    focus: true,
                    ..Default::default()
                },
            );
            Ok(json!({"queued": true}))
        }
        "app.show" => {
            focus_main_window(&inner.app);
            Ok(json!({"visible": true}))
        }
        "app.hide" => {
            hide_main_window(&inner.app);
            Ok(json!({"visible": false}))
        }
        _ => Err(("INVALID_REQUEST", format!("Unknown method: {method}"))),
    }
}

fn process_ipc_request(inner: &Arc<Inner>, request: &Value) -> Value {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    if request.get("version").and_then(Value::as_i64) != Some(1) {
        return ipc_error(
            id,
            "UNSUPPORTED_PROTOCOL_VERSION",
            "Only protocol version 1 is supported",
        );
    }
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return ipc_error(id, "INVALID_REQUEST", "Missing method");
    };
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    if !params.is_object() {
        return ipc_error(id, "INVALID_REQUEST", "params must be an object");
    }
    match dispatch_ipc_method(inner, method, &params) {
        Ok(data) => ipc_response(id, true, data, Value::Null),
        Err((code, message)) => ipc_error(id, code, &message),
    }
}

fn handle_ipc_connection(inner: Arc<Inner>, stream: UnixStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_stream);
    let mut writer = stream;
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(line.trim()) {
            Ok(request) => process_ipc_request(&inner, &request),
            Err(error) => ipc_error(
                Value::Null,
                "INVALID_REQUEST",
                &format!("Invalid JSON: {error}"),
            ),
        };
        let Ok(mut bytes) = serde_json::to_vec(&response) else {
            break;
        };
        bytes.push(b'\n');
        if writer.write_all(&bytes).is_err() || writer.flush().is_err() {
            break;
        }
    }
}

fn spawn_ipc_server(inner: Arc<Inner>) {
    let _ = thread::Builder::new()
        .name("proton-mail-ipc".into())
        .spawn(move || {
            let socket_path = runtime_socket_path();
            if let Some(dir) = socket_path.parent() {
                if let Err(error) = fs::create_dir_all(dir) {
                    elog!(
                        "[proton-mail-web] IPC: не удалось создать каталог {}: {error}",
                        dir.display()
                    );
                    return;
                }
                if let Err(error) = fs::set_permissions(dir, fs::Permissions::from_mode(0o700)) {
                    elog!(
                        "[proton-mail-web] IPC: не удалось выставить права на {}: {error}",
                        dir.display()
                    );
                    return;
                }
            }
            if let Ok(metadata) = fs::symlink_metadata(&socket_path) {
                if !metadata.file_type().is_socket() {
                    elog!(
                        "[proton-mail-web] IPC: {} существует и не является сокетом",
                        socket_path.display()
                    );
                    return;
                }
                match UnixStream::connect(&socket_path) {
                    Ok(_) => {
                        elog!(
                            "[proton-mail-web] IPC: активный runtime уже слушает {}",
                            socket_path.display()
                        );
                        return;
                    }
                    Err(_) => {
                        let _ = fs::remove_file(&socket_path);
                    }
                }
            }
            let listener = match UnixListener::bind(&socket_path) {
                Ok(listener) => listener,
                Err(error) => {
                    elog!(
                        "[proton-mail-web] IPC: bind {}: {error}",
                        socket_path.display()
                    );
                    return;
                }
            };
            if let Err(error) = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600)) {
                elog!("[proton-mail-web] IPC: chmod socket: {error}");
                return;
            }
            elog!("[proton-mail-web] IPC listening on {}", socket_path.display());
            for connection in listener.incoming() {
                match connection {
                    Ok(stream) => {
                        let inner = inner.clone();
                        let _ = thread::Builder::new()
                            .name("proton-mail-ipc-conn".into())
                            .spawn(move || handle_ipc_connection(inner, stream));
                    }
                    Err(error) => elog!("[proton-mail-web] IPC accept: {error}"),
                }
            }
        });
}

fn send_ipc_request(method: &str, params: Value) -> std::io::Result<Value> {
    let mut stream = UnixStream::connect(runtime_socket_path())?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let request = json!({
        "version": 1,
        "id": format!("cli-{}", std::process::id()),
        "method": method,
        "params": params,
    });
    let mut payload = serde_json::to_vec(&request).map_err(std::io::Error::other)?;
    payload.push(b'\n');
    stream.write_all(&payload)?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    if line.trim().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "empty IPC response",
        ));
    }
    serde_json::from_str(&line).map_err(std::io::Error::other)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CliOutput {
    Silent,
    Json,
    Human,
}

struct CliIpcPlan {
    requests: Vec<(String, Value)>,
    output: CliOutput,
    fallback_launch: bool,
}

fn plan_cli_ipc(args: &[String]) -> Option<CliIpcPlan> {
    if args.is_empty() || args.iter().any(|arg| arg == "--background") {
        return None;
    }
    let json_output = args.iter().any(|arg| arg == "--json");
    let output = if json_output {
        CliOutput::Json
    } else {
        CliOutput::Human
    };
    match args[0].as_str() {
        "status" => {
            return Some(CliIpcPlan {
                requests: vec![("service.status".to_string(), json!({}))],
                output,
                fallback_launch: false,
            })
        }
        "inbox" => {
            let mut params = json!({});
            if let Some(index) = args.iter().position(|arg| arg == "--limit") {
                if let Some(limit) = args.get(index + 1).and_then(|value| value.parse::<u64>().ok())
                {
                    params = json!({"limit": limit});
                }
            }
            return Some(CliIpcPlan {
                requests: vec![("inbox.get".to_string(), params)],
                output,
                fallback_launch: false,
            });
        }
        "service" => {
            return match args.get(1).map(String::as_str) {
                Some("status") => Some(CliIpcPlan {
                    requests: vec![("service.status".to_string(), json!({}))],
                    output,
                    fallback_launch: false,
                }),
                Some("stop") | Some("shutdown") => Some(CliIpcPlan {
                    requests: vec![("service.shutdown".to_string(), json!({}))],
                    output: CliOutput::Silent,
                    fallback_launch: false,
                }),
                _ => None,
            };
        }
        _ => {}
    }

    let parsed = parse_cli_args(args.iter().cloned());
    if parsed.quit {
        return Some(CliIpcPlan {
            requests: vec![("service.shutdown".to_string(), json!({}))],
            output: CliOutput::Silent,
            fallback_launch: false,
        });
    }
    let has_actions = !parsed.actions.is_empty();
    let mut requests = Vec::new();
    for action in parsed.actions {
        match action {
            CliAction::Compose => requests.push(("message.compose".to_string(), json!({}))),
            CliAction::MarkRead(id) => {
                requests.push(("message.markRead".to_string(), json!({"id": id})))
            }
            CliAction::OpenMessage { id, conversation_id } => requests.push((
                "message.open".to_string(),
                json!({
                    "id": id,
                    "conversationId": conversation_id.unwrap_or_default(),
                }),
            )),
            CliAction::RefreshInbox => {
                requests.push(("inbox.refresh".to_string(), json!({})))
            }
        }
    }
    if parsed.hide {
        requests.push(("app.hide".to_string(), json!({})));
    }
    if requests.is_empty() && parsed.focus {
        requests.push(("app.show".to_string(), json!({})));
    }
    if requests.is_empty() {
        return None;
    }
    let fallback_launch = has_actions || (parsed.focus && !parsed.hide);
    Some(CliIpcPlan {
        requests,
        output: CliOutput::Silent,
        fallback_launch,
    })
}

fn format_ipc_error(response: &Value) -> String {
    let null = Value::Null;
    let error = response.get("error").unwrap_or(&null);
    let code = error.get("code").and_then(Value::as_str).unwrap_or("");
    let message = error.get("message").and_then(Value::as_str).unwrap_or("");
    if code.is_empty() {
        if message.is_empty() {
            "unknown error".to_string()
        } else {
            message.to_string()
        }
    } else if message.is_empty() {
        code.to_string()
    } else {
        format!("{code}: {message}")
    }
}

fn emit_ipc_response(output: CliOutput, method: &str, response: &Value) {
    let ok = response.get("ok").and_then(Value::as_bool).unwrap_or(false);
    match output {
        CliOutput::Json => {
            if let Ok(text) = serde_json::to_string(response) {
                println!("{text}");
            }
        }
        CliOutput::Silent => {
            if !ok {
                elog!("proton-mail-web: {}", format_ipc_error(response));
            }
        }
        CliOutput::Human => {
            if !ok {
                elog!("proton-mail-web: {}", format_ipc_error(response));
                return;
            }
            let null = Value::Null;
            let data = response.get("data").unwrap_or(&null);
            match method {
                "service.status" => {
                    println!(
                        "service: {}",
                        data.get("service").and_then(Value::as_str).unwrap_or("unknown")
                    );
                    println!(
                        "authentication: {}",
                        data.get("authentication")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                    );
                    println!(
                        "connected: {}",
                        data.get("connected").and_then(Value::as_bool).unwrap_or(false)
                    );
                    println!(
                        "guiVisible: {}",
                        data.get("guiVisible").and_then(Value::as_bool).unwrap_or(false)
                    );
                    println!(
                        "unread: {} / total: {}",
                        data.get("unreadCount").and_then(Value::as_u64).unwrap_or(0),
                        data.get("totalCount").and_then(Value::as_u64).unwrap_or(0)
                    );
                }
                "inbox.get" => {
                    let unread = data.get("unreadCount").and_then(Value::as_u64).unwrap_or(0);
                    let total = data.get("totalCount").and_then(Value::as_u64).unwrap_or(0);
                    println!("unread: {unread}, total: {total}");
                    if let Some(messages) = data.get("messages").and_then(Value::as_array) {
                        for message in messages {
                            let mark = if message
                                .get("unread")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                            {
                                "*"
                            } else {
                                " "
                            };
                            let sender = message
                                .get("sender")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let subject = message
                                .get("subject")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            println!("{mark} {sender} — {subject}");
                        }
                    }
                }
                _ => println!("ok"),
            }
        }
    }
}

fn run_cli_ipc(plan: CliIpcPlan) -> Option<bool> {
    let mut all_ok = true;
    let mut handled_any = false;
    for (method, params) in plan.requests {
        match send_ipc_request(&method, params) {
            Ok(response) => {
                handled_any = true;
                let ok = response.get("ok").and_then(Value::as_bool).unwrap_or(false);
                if !ok {
                    all_ok = false;
                }
                emit_ipc_response(plan.output, &method, &response);
            }
            Err(error) => {
                if plan.fallback_launch && !handled_any {
                    return None;
                }
                let response = ipc_error(
                    Value::Null,
                    "SERVICE_UNAVAILABLE",
                    &format!("Runtime unavailable: {error}"),
                );
                emit_ipc_response(plan.output, &method, &response);
                all_ok = false;
                break;
            }
        }
    }
    Some(all_ok)
}

fn handle_service_start() {
    let socket = runtime_socket_path();
    if UnixStream::connect(&socket).is_ok() {
        println!("proton-mail-web: runtime already running");
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        elog!("proton-mail-web: не удалось определить путь к бинарнику");
        std::process::exit(1);
    };
    let spawned = Command::new("setsid")
        .arg("-f")
        .arg(&exe)
        .arg("--background")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .or_else(|_| {
            Command::new(&exe)
                .arg("--background")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        });
    match spawned {
        Ok(_) => {
            for _ in 0..50 {
                if UnixStream::connect(&socket).is_ok() {
                    println!("proton-mail-web: runtime started");
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
            elog!("proton-mail-web: runtime did not open IPC socket in time");
            std::process::exit(1);
        }
        Err(error) => {
            elog!("proton-mail-web: failed to start runtime: {error}");
            std::process::exit(1);
        }
    }
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args
        .first()
        .map(|arg| arg == "--version" || arg == "-V")
        .unwrap_or(false)
    {
        println!("proton-mail-web {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if raw_args.first().map(String::as_str) == Some("service")
        && raw_args.get(1).map(String::as_str) == Some("start")
    {
        handle_service_start();
        return;
    }
    if let Some(plan) = plan_cli_ipc(&raw_args) {
        if let Some(ok) = run_cli_ipc(plan) {
            std::process::exit(if ok { 0 } else { 1 });
        }
    }

    let (tx, rx) = mpsc::channel::<WorkerEvent>();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            let mut parsed = parse_cli_args(argv.into_iter().skip(1));
            if parsed.actions.is_empty()
                && !parsed.focus
                && !parsed.background
                && !parsed.hide
                && !parsed.quit
            {
                parsed.focus = true;
            }
            if let Some(inner) = app.try_state::<Arc<Inner>>() {
                dispatch_cli(&inner.inner().clone(), parsed);
            } else {
                focus_main_window(app);
            }
        }))
        .setup(move |app| {
            let data_dir = app.path().app_data_dir()?;
            let webkit_dir = data_dir.join("webkit");
            fs::create_dir_all(&webkit_dir)?;

            let inner = Arc::new(Inner {
                app: app.handle().clone(),
                tx: tx.clone(),
                ready: AtomicBool::new(false),
                pending: Mutex::new(VecDeque::new()),
                notifications: Mutex::new(HashMap::new()),
                snapshot_path: data_dir.join("inbox.json"),
                last_snapshot: Mutex::new(None),
                started_at: now_ms(),
            });
            spawn_worker(rx, inner.clone());
            app.manage(inner.clone());

            let app_handle = app.handle().clone();
            let start_url: Url = START_URL.parse().expect("valid start url");
            let blank_url: Url = "about:blank".parse().expect("valid blank url");
            let initial = parse_cli_args(std::env::args().skip(1));

            let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(blank_url.clone()))
                .title("Proton Mail")
                .inner_size(1280.0, 900.0)
                .min_inner_size(720.0, 520.0)
                .data_directory(webkit_dir)
                .enable_clipboard_access()
                .zoom_hotkeys_enabled(true)
                .visible(!initial.background)
                .on_navigation(|url| {
                    if is_internal(url) {
                        true
                    } else {
                        open_external(url);
                        false
                    }
                })
                .on_new_window(move |url, features| {
                    if !is_internal(&url) {
                        open_external(&url);
                        return NewWindowResponse::Deny;
                    }
                    let label = format!("mail-{}", NEW_WINDOW_SEQ.fetch_add(1, Ordering::Relaxed));
                    match WebviewWindowBuilder::new(
                        &app_handle,
                        label,
                        WebviewUrl::External(blank_url.clone()),
                    )
                    .window_features(features)
                    .title("Proton Mail")
                    .inner_size(1000.0, 760.0)
                    .enable_clipboard_access()
                    .build()
                    {
                        Ok(window) => {
                            let child_url = url;
                            if window
                                .with_webview(move |platform| prepare_child_webview(platform, child_url))
                                .is_err()
                            {
                                elog!("[proton-mail-web] не удалось подготовить дочерний WebView");
                            }
                            NewWindowResponse::Create { window }
                        }
                        Err(_) => NewWindowResponse::Deny,
                    }
                })
                .on_download(|_webview, event| {
                    if let DownloadEvent::Requested { url, destination } = event {
                        *destination = download_destination(destination, &url);
                    }
                    true
                })
                .on_permission_request(|_webview, kind| match kind {
                    PermissionKind::Notifications => PermissionResponse::Allow,
                    _ => PermissionResponse::Default,
                })
                .build()?;

            // Фоновый runtime не завершается при закрытии окна: окно
            // скрывается, WebView и синхронизация продолжают работать.
            let window_for_close = window.clone();
            window.on_window_event(move |event| {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = window_for_close.hide();
                }
            });

            let inner_for_bridge = inner.clone();
            let start_url_for_bridge = start_url;
            window.with_webview(move |platform| {
                register_bridge(platform, inner_for_bridge, start_url_for_bridge);
            })?;

            spawn_ipc_server(inner.clone());

            if !initial.actions.is_empty() || initial.focus || initial.hide || initial.quit {
                dispatch_cli(&inner, initial);
            }

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Proton Mail Web");
}
