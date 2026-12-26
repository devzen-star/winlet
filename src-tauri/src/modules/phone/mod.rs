pub mod server;
pub mod web_ui;

use crate::modules::clipboard::win32::{read_clipboard_text_now, write_text_to_clipboard};
use crate::modules::launcher::actions::open_shell_item;
use crate::modules::phone::server::{spawn_http_server, ServerContext};
use crate::modules::shelf::{pick_multiple_files_dialog, ShelfState};
use qrcode::QrCode;
use serde::Serialize;
use std::fs;
use std::net::{IpAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, State};

/// Один элемент обмена между ПК и телефоном
#[derive(Debug, Clone, Serialize)]
pub struct PhoneTransferItem {
    pub id: String,
    /// `"from_pc" | "from_phone"`
    pub direction: String,
    /// `"file" | "photo" | "text" | "link"`
    pub kind: String,
    pub name: String,
    pub text: Option<String>,
    pub file_path: Option<String>,
    pub size_bytes: u64,
    pub created_at: u64,
}

/// Событие о новом файле, фото, тексте или ссылке с телефона
#[derive(Debug, Clone, Serialize)]
pub struct PhoneReceivedEvent {
    pub kind: String,
    pub name: String,
    pub text: Option<String>,
    pub file_path: Option<String>,
}

/// Текущее состояние локального веб-сервера и QR-кода для вкладки «Телефон»
#[derive(Debug, Clone, Serialize)]
pub struct PhoneStatusPayload {
    pub running: bool,
    pub url: Option<String>,
    pub qr_svg: Option<String>,
    pub lan_ip: String,
    pub port: u16,
    pub receive_dir: String,
    pub items: Vec<PhoneTransferItem>,
}

struct RunningServerInfo {
    running: Arc<AtomicBool>,
    lan_ip: String,
    port: u16,
    url: String,
    qr_svg: String,
}

pub struct PhoneBridgeState {
    server: Mutex<Option<RunningServerInfo>>,
    items: Arc<Mutex<Vec<PhoneTransferItem>>>,
    receive_dir: PathBuf,
}

impl Default for PhoneBridgeState {
    fn default() -> Self {
        let base = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            server: Mutex::new(None),
            items: Arc::new(Mutex::new(Vec::new())),
            receive_dir: base.join("WinIsland"),
        }
    }
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext.to_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "heic" | "avif"
    )
}

pub fn is_probable_url(text: &str) -> bool {
    let t = text.trim();
    if t.contains(char::is_whitespace) || t.len() < 4 {
        return false;
    }
    let lower = t.to_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.")
}

pub fn sanitize_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file.bin");
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            other => other,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        format!("file_{}.bin", now_secs())
    } else {
        trimmed.to_string()
    }
}

