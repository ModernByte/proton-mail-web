#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use javascriptcore::ValueExt;
use notify_rust::{Hint, Notification, NotificationResponse, Timeout, Urgency};
use serde_json::{json, Value};
use tauri::webview::{DownloadEvent, NewWindowResponse, PermissionKind, PermissionResponse};
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindowBuilder};
use webkit2gtk::{
    UserContentInjectedFrames, UserContentManagerExt, UserScript, UserScriptInjectionTime,
    WebViewExt,
};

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
            eprintln!("[proton-mail-web] не удалось показать уведомление: {error}");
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
        eprintln!("[proton-mail-web] CloseNotification({dbus_id}): {error}");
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
                            eprintln!("[proton-mail-web] запись снимка входящих: {error}");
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
            eprintln!("[proton-mail-web] eval: {error}");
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
    eprintln!("[proton-mail-web] page bridge ready");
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
            let _ = inner.tx.send(WorkerEvent::Snapshot(message.clone()));
        }
        "unloading" => {
            inner.ready.store(false, Ordering::SeqCst);
        }
        "log" => {
            let text = as_string(message, "message", 400);
            if !text.is_empty() {
                eprintln!("[proton-mail-web:page] {text}");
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
        eprintln!("[proton-mail-web] нет UserContentManager у WebView");
        return;
    };
    replace_scripts(&manager, include_str!("../ui/bridge.js"));
    if !manager.register_script_message_handler(BRIDGE_HANDLER) {
        eprintln!("[proton-mail-web] не удалось зарегистрировать обработчик {BRIDGE_HANDLER}");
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
        eprintln!("[proton-mail-web] нет UserContentManager у дочернего WebView");
        return;
    };
    replace_scripts(
        &manager,
        "try { Object.defineProperty(window, 'isTauri', { configurable: true, enumerable: true, writable: true, value: false }); } catch (_) {}",
    );
    webview.load_uri(url.as_str());
}

fn main() {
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
                                eprintln!("[proton-mail-web] не удалось подготовить дочерний WebView");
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

            if !initial.actions.is_empty() || initial.focus || initial.hide || initial.quit {
                dispatch_cli(&inner, initial);
            }

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Proton Mail Web");
}