pub fn unique_target_path(dir: &Path, file_name: &str) -> PathBuf {
    let direct = dir.join(file_name);
    if !direct.exists() {
        return direct;
    }
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    for i in 1..1000 {
        let candidate = if ext.is_empty() {
            dir.join(format!("{stem}_{i}"))
        } else {
            dir.join(format!("{stem}_{i}.{ext}"))
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{}_{}", now_secs(), file_name))
}

/// Определяет локальный IPv4-адрес ПК в домашней Wi-Fi / LAN сети без внешних запросов
fn detect_lan_ipv4() -> String {
    // UDP connect не отправляет пакетов, но заставляет ОС выбрать активный LAN-интерфейс
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() || sock.connect("192.168.1.1:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                if let IpAddr::V4(v4) = addr.ip() {
                    if !v4.is_loopback() && !v4.is_link_local() {
                        return v4.to_string();
                    }
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

fn generate_session_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u128;
    let mixed = nanos ^ (pid.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut out = String::with_capacity(8);
    let mut v = mixed;
    for _ in 0..8 {
        out.push(ALPHABET[(v as usize) % ALPHABET.len()] as char);
        v >>= 5;
    }
    out
}

/// Строит чистый векторный SVG QR-кода без внешних зависимостей
fn render_qr_svg(content: &str) -> Result<String, String> {
    let code = QrCode::new(content.as_bytes()).map_err(|e| format!("QR error: {e}"))?;
    let width = code.width();
    let quiet = 2usize;
    let total = width + quiet * 2;
    let mut path = String::with_capacity(width * width * 8);

    for y in 0..width {
        for x in 0..width {
            if code[(x, y)] == qrcode::Color::Dark {
                let px = x + quiet;
                let py = y + quiet;
                path.push_str(&format!("M{px} {py}h1v1h-1z"));
            }
        }
    }

    Ok(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {total} {total}" shape-rendering="crispEdges"><rect width="100%" height="100%" fill="#ffffff"/><path d="{path}" fill="#0b0c12"/></svg>"##
    ))
}

fn build_status(state: &PhoneBridgeState) -> PhoneStatusPayload {
    let items = state.items.lock().map(|g| g.clone()).unwrap_or_default();
    let receive_dir = state.receive_dir.to_string_lossy().to_string();

    if let Ok(guard) = state.server.lock() {
        if let Some(info) = guard.as_ref() {
            return PhoneStatusPayload {
                running: true,
                url: Some(info.url.clone()),
                qr_svg: Some(info.qr_svg.clone()),
                lan_ip: info.lan_ip.clone(),
                port: info.port,
                receive_dir,
                items,
            };
        }
    }

    PhoneStatusPayload {
        running: false,
        url: None,
        qr_svg: None,
        lan_ip: detect_lan_ipv4(),
        port: 0,
        receive_dir,
        items,
    }
}

#[tauri::command]
pub fn get_phone_status(state: State<'_, PhoneBridgeState>) -> PhoneStatusPayload {
    build_status(&state)
}

#[tauri::command]
pub async fn start_phone_server(app: AppHandle) -> Result<PhoneStatusPayload, String> {
    let state = app.state::<PhoneBridgeState>();
    {
        if let Ok(guard) = state.server.lock() {
            if guard.is_some() {
                return Ok(build_status(&state));
            }
        }
    }

    let en = crate::i18n::app_is_en(&app);
    let listener = TcpListener::bind("0.0.0.0:17824")
        .or_else(|_| TcpListener::bind("0.0.0.0:0"))
        .map_err(|e| {
            if en {
                format!("Failed to open local server port: {e}")
            } else {
                format!("Не удалось открыть порт локального сервера: {e}")
            }
        })?;
    let port = listener
        .local_addr()
        .map_err(|e| {
            if en {
                format!("Server address error: {e}")
            } else {
                format!("Ошибка адреса сервера: {e}")
            }
        })?
        .port();

    let lan_ip = detect_lan_ipv4();
    let token = generate_session_token();
    let url = format!("http://{lan_ip}:{port}/?t={token}");
    let qr_svg = render_qr_svg(&url)?;
    let running = Arc::new(AtomicBool::new(true));

    let ctx = Arc::new(ServerContext {
        app: app.clone(),
        running: Arc::clone(&running),
        token: token.clone(),
        host_label: format!("{lan_ip}:{port}"),
        receive_dir: state.receive_dir.clone(),
        items: Arc::clone(&state.items),
    });

    spawn_http_server(listener, ctx);

    if let Ok(mut guard) = state.server.lock() {
        *guard = Some(RunningServerInfo {
            running,
            lan_ip,
            port,
            url,
            qr_svg,
        });
    }

    Ok(build_status(&state))
}

#[tauri::command]
pub async fn stop_phone_server(app: AppHandle) -> Result<PhoneStatusPayload, String> {
    let state = app.state::<PhoneBridgeState>();
    let stopped = state.server.lock().ok().and_then(|mut g| g.take());
    if let Some(info) = stopped {
        info.running.store(false, Ordering::Relaxed);
        // Будим блокирующий accept(), чтобы поток сервера сразу завершился
        let _ = TcpStream::connect(("127.0.0.1", info.port));
    }
    Ok(build_status(&state))
}

fn append_pc_items(app: &AppHandle, new_items: Vec<PhoneTransferItem>) -> Vec<PhoneTransferItem> {
    let state = app.state::<PhoneBridgeState>();
    let updated = {
        let Ok(mut guard) = state.items.lock() else {
            return Vec::new();
        };
        for item in new_items.into_iter().rev() {
            guard.insert(0, item);
        }
        if guard.len() > 60 {
            guard.truncate(60);
        }
        guard.clone()
    };
    let _ = app.emit("island:phone-updated", &updated);
    updated
}

fn make_pc_file_item(path_str: &str) -> Option<PhoneTransferItem> {
    let p = Path::new(path_str);
    let meta = fs::metadata(p).ok()?;
    if !meta.is_file() {
        return None;
    }
    let name = p.file_name()?.to_string_lossy().to_string();
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
    let kind = if is_image_ext(ext) { "photo" } else { "file" };
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some(PhoneTransferItem {
        id: format!("pc_file_{ms}"),
        direction: "from_pc".to_string(),
        kind: kind.to_string(),
        name,
        text: None,
        file_path: Some(path_str.to_string()),
        size_bytes: meta.len(),
        created_at: now_secs(),
    })
}

#[tauri::command]
pub fn phone_share_text(app: AppHandle, text: String) -> Result<Vec<PhoneTransferItem>, String> {
    let en = crate::i18n::app_is_en(&app);
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        return Err(if en {
            "Enter text or link"
        } else {
            "Введите текст или ссылку"
        }
        .to_string());
    }
    let is_link = is_probable_url(&trimmed);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let item = PhoneTransferItem {
        id: format!("pc_txt_{ms}"),
        direction: "from_pc".to_string(),
        kind: if is_link { "link" } else { "text" }.to_string(),
        name: if is_link {
            if en { "Link from PC" } else { "Ссылка с ПК" }.to_string()
        } else {
            if en { "Text from PC" } else { "Текст с ПК" }.to_string()
        },
        text: Some(trimmed.clone()),
        file_path: None,
        size_bytes: trimmed.len() as u64,
        created_at: now_secs(),
    };
    Ok(append_pc_items(&app, vec![item]))
}

#[tauri::command]
pub fn phone_share_clipboard(app: AppHandle) -> Result<Vec<PhoneTransferItem>, String> {
    let en = crate::i18n::app_is_en(&app);
    let text = read_clipboard_text_now()
        .ok()
        .flatten()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            if en {
                "Clipboard has no text or link"
            } else {
                "В буфере обмена нет текста или ссылки"
            }
            .to_string()
        })?;
    phone_share_text(app, text)
}

#[tauri::command]
pub async fn phone_pick_and_share_files(app: AppHandle) -> Result<Vec<PhoneTransferItem>, String> {
    let en = crate::i18n::app_is_en(&app);
    let paths = tauri::async_runtime::spawn_blocking(pick_multiple_files_dialog)
        .await
        .map_err(|e| {
            if en {
                format!("File picker error: {e}")
            } else {
                format!("Ошибка диалога выбора файлов: {e}")
            }
        })?;
    let mut new_items = Vec::new();
    for p in paths {
        if let Some(it) = make_pc_file_item(&p) {
            new_items.push(it);
        }
    }
    if new_items.is_empty() {
        let state = app.state::<PhoneBridgeState>();
        return Ok(state.items.lock().map(|g| g.clone()).unwrap_or_default());
    }
    Ok(append_pc_items(&app, new_items))
}

#[tauri::command]
pub fn phone_share_from_shelf(app: AppHandle) -> Result<Vec<PhoneTransferItem>, String> {
    let en = crate::i18n::app_is_en(&app);
    let shelf_paths: Vec<String> = app
        .state::<ShelfState>()
        .items
        .lock()
        .map(|g| {
            g.iter()
                .filter(|it| !it.is_dir)
                .map(|it| it.path.clone())
                .collect()
        })
        .unwrap_or_default();

    let mut new_items = Vec::new();
    for p in shelf_paths {
        if let Some(it) = make_pc_file_item(&p) {
            new_items.push(it);
        }
    }
    if new_items.is_empty() {
        return Err(if en {
            "No files on the Shelf to send"
        } else {
            "На Полке нет файлов для отправки"
        }
        .to_string());
    }
    Ok(append_pc_items(&app, new_items))
}

#[tauri::command]
pub fn phone_remove_item(
    app: AppHandle,
    state: State<'_, PhoneBridgeState>,
    id: String,
) -> Vec<PhoneTransferItem> {
    let updated = {
        let Ok(mut guard) = state.items.lock() else {
            return Vec::new();
        };
        guard.retain(|it| it.id != id);
        guard.clone()
    };
    let _ = app.emit("island:phone-updated", &updated);
    updated
}

#[tauri::command]
pub fn phone_clear_items(
    app: AppHandle,
    state: State<'_, PhoneBridgeState>,
) -> Vec<PhoneTransferItem> {
    if let Ok(mut guard) = state.items.lock() {
        guard.clear();
    }
    let empty: Vec<PhoneTransferItem> = Vec::new();
    let _ = app.emit("island:phone-updated", &empty);
    empty
}

#[tauri::command]
pub fn phone_copy_text(text: String) -> Result<(), String> {
    write_text_to_clipboard(&text)
}

#[tauri::command]
pub async fn phone_open_receive_dir(app: AppHandle) -> Result<(), String> {
    let dir = app.state::<PhoneBridgeState>().receive_dir.clone();
    let _ = fs::create_dir_all(&dir);
    let dir_str = dir.to_string_lossy().to_string();
    let en = crate::i18n::app_is_en(&app);
    tauri::async_runtime::spawn_blocking(move || open_shell_item(&dir_str))
        .await
        .map_err(|e| {
            if en {
                format!("Failed to open folder: {e}")
            } else {
                format!("Не удалось открыть папку: {e}")
            }
        })?
}

// ── USB (ADB + scrcpy) режим во вкладке «Телефон» ──

#[derive(Debug, Clone, Serialize)]
pub struct UsbDevice {
    pub serial: String,
    pub status: String,
    pub model: String,
}

fn find_usb_tool(exe_name: &str) -> Option<PathBuf> {
    // 1. Поиск в PATH
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    // 2. WinGet packages (Genymobile.scrcpy*)
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let pkgs_dir = PathBuf::from(local_app).join("Microsoft").join("WinGet").join("Packages");
        if let Ok(entries) = fs::read_dir(&pkgs_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if name.contains("scrcpy") {
                    let sub_dir = entry.path();
                    if let Ok(sub_entries) = fs::read_dir(&sub_dir) {
                        for se in sub_entries.flatten() {
                            let c1 = se.path().join(exe_name);
                            if c1.is_file() {
                                return Some(c1);
                            }
                        }
                    }
                    let c0 = sub_dir.join(exe_name);
                    if c0.is_file() {
                        return Some(c0);
                    }
                }
            }
        }
    }

    // 3. Папки Documents\PhoneControl и Documents\scrcpy*
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let docs = PathBuf::from(profile).join("Documents");
        for folder in ["PhoneControl", "scrcpy", "Scrcpy", "QtScrcpy"] {
            let base = docs.join(folder);
            let direct = base.join(exe_name);
            if direct.is_file() {
                return Some(direct);
            }
            if let Ok(entries) = fs::read_dir(&base) {
                for entry in entries.flatten() {
                    let nested = entry.path().join(exe_name);
                    if nested.is_file() {
                        return Some(nested);
                    }
                }
            }
        }
    }

    None
}

fn hidden_cmd(program: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[tauri::command]
pub async fn phone_usb_devices() -> Result<Vec<UsbDevice>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let adb = find_usb_tool("adb.exe")
            .ok_or_else(|| "adb.exe not found (install scrcpy or add adb to PATH)".to_string())?;
        let output = hidden_cmd(&adb)
            .args(["devices", "-l"])
            .output()
            .map_err(|e| format!("Failed to run adb: {e}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut devices = Vec::new();
        for line in stdout.lines().skip(1) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if parts.len() < 2 {
                continue;
            }
            let serial = parts[0].to_string();
            let status = parts[1].to_string();
            let model = parts
                .iter()
                .find_map(|p| p.strip_prefix("model:"))
                .map(|m| m.replace('_', " "))
                .unwrap_or_else(|| serial.clone());
            devices.push(UsbDevice {
                serial,
                status,
                model,
            });
        }
        Ok(devices)
    })
    .await
    .map_err(|e| format!("USB check task failed: {e}"))?
}

#[tauri::command]
pub async fn phone_usb_wake(serial: Option<String>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let adb = find_usb_tool("adb.exe")
            .ok_or_else(|| "adb.exe not found".to_string())?;
        let mut cmd = hidden_cmd(&adb);
        if let Some(s) = serial.filter(|v| !v.trim().is_empty()) {
            cmd.args(["-s", s.trim()]);
        }
        cmd.args(["shell", "input", "keyevent", "224"]);
        let out = cmd.output().map_err(|e| format!("adb wake failed: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if err.is_empty() {
                "Failed to wake phone screen".to_string()
            } else {
                err
            });
        }
        Ok("Phone screen wake signal sent".to_string())
    })
    .await
    .map_err(|e| format!("USB wake task failed: {e}"))?
}

#[tauri::command]
pub async fn phone_usb_mirror(serial: Option<String>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let scrcpy = find_usb_tool("scrcpy.exe")
            .ok_or_else(|| "scrcpy.exe not found (install via WinGet or place in Documents\\PhoneControl)".to_string())?;
        let mut cmd = hidden_cmd(&scrcpy);
        if let Some(s) = serial.filter(|v| !v.trim().is_empty()) {
            cmd.args(["-s", s.trim()]);
        }
        cmd.arg("--stay-awake");
        cmd.spawn()
            .map_err(|e| format!("Failed to start scrcpy: {e}"))?;
        Ok("scrcpy launched".to_string())
    })
    .await
    .map_err(|e| format!("USB mirror task failed: {e}"))?
}
