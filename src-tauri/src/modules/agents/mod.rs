use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, State};

pub const AGENTS_HOOK_PORT: u16 = 17825;

/// Активный статус ИИ-агента (Antigravity или OpenCode)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentStatusItem {
    /// `"antigravity" | "opencode"`
    pub agent: String,
    pub label: String,
    /// `"thinking" | "working" | "waiting" | "done" | "error" | "idle"`
    pub state: String,
    pub detail: String,
    pub cwd: Option<String>,
    pub updated_at: u64,
}

/// Запрос к пользователю на действие от ИИ-агента («Разрешить / Запретить / Выбрать»)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentDecisionItem {
    pub id: String,
    pub agent: String,
    pub label: String,
    pub title: String,
    pub detail: String,
    /// `"approve" | "choice"`
    pub kind: String,
    pub options: Vec<String>,
    pub created_at: u64,
}

/// Запись журнала событий ИИ-агентов
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentHistoryItem {
    pub id: String,
    pub agent: String,
    pub label: String,
    pub summary: String,
    pub outcome: String,
    pub created_at: u64,
}

fn default_task_status() -> String {
    "pending".to_string()
}

/// Один пункт чеклиста задачи от ИИ-агента
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentTaskItem {
    pub text: String,
    /// `"pending" | "in_progress" | "done" | "failed" | "skipped"`
    #[serde(default = "default_task_status")]
    pub status: String,
}

/// Активный чеклист задачи от любого ИИ-агента (Antigravity, OpenCode, Claude, Codex и др.)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentTaskList {
    pub agent: String,
    pub label: String,
    pub title: String,
    pub cwd: Option<String>,
    pub items: Vec<AgentTaskItem>,
    pub updated_at: u64,
}

/// Снимок состояния модуля ИИ-агентов для фронтенда
#[derive(Debug, Clone, Serialize)]
pub struct AgentsSnapshotPayload {
    pub port: u16,
    pub active_agents: Vec<AgentStatusItem>,
    pub pending_decisions: Vec<AgentDecisionItem>,
    pub history: Vec<AgentHistoryItem>,
    pub task_lists: Vec<AgentTaskList>,
    pub opencode_plugin_installed: bool,
    pub opencode_plugin_path: String,
    pub antigravity_hook_cmd: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentDecisionReply {
    /// `"allow" | "deny" | "select" | "cancel" | "timeout"`
    pub decision: String,
    pub selected: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentToastEvent {
    pub agent: String,
    pub label: String,
    pub state: String,
    pub detail: String,
}

#[derive(Debug, Deserialize)]
struct IncomingStatusReq {
    #[serde(default)]
    agent: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Debug, Deserialize)]
struct IncomingDecisionReq {
    #[serde(default)]
    agent: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    timeout_sec: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct IncomingTasksReq {
    #[serde(default)]
    agent: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    items: Vec<AgentTaskItem>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum IncomingTodoItem {
    Text(String),
    Obj {
        text: String,
        #[serde(default)]
        done: bool,
    },
}

#[derive(Debug, Deserialize)]
struct IncomingTodoReq {
    #[serde(default)]
    mode: String,
    #[serde(default)]
    target_tab: String,
    #[serde(default)]
    widget_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    items: Vec<IncomingTodoItem>,
}

#[derive(Debug, Deserialize)]
struct IncomingWidgetReq {
    #[serde(default)]
    tab_id: String,
    #[serde(default)]
    create_tab_label: String,
    #[serde(default)]
    create_tab_icon: String,
    kind: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    span: String,
    #[serde(default)]
    rows: u8,
    #[serde(default)]
    settings: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct IncomingShortcutReq {
    #[serde(default)]
    name: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    query: String,
}

const WIDGET_GRID_COLS: usize = 2;
const WIDGET_GRID_ROWS: usize = 4;
const WIDGET_GRID_TOTAL_CELLS: usize = WIDGET_GRID_COLS * WIDGET_GRID_ROWS;

const ALL_WIDGET_KINDS: &[&str] = &[
    "player_full",
    "player_mini",
    "action_tiles",
    "shortcuts_dock",
    "weather_mini",
    "volume_mixer",
    "pc_monitor",
    "pinned_note",
    "quick_timers",
    "todo_list",
    "habit_tracker",
    "date_countdown",
    "eye_break",
    "tally_counter",
    "random_picker",
    "top_processes",
    "power_timer",
    "cleanup_tool",
    "audio_outputs",
    "gpu_status",
    "local_ports",
    "currency_rates",
    "pass_uuid_gen",
    "ambient_noise",
    "shell_macros",
    "web_bookmarks",
    "steam_hub",
];

fn default_widget_dims(kind: &str) -> Option<(usize, usize)> {
    match kind {
        "player_full" | "action_tiles" => Some((1, 3)),
        "shortcuts_dock" | "player_mini" => Some((2, 1)),
        "weather_mini"
        | "volume_mixer"
        | "pc_monitor"
        | "pinned_note"
        | "todo_list"
        | "habit_tracker"
        | "tally_counter"
        | "random_picker"
        | "top_processes"
        | "audio_outputs"
        | "local_ports"
        | "currency_rates"
        | "shell_macros"
        | "web_bookmarks"
        | "steam_hub" => Some((1, 2)),
        "quick_timers"
        | "date_countdown"
        | "eye_break"
        | "power_timer"
        | "cleanup_tool"
        | "gpu_status"
        | "pass_uuid_gen"
        | "ambient_noise" => Some((1, 1)),
        _ => None,
    }
}

fn widget_cols(w: &crate::settings::TabWidgetInstance) -> usize {
    if w.span == "full" { 2 } else { 1 }
}

fn widget_rows(w: &crate::settings::TabWidgetInstance) -> usize {
    let def = default_widget_dims(&w.kind).map(|(_, r)| r).unwrap_or(1);
    let raw = if w.rows > 0 { w.rows as usize } else { def };
    raw.clamp(1, WIDGET_GRID_ROWS)
}

/// Mirrors `src/modules/widgets/grid.ts` dense 2x4 grid simulation.
fn simulate_widget_grid(widgets: &[crate::settings::TabWidgetInstance]) -> (bool, usize) {
    let mut occupied = [[false; WIDGET_GRID_COLS]; WIDGET_GRID_ROWS];
    let mut fits = true;
    let mut used = 0usize;

    for w in widgets {
        let cols = widget_cols(w);
        let rows = widget_rows(w);
        used += cols * rows;

        let mut placed = false;
        'outer: for r in 0..=(WIDGET_GRID_ROWS - rows) {
            for c in 0..=(WIDGET_GRID_COLS - cols) {
                let mut free = true;
                'chk: for dr in 0..rows {
                    for dc in 0..cols {
                        if occupied[r + dr][c + dc] {
                            free = false;
                            break 'chk;
                        }
                    }
                }
                if free {
                    for dr in 0..rows {
                        for dc in 0..cols {
                            occupied[r + dr][c + dc] = true;
                        }
                    }
                    placed = true;
                    break 'outer;
                }
            }
        }
        if !placed {
            fits = false;
        }
    }

    (fits, used.min(WIDGET_GRID_TOTAL_CELLS))
}

fn can_fit_size(widgets: &[crate::settings::TabWidgetInstance], span: &str, rows: u8) -> bool {
    let mut trial = widgets.to_vec();
    trial.push(crate::settings::TabWidgetInstance {
        id: "__probe__".to_string(),
        kind: "quick_timers".to_string(),
        span: span.to_string(),
        rows,
        title: String::new(),
        settings: serde_json::json!({}),
    });
    simulate_widget_grid(&trial).0
}

fn build_tab_layout_json(
    id: &str,
    label: &str,
    is_custom: bool,
    widgets: &[crate::settings::TabWidgetInstance],
) -> serde_json::Value {
    let (fits, used_cells) = simulate_widget_grid(widgets);
    let free_cells = WIDGET_GRID_TOTAL_CELLS.saturating_sub(used_cells);
    let widget_list: Vec<serde_json::Value> = widgets
        .iter()
        .map(|w| {
            serde_json::json!({
                "id": w.id,
                "kind": w.kind,
                "title": w.title,
                "span": w.span,
                "rows": widget_rows(w),
            })
        })
        .collect();
    serde_json::json!({
        "id": id,
        "label": label,
        "is_custom": is_custom,
        "used_cells": used_cells,
        "free_cells": free_cells,
        "has_space": fits && free_cells > 0,
        "can_fit_1x1": can_fit_size(widgets, "half", 1),
        "can_fit_1x2": can_fit_size(widgets, "half", 2),
        "can_fit_2x1": can_fit_size(widgets, "full", 1),
        "widgets": widget_list,
    })
}

struct AgentsInner {
    port: u16,
    agents: HashMap<String, AgentStatusItem>,
    tasks: HashMap<String, AgentTaskList>,
    pending: Vec<AgentDecisionItem>,
    waiters: HashMap<String, mpsc::Sender<AgentDecisionReply>>,
    history: Vec<AgentHistoryItem>,
}

impl Default for AgentsInner {
    fn default() -> Self {
        Self {
            port: AGENTS_HOOK_PORT,
            agents: HashMap::new(),
            tasks: HashMap::new(),
            pending: Vec::new(),
            waiters: HashMap::new(),
            history: Vec::new(),
        }
    }
}

#[derive(Default)]
pub struct AgentsBridgeState {
    inner: Arc<Mutex<AgentsInner>>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Нормализует имя любого ИИ-агента (Antigravity, OpenCode, Claude, Codex и др.)
fn normalize_agent_id(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    let lower = trimmed.to_lowercase();
    if lower.is_empty() || lower.contains("antigravity") || lower == "antiv" || lower == "agy" {
        return ("antigravity".to_string(), "Antigravity".to_string());
    }
    if lower.contains("opencode") || lower.contains("open-code") || lower == "oc" {
        return ("opencode".to_string(), "OpenCode".to_string());
    }
    if lower.contains("claude") {
        return ("claude".to_string(), "Claude".to_string());
    }
    if lower.contains("codex") {
        return ("codex".to_string(), "Codex".to_string());
    }
    let clean_id: String = lower
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(24)
        .collect();
    if clean_id.is_empty() {
        return ("antigravity".to_string(), "Antigravity".to_string());
    }
    let mut chars = trimmed.chars();
    let label = match chars.next() {
        Some(f) => format!("{}{}", f.to_uppercase(), chars.as_str()),
        None => clean_id.clone(),
    };
    (clean_id, label)
}

fn normalize_task_status(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "done" | "completed" | "complete" | "checked" | "ok" | "x" => "done".to_string(),
        "in_progress" | "active" | "working" | "running" | "doing" => "in_progress".to_string(),
        "failed" | "error" => "failed".to_string(),
        "skipped" | "cancel" | "cancelled" => "skipped".to_string(),
        _ => "pending".to_string(),
    }
}

fn normalize_state(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "thinking" | "planning" => "thinking".to_string(),
        "working" | "running" | "busy" | "tool" | "editing" => "working".to_string(),
        "waiting" | "approval" | "permission" | "input" => "waiting".to_string(),
        "done" | "finished" | "completed" | "success" => "done".to_string(),
        "error" | "failed" => "error".to_string(),
        _ => "idle".to_string(),
    }
}

fn opencode_plugin_path() -> PathBuf {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join(".config")
        .join("opencode")
        .join("plugins")
        .join("win-island.js")
}

/// PowerShell 5.1 по умолчанию шлёт строки в Latin-1 (превращая кириллицу в ????),
/// поэтому в команде явно кодируем JSON в UTF-8 байты.
fn build_antigravity_hook_snippet(port: u16) -> String {
    let detail = crate::i18n::pick("Выполняет задачу", "Working on task");
    format!(
        r#"$b = [System.Text.Encoding]::UTF8.GetBytes('{{"agent":"antigravity","state":"working","detail":"{detail}"}}'); Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:{port}/hook/status" -ContentType "application/json; charset=utf-8" -Body $b"#
    )
}

/// Декодирует тело запроса как UTF-8 с запасным разбором CP1251 (если клиент отправил кириллицу в Win-1251)
fn decode_body_utf8_or_cp1251(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        let ch = match b {
            0x00..=0x7F => b as char,
            0xA8 => 'Ё',
            0xB8 => 'ё',
            0xC0..=0xDF => char::from_u32(0x0410 + (b - 0xC0) as u32).unwrap_or('?'),
            0xE0..=0xFF => char::from_u32(0x0430 + (b - 0xE0) as u32).unwrap_or('?'),
            _ => ' ',
        };
        out.push(ch);
    }
    out
}

fn build_opencode_plugin_source(port: u16) -> String {
    let en = crate::i18n::runtime_is_en();
    let d_done_status = if en { "Task completed" } else { "Задача завершена" };
    let d_working = if en { "Working on task" } else { "Работает над задачей" };
    let d_idle = if en { "Ready, waiting for next prompt" } else { "Готово, ждёт следующего запроса" };
    let d_err = if en { "Session error" } else { "Ошибка сессии" };
    let d_tool = if en { "tool" } else { "инструмент" };
    let d_running = if en { "Running: " } else { "Выполняет: " };
    format!(
        r#"// Win Island — локальный хук-плагин для OpenCode (Этап 18)
// Автоматически отправляет статусы работы и запросы подтверждения на остров Win Island.
const BASE = "http://127.0.0.1:{port}";

async function postJson(path, body, timeoutMs = 4000) {{
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), timeoutMs);
  try {{
    const res = await fetch(BASE + path, {{
      method: "POST",
      headers: {{ "Content-Type": "application/json" }},
      body: JSON.stringify(body),
      signal: ctrl.signal,
    }});
    if (!res.ok) return null;
    return await res.json();
  }} catch (_) {{
    return null;
  }} finally {{
    clearTimeout(timer);
  }}
}}

export const WinIslandPlugin = async ({{ directory }}) => {{
  return {{
    event: async ({{ event }}) => {{
      const type = event?.type || "";
      if (type === "session.status") {{
        const st = event?.properties?.status?.type || "working";
        await postJson("/hook/status", {{
          agent: "opencode",
          state: st === "idle" ? "done" : "working",
          detail: st === "idle" ? "{d_done_status}" : "{d_working}",
          cwd: directory,
        }});
      }} else if (type === "session.idle") {{
        await postJson("/hook/status", {{
          agent: "opencode",
          state: "done",
          detail: "{d_idle}",
          cwd: directory,
        }});
      }} else if (type === "session.error") {{
        await postJson("/hook/status", {{
          agent: "opencode",
          state: "error",
          detail: String(event?.properties?.error || "{d_err}"),
          cwd: directory,
        }});
      }}
    }},
    "tool.execute.before": async (input) => {{
      const toolName = input?.tool || "{d_tool}";
      await postJson("/hook/status", {{
        agent: "opencode",
        state: "working",
        detail: "{d_running}" + toolName,
        cwd: directory,
      }});
    }},
  }};
}};
"#
    )
}

fn build_snapshot(inner: &AgentsInner) -> AgentsSnapshotPayload {
    let now = now_secs();
    // Скрываем старые статусы «done/idle» старше 20 минут из активного списка
    let mut active_agents: Vec<AgentStatusItem> = inner
        .agents
        .values()
        .filter(|a| {
            let age = now.saturating_sub(a.updated_at);
            if matches!(a.state.as_str(), "working" | "thinking" | "waiting") {
                age < 1800
            } else {
                age < 600
            }
        })
        .cloned()
        .collect();
    active_agents.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let mut task_lists: Vec<AgentTaskList> = inner
        .tasks
        .values()
        .filter(|t| !t.items.is_empty() && now.saturating_sub(t.updated_at) < 21_600)
        .cloned()
        .collect();
    task_lists.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let plugin_path = opencode_plugin_path();
    AgentsSnapshotPayload {
        port: inner.port,
        active_agents,
        pending_decisions: inner.pending.clone(),
        history: inner.history.clone(),
        task_lists,
        opencode_plugin_installed: plugin_path.exists(),
        opencode_plugin_path: plugin_path.to_string_lossy().to_string(),
        antigravity_hook_cmd: build_antigravity_hook_snippet(inner.port),
    }
}

fn emit_agents_snapshot(app: &AppHandle, inner_arc: &Arc<Mutex<AgentsInner>>) {
    if let Ok(guard) = inner_arc.lock() {
        let snap = build_snapshot(&guard);
        let _ = app.emit("island:agents-updated", &snap);
    }
}

/// Запускает локальный loopback-сервер хуков (127.0.0.1:17825).
/// В простое заблокирован на accept() -> 0% CPU.
pub fn start_agents_hook_server(app: AppHandle) {
    let inner_arc = {
        let state = app.state::<AgentsBridgeState>();
        Arc::clone(&state.inner)
    };

    thread::spawn(move || {
        let listener = match TcpListener::bind(("127.0.0.1", AGENTS_HOOK_PORT))
            .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        {
            Ok(l) => l,
            Err(err) => {
                eprintln!("Failed to bind AI agents hook server: {err}");
                return;
            }
        };

        if let Ok(addr) = listener.local_addr() {
            if let Ok(mut guard) = inner_arc.lock() {
                guard.port = addr.port();
            }
        }

        for stream_res in listener.incoming() {
            let Ok(stream) = stream_res else {
                continue;
            };
            let app_c = app.clone();
            let inner_c = Arc::clone(&inner_arc);
            thread::spawn(move || {
                handle_hook_connection(stream, &app_c, &inner_c);
            });
        }
    });
}

fn handle_hook_connection(
    mut stream: TcpStream,
    app: &AppHandle,
    inner_arc: &Arc<Mutex<AgentsInner>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    let mut header_bytes = Vec::with_capacity(512);
    let mut b = [0u8; 1];
    while header_bytes.len() < 8192 {
        match reader.read(&mut b) {
            Ok(0) => return,
            Ok(_) => {
                header_bytes.push(b[0]);
                if header_bytes.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => return,
        }
    }

    let header_str = String::from_utf8_lossy(&header_bytes);
    let mut lines = header_str.lines();
    let Some(req_line) = lines.next() else {
        return;
    };
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts
        .next()
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/");

    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }

    if method == "GET" && (path == "/hook/health" || path == "/") {
        let port = inner_arc
            .lock()
            .map(|g| g.port)
            .unwrap_or(AGENTS_HOOK_PORT);
        let body = format!(
            r#"{{"ok":true,"app":"win-island","port":{port},"endpoints":["/hook/status","/hook/tasks","/hook/decision","/hook/todo","/hook/layout","/hook/widgets","/hook/shortcuts"]}}"#
        );
        write_json(&mut stream, "200 OK", &body);
        return;
    }

    if method == "GET" && path == "/hook/layout" {
        let cfg_state = app.state::<Mutex<crate::settings::AppConfig>>();
        let Ok(guard) = cfg_state.lock() else {
            write_json(
                &mut stream,
                "500 Internal Server Error",
                r#"{"ok":false,"error":"config lock failed"}"#,
            );
            return;
        };
        let mut tabs = Vec::with_capacity(1 + guard.tabs.custom_tabs.len());
        tabs.push(build_tab_layout_json(
            "home",
            "Home",
            false,
            &guard.tabs.home_widgets,
        ));
        for ct in &guard.tabs.custom_tabs {
            tabs.push(build_tab_layout_json(
                &ct.id,
                &ct.label,
                true,
                &ct.widgets,
            ));
        }
        let supported_kinds: Vec<serde_json::Value> = ALL_WIDGET_KINDS
            .iter()
            .filter_map(|k| {
                default_widget_dims(k).map(|(c, r)| {
                    serde_json::json!({
                        "kind": k,
                        "default_span": if c == 2 { "full" } else { "half" },
                        "default_rows": r,
                    })
                })
            })
            .collect();
        let payload = serde_json::json!({
            "ok": true,
            "grid": {
                "cols": WIDGET_GRID_COLS,
                "rows": WIDGET_GRID_ROWS,
                "total_cells": WIDGET_GRID_TOTAL_CELLS,
            },
            "rules": {
                "safe_additive_only": true,
                "must_check_layout_first": true,
                "do_not_edit_config_json_directly": true,
            },
            "supported_kinds": supported_kinds,
            "tabs": tabs,
        });
        let body = serde_json::to_string(&payload).unwrap_or_else(|_| r#"{"ok":false}"#.to_string());
        write_json(&mut stream, "200 OK", &body);
        return;
    }

    if method == "GET" && path == "/hook/todo" {
        let cfg_state = app.state::<Mutex<crate::settings::AppConfig>>();
        let Ok(guard) = cfg_state.lock() else {
            write_json(
                &mut stream,
                "500 Internal Server Error",
                r#"{"ok":false,"error":"config lock failed"}"#,
            );
            return;
        };
        let mut lists = Vec::new();
        for w in &guard.tabs.home_widgets {
            if w.kind == "todo_list" {
                let items = w
                    .settings
                    .get("items")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!([]));
                lists.push(serde_json::json!({
                    "tab_id": "home",
                    "tab_label": "Home",
                    "widget_id": w.id,
                    "title": w.title,
                    "items": items,
                }));
            }
        }
        for ct in &guard.tabs.custom_tabs {
            for w in &ct.widgets {
                if w.kind == "todo_list" {
                    let items = w
                        .settings
                        .get("items")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!([]));
                    lists.push(serde_json::json!({
                        "tab_id": ct.id,
                        "tab_label": ct.label,
                        "widget_id": w.id,
                        "title": w.title,
                        "items": items,
                    }));
                }
            }
        }
        let payload = serde_json::json!({
            "ok": true,
            "protocol": "win-island-todo/v1",
            "lists": lists,
        });
        let body = serde_json::to_string(&payload).unwrap_or_else(|_| r#"{"ok":false}"#.to_string());
        write_json(&mut stream, "200 OK", &body);
        return;
    }

    if method == "GET" && path == "/hook/shortcuts" {
        let cfg_state = app.state::<Mutex<crate::settings::AppConfig>>();
        let Ok(guard) = cfg_state.lock() else {
            write_json(
                &mut stream,
                "500 Internal Server Error",
                r#"{"ok":false,"error":"config lock failed"}"#,
            );
            return;
        };
        let shortcuts: Vec<serde_json::Value> = guard
            .shortcuts
            .iter()
            .map(|s| {
                serde_json::json!({
                    "id": s.id,
                    "name": s.name,
                    "path": s.path,
                })
            })
            .collect();
        let payload = serde_json::json!({
            "ok": true,
            "shortcuts": shortcuts,
        });
        let body = serde_json::to_string(&payload).unwrap_or_else(|_| r#"{"ok":false}"#.to_string());
        write_json(&mut stream, "200 OK", &body);
        return;
    }

    if method == "GET" && path == "/hook/tasks" {
        let list: Vec<AgentTaskList> = inner_arc
            .lock()
            .map(|g| g.tasks.values().cloned().collect())
            .unwrap_or_default();
        let body = serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string());
        write_json(&mut stream, "200 OK", &body);
        return;
    }

    if method == "DELETE" && path == "/hook/tasks" {
        if let Ok(mut guard) = inner_arc.lock() {
            guard.tasks.clear();
        }
        emit_agents_snapshot(app, inner_arc);
        write_json(&mut stream, "200 OK", r#"{"ok":true}"#);
        return;
    }

    if method != "POST" || content_length > 65_536 {
        write_json(&mut stream, "400 Bad Request", r#"{"ok":false}"#);
        return;
    }

    let mut body_buf = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body_buf).is_err() {
        return;
    }

    let body_text = decode_body_utf8_or_cp1251(&body_buf);

    match path {
        "/hook/status" => {
            let Ok(req) = serde_json::from_str::<IncomingStatusReq>(&body_text) else {
                write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"invalid json"}"#,
                );
                return;
            };
            let (agent, label) = normalize_agent_id(&req.agent);
            let state = normalize_state(&req.state);
            let detail = if !req.detail.trim().is_empty() {
                req.detail.trim().to_string()
            } else if !req.message.trim().is_empty() {
                req.message.trim().to_string()
            } else if !req.title.trim().is_empty() {
                req.title.trim().to_string()
            } else {
                let en = crate::i18n::app_is_en(app);
                match state.as_str() {
                    "thinking" => if en { "Analyzing task…" } else { "Анализирует задачу…" },
                    "working" => if en { "Performing actions…" } else { "Выполняет действия…" },
                    "waiting" => if en { "Waiting for approval" } else { "Ждёт подтверждения" },
                    "done" => if en { "Task completed" } else { "Задача завершена" },
                    "error" => if en { "Execution error" } else { "Ошибка выполнения" },
                    _ => if en { "Idle" } else { "В ожидании" },
                }
                .to_string()
            };

            let item = AgentStatusItem {
                agent: agent.clone(),
                label: label.clone(),
                state: state.clone(),
                detail: detail.clone(),
                cwd: req.cwd,
                updated_at: now_secs(),
            };

            if let Ok(mut guard) = inner_arc.lock() {
                guard.agents.insert(agent.clone(), item);
                if matches!(state.as_str(), "done" | "error") {
                    guard.history.insert(
                        0,
                        AgentHistoryItem {
                            id: format!("hist_{}", now_millis()),
                            agent: agent.clone(),
                            label: label.clone(),
                            summary: detail.clone(),
                            outcome: state.clone(),
                            created_at: now_secs(),
                        },
                    );
                    if guard.history.len() > 25 {
                        guard.history.truncate(25);
                    }
                }
            }

            emit_agents_snapshot(app, inner_arc);

            if matches!(state.as_str(), "done" | "error") {
                let _ = app.emit(
                    "island:agent-toast",
                    AgentToastEvent {
                        agent,
                        label,
                        state,
                        detail,
                    },
                );
            }

            write_json(&mut stream, "200 OK", r#"{"ok":true}"#);
        }
        "/hook/tasks" => {
            let Ok(req) = serde_json::from_str::<IncomingTasksReq>(&body_text) else {
                write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"invalid json"}"#,
                );
                return;
            };
            let (agent, label) = normalize_agent_id(&req.agent);
            let normalized_items: Vec<AgentTaskItem> = req
                .items
                .into_iter()
                .filter(|it| !it.text.trim().is_empty())
                .take(30)
                .map(|it| AgentTaskItem {
                    text: it.text.trim().to_string(),
                    status: normalize_task_status(&it.status),
                })
                .collect();

            let done = normalized_items.iter().filter(|i| i.status == "done").count();
            let total = normalized_items.len();

            if let Ok(mut guard) = inner_arc.lock() {
                if total == 0 {
                    guard.tasks.remove(&agent);
                } else {
                    let title = if req.title.trim().is_empty() {
                        format!("{label} Checklist")
                    } else {
                        req.title.trim().to_string()
                    };
                    let cwd = req.cwd.filter(|s| !s.trim().is_empty());
                    guard.tasks.insert(
                        agent.clone(),
                        AgentTaskList {
                            agent: agent.clone(),
                            label: label.clone(),
                            title: title.clone(),
                            cwd: cwd.clone(),
                            items: normalized_items,
                            updated_at: now_secs(),
                        },
                    );
                    let st = if done == total {
                        "done"
                    } else {
                        "working"
                    };
                    guard.agents.insert(
                        agent.clone(),
                        AgentStatusItem {
                            agent,
                            label,
                            state: st.to_string(),
                            detail: format!("{title} ({done}/{total})"),
                            cwd,
                            updated_at: now_secs(),
                        },
                    );
                }
            }

            emit_agents_snapshot(app, inner_arc);
            let resp = format!(r#"{{"ok":true,"done":{done},"total":{total}}}"#);
            write_json(&mut stream, "200 OK", &resp);
        }
        "/hook/tasks/clear" => {
            let target_agent = serde_json::from_str::<serde_json::Value>(&body_text)
                .ok()
                .and_then(|v| v.get("agent").and_then(|a| a.as_str()).map(str::to_string));
            if let Ok(mut guard) = inner_arc.lock() {
                if let Some(raw) = target_agent.filter(|s| !s.trim().is_empty()) {
                    let (id, _) = normalize_agent_id(&raw);
                    guard.tasks.remove(&id);
                } else {
                    guard.tasks.clear();
                }
            }
            emit_agents_snapshot(app, inner_arc);
            write_json(&mut stream, "200 OK", r#"{"ok":true}"#);
        }
        "/hook/decision" => {
            let Ok(req) = serde_json::from_str::<IncomingDecisionReq>(&body_text) else {
                write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"invalid json"}"#,
                );
                return;
            };
            let (agent, label) = normalize_agent_id(&req.agent);
            let kind = if req.kind.eq_ignore_ascii_case("choice") && !req.options.is_empty() {
                "choice".to_string()
            } else {
                "approve".to_string()
            };
            let title = if req.title.trim().is_empty() {
                let en = crate::i18n::app_is_en(app);
                if kind == "choice" {
                    if en {
                        format!("{label}: choose an option")
                    } else {
                        format!("{label}: выберите вариант")
                    }
                } else if en {
                    format!("{label} requests permission")
                } else {
                    format!("{label} запрашивает разрешение")
                }
            } else {
                req.title.trim().to_string()
            };
            let detail = req.detail.trim().to_string();
            let timeout = Duration::from_secs(req.timeout_sec.unwrap_or(120).clamp(5, 300));
            let id = format!("dec_{}", now_millis());

            let decision_item = AgentDecisionItem {
                id: id.clone(),
                agent: agent.clone(),
                label: label.clone(),
                title: title.clone(),
                detail: detail.clone(),
                kind,
                options: req.options.into_iter().take(4).collect(),
                created_at: now_secs(),
            };

            let (tx, rx) = mpsc::channel::<AgentDecisionReply>();
            if let Ok(mut guard) = inner_arc.lock() {
                guard.pending.insert(0, decision_item.clone());
                guard.waiters.insert(id.clone(), tx);
                guard.agents.insert(
                    agent.clone(),
                    AgentStatusItem {
                        agent: agent.clone(),
                        label: label.clone(),
                        state: "waiting".to_string(),
                        detail: title.clone(),
                        cwd: None,
                        updated_at: now_secs(),
                    },
                );
            }

            emit_agents_snapshot(app, inner_arc);
            let _ = app.emit("island:agent-decision", &decision_item);

            // Блокирующее ожидание клика пользователя на острове (0% CPU)
            let reply = match rx.recv_timeout(timeout) {
                Ok(r) => r,
                Err(_) => {
                    if let Ok(mut guard) = inner_arc.lock() {
                        guard.pending.retain(|p| p.id != id);
                        guard.waiters.remove(&id);
                    }
                    emit_agents_snapshot(app, inner_arc);
                    AgentDecisionReply {
                        decision: "timeout".to_string(),
                        selected: None,
                    }
                }
            };

            let body = serde_json::to_string(&reply).unwrap_or_else(|_| r#"{"decision":"timeout"}"#.to_string());
            write_json(&mut stream, "200 OK", &body);
        }
        "/hook/todo" => {
            let Ok(req) = serde_json::from_str::<IncomingTodoReq>(&body_text) else {
                write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"invalid json"}"#,
                );
                return;
            };
            let mode = if req.mode.trim().eq_ignore_ascii_case("replace") {
                "replace"
            } else {
                "append"
            };
            let stamp = now_millis();
            let new_items: Vec<serde_json::Value> = req
                .items
                .into_iter()
                .take(60)
                .enumerate()
                .filter_map(|(idx, entry)| {
                    let (text, done) = match entry {
                        IncomingTodoItem::Text(t) => (t, false),
                        IncomingTodoItem::Obj { text, done } => (text, done),
                    };
                    let clean = text.trim().to_string();
                    if clean.is_empty() {
                        return None;
                    }
                    Some(serde_json::json!({
                        "id": format!("td-{stamp}-{idx}"),
                        "text": clean,
                        "done": done,
                    }))
                })
                .collect();
            let added = new_items.len();

            let cfg_state = app.state::<Mutex<crate::settings::AppConfig>>();
            let result = {
                let Ok(mut guard) = cfg_state.lock() else {
                    write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        r#"{"ok":false,"error":"config lock failed"}"#,
                    );
                    return;
                };

                // Resolve target (is_custom_idx: None => home_widgets, Some(ci) => custom_tabs[ci].widgets)
                let mut found: Option<(Option<usize>, usize)> = None;
                let want_wid = req.widget_id.trim();
                let want_tab = req.target_tab.trim();

                if !want_wid.is_empty() {
                    if let Some(wi) = guard
                        .tabs
                        .home_widgets
                        .iter()
                        .position(|w| w.id == want_wid && w.kind == "todo_list")
                    {
                        found = Some((None, wi));
                    } else {
                        for (ci, ct) in guard.tabs.custom_tabs.iter().enumerate() {
                            if let Some(wi) = ct
                                .widgets
                                .iter()
                                .position(|w| w.id == want_wid && w.kind == "todo_list")
                            {
                                found = Some((Some(ci), wi));
                                break;
                            }
                        }
                    }
                } else if !want_tab.is_empty() {
                    if want_tab.eq_ignore_ascii_case("home") {
                        if let Some(wi) = guard
                            .tabs
                            .home_widgets
                            .iter()
                            .position(|w| w.kind == "todo_list")
                        {
                            found = Some((None, wi));
                        }
                    } else {
                        for (ci, ct) in guard.tabs.custom_tabs.iter().enumerate() {
                            if ct.id == want_tab || ct.label.eq_ignore_ascii_case(want_tab) {
                                if let Some(wi) =
                                    ct.widgets.iter().position(|w| w.kind == "todo_list")
                                {
                                    found = Some((Some(ci), wi));
                                    break;
                                }
                            }
                        }
                    }
                } else {
                    for (ci, ct) in guard.tabs.custom_tabs.iter().enumerate() {
                        if let Some(wi) = ct.widgets.iter().position(|w| w.kind == "todo_list") {
                            found = Some((Some(ci), wi));
                            break;
                        }
                    }
                    if found.is_none() {
                        if let Some(wi) = guard
                            .tabs
                            .home_widgets
                            .iter()
                            .position(|w| w.kind == "todo_list")
                        {
                            found = Some((None, wi));
                        }
                    }
                }

                let Some((tab_ref, wi)) = found else {
                    write_json(
                        &mut stream,
                        "404 Not Found",
                        r#"{"ok":false,"error":"no matching todo_list widget found; check GET /hook/layout or add one via POST /hook/widgets"}"#,
                    );
                    return;
                };

                let (tab_id, widget) = match tab_ref {
                    None => ("home".to_string(), &mut guard.tabs.home_widgets[wi]),
                    Some(ci) => (
                        guard.tabs.custom_tabs[ci].id.clone(),
                        &mut guard.tabs.custom_tabs[ci].widgets[wi],
                    ),
                };

                if !widget.settings.is_object() {
                    widget.settings = serde_json::json!({});
                }
                let mut merged = if mode == "replace" {
                    Vec::new()
                } else {
                    widget
                        .settings
                        .get("items")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default()
                };
                merged.extend(new_items);
                let total = merged.len();
                if let Some(obj) = widget.settings.as_object_mut() {
                    obj.insert("items".to_string(), serde_json::Value::Array(merged));
                }
                if let Some(t) = req.title.filter(|s| !s.trim().is_empty()) {
                    widget.title = t.trim().to_string();
                }
                let widget_id = widget.id.clone();

                if let Err(err) = crate::settings::save_config(&guard) {
                    write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        &serde_json::json!({"ok": false, "error": err}).to_string(),
                    );
                    return;
                }
                let snapshot = guard.clone();
                (snapshot, tab_id, widget_id, total)
            };

            let (snapshot, tab_id, widget_id, total) = result;
            let _ = app.emit("island:config-updated", &snapshot);
            let resp = serde_json::json!({
                "ok": true,
                "protocol": "win-island-todo/v1",
                "tab_id": tab_id,
                "widget_id": widget_id,
                "mode": mode,
                "added": added,
                "total": total,
            });
            write_json(&mut stream, "200 OK", &resp.to_string());
        }
        "/hook/widgets" => {
            let Ok(req) = serde_json::from_str::<IncomingWidgetReq>(&body_text) else {
                write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"invalid json"}"#,
                );
                return;
            };
            let kind = req.kind.trim().to_string();
            let Some((def_cols, def_rows)) = default_widget_dims(&kind) else {
                write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"unsupported widget kind; check GET /hook/layout supported_kinds"}"#,
                );
                return;
            };
            let span = match req.span.trim() {
                "full" => "full".to_string(),
                "half" => "half".to_string(),
                _ => {
                    if def_cols == 2 {
                        "full".to_string()
                    } else {
                        "half".to_string()
                    }
                }
            };
            let rows = if req.rows > 0 {
                req.rows.clamp(1, WIDGET_GRID_ROWS as u8)
            } else {
                def_rows as u8
            };
            let settings = match req.settings {
                Some(v) if v.is_object() => v,
                _ => serde_json::json!({}),
            };
            let candidate = crate::settings::TabWidgetInstance {
                id: format!("wg-ai-{}", now_millis()),
                kind: kind.clone(),
                span,
                rows,
                title: req.title.trim().to_string(),
                settings,
            };

            let cfg_state = app.state::<Mutex<crate::settings::AppConfig>>();
            let result = {
                let Ok(mut guard) = cfg_state.lock() else {
                    write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        r#"{"ok":false,"error":"config lock failed"}"#,
                    );
                    return;
                };

                let want_tab = req.tab_id.trim();
                let want_create = req.create_tab_label.trim();
                let target_tab_ref: Option<Option<usize>> = if !want_tab.is_empty() {
                    if want_tab.eq_ignore_ascii_case("home") {
                        Some(None)
                    } else {
                        guard
                            .tabs
                            .custom_tabs
                            .iter()
                            .position(|ct| {
                                ct.id == want_tab || ct.label.eq_ignore_ascii_case(want_tab)
                            })
                            .map(Some)
                    }
                } else if !want_create.is_empty() {
                    guard
                        .tabs
                        .custom_tabs
                        .iter()
                        .position(|ct| ct.label.eq_ignore_ascii_case(want_create))
                        .map(Some)
                } else {
                    Some(None)
                };

                let tab_ref = match target_tab_ref {
                    Some(r) => r,
                    None if !want_create.is_empty() => {
                        let new_id = format!("tab-ai-{}", now_millis());
                        let icon = if req.create_tab_icon.trim().is_empty() {
                            "sparkles".to_string()
                        } else {
                            req.create_tab_icon.trim().to_string()
                        };
                        guard.tabs.custom_tabs.push(crate::settings::CustomTabConfig {
                            id: new_id.clone(),
                            label: want_create.to_string(),
                            icon,
                            widgets: Vec::new(),
                        });
                        if !guard.tabs.order.iter().any(|x| x == &new_id) {
                            guard.tabs.order.push(new_id);
                        }
                        Some(guard.tabs.custom_tabs.len() - 1)
                    }
                    None => {
                        write_json(
                            &mut stream,
                            "404 Not Found",
                            r#"{"ok":false,"error":"target tab not found; check GET /hook/layout or pass create_tab_label"}"#,
                        );
                        return;
                    }
                };

                let (tab_id, widgets) = match tab_ref {
                    None => ("home".to_string(), &mut guard.tabs.home_widgets),
                    Some(ci) => (
                        guard.tabs.custom_tabs[ci].id.clone(),
                        &mut guard.tabs.custom_tabs[ci].widgets,
                    ),
                };

                let mut trial = widgets.clone();
                trial.push(candidate.clone());
                let (fits, used_cells) = simulate_widget_grid(&trial);
                if !fits {
                    write_json(
                        &mut stream,
                        "409 Conflict",
                        r#"{"ok":false,"error":"grid is full on target tab; check GET /hook/layout or pass create_tab_label"}"#,
                    );
                    return;
                }

                let widget_id = candidate.id.clone();
                widgets.push(candidate);

                if let Err(err) = crate::settings::save_config(&guard) {
                    write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        &serde_json::json!({"ok": false, "error": err}).to_string(),
                    );
                    return;
                }
                let snapshot = guard.clone();
                let free_cells = WIDGET_GRID_TOTAL_CELLS.saturating_sub(used_cells);
                (snapshot, tab_id, widget_id, used_cells, free_cells)
            };

            let (snapshot, tab_id, widget_id, used_cells, free_cells) = result;
            let _ = app.emit("island:config-updated", &snapshot);
            let resp = serde_json::json!({
                "ok": true,
                "tab_id": tab_id,
                "widget_id": widget_id,
                "kind": kind,
                "used_cells": used_cells,
                "free_cells": free_cells,
            });
            write_json(&mut stream, "200 OK", &resp.to_string());
        }
        "/hook/shortcuts" => {
            let Ok(req) = serde_json::from_str::<IncomingShortcutReq>(&body_text) else {
                write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"invalid json"}"#,
                );
                return;
            };
            let mut resolved_path = req.path.trim().trim_matches('"').to_string();
            let mut resolved_name = req.name.trim().to_string();

            if resolved_path.is_empty() {
                let q = req.query.trim();
                if q.is_empty() {
                    write_json(
                        &mut stream,
                        "400 Bad Request",
                        r#"{"ok":false,"error":"provide either path or query"}"#,
                    );
                    return;
                }
                let hits = crate::modules::command::search::search_apps_and_files(app, q);
                let picked = hits
                    .iter()
                    .find(|h| h.kind == "app")
                    .or_else(|| hits.first());
                let Some(hit) = picked else {
                    write_json(
                        &mut stream,
                        "404 Not Found",
                        r#"{"ok":false,"error":"no matching Windows app found for query"}"#,
                    );
                    return;
                };
                resolved_path = hit.path.clone();
                if resolved_name.is_empty() {
                    resolved_name = hit.name.clone();
                }
            }

            match crate::modules::launcher::add_shortcut_from_hook(app, resolved_name, resolved_path)
            {
                Ok((added, sc)) => {
                    let resp = serde_json::json!({
                        "ok": true,
                        "added": added,
                        "shortcut": {
                            "id": sc.id,
                            "name": sc.name,
                            "path": sc.path,
                        },
                    });
                    write_json(&mut stream, "200 OK", &resp.to_string());
                }
                Err(err) => {
                    let resp = serde_json::json!({ "ok": false, "error": err });
                    write_json(&mut stream, "400 Bad Request", &resp.to_string());
                }
            }
        }
        _ => {
            write_json(&mut stream, "404 Not Found", r#"{"ok":false}"#);
        }
    }
}

fn write_json(stream: &mut TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

#[tauri::command]
pub fn get_agents_state(state: State<'_, AgentsBridgeState>) -> AgentsSnapshotPayload {
    state
        .inner
        .lock()
        .map(|g| build_snapshot(&g))
        .unwrap_or_else(|_| build_snapshot(&AgentsInner::default()))
}

#[tauri::command]
pub fn resolve_agent_decision(
    app: AppHandle,
    state: State<'_, AgentsBridgeState>,
    id: String,
    decision: String,
    selected: Option<String>,
) -> AgentsSnapshotPayload {
    let snap = {
        let Ok(mut guard) = state.inner.lock() else {
            return build_snapshot(&AgentsInner::default());
        };
        let removed = guard
            .pending
            .iter()
            .position(|p| p.id == id)
            .map(|idx| guard.pending.remove(idx));

        if let Some(tx) = guard.waiters.remove(&id) {
            let _ = tx.send(AgentDecisionReply {
                decision: decision.clone(),
                selected: selected.clone(),
            });
        }

        if let Some(item) = removed {
            let en = crate::i18n::app_is_en(&app);
            let outcome_label = match decision.as_str() {
                "allow" => if en { "Allowed" } else { "Разрешено" }.to_string(),
                "deny" => if en { "Denied" } else { "Запрещено" }.to_string(),
                "select" => {
                    let sel = selected.clone().unwrap_or_default();
                    if en {
                        format!("Selected: {sel}")
                    } else {
                        format!("Выбрано: {sel}")
                    }
                }
                _ => if en { "Cancelled" } else { "Отменено" }.to_string(),
            };
            guard.history.insert(
                0,
                AgentHistoryItem {
                    id: format!("hist_{}", now_millis()),
                    agent: item.agent.clone(),
                    label: item.label.clone(),
                    summary: if item.detail.is_empty() {
                        item.title.clone()
                    } else {
                        format!("{} — {}", item.title, item.detail)
                    },
                    outcome: outcome_label.clone(),
                    created_at: now_secs(),
                },
            );
            if guard.history.len() > 25 {
                guard.history.truncate(25);
            }
            guard.agents.insert(
                item.agent.clone(),
                AgentStatusItem {
                    agent: item.agent,
                    label: item.label,
                    state: if decision == "deny" {
                        "idle".to_string()
                    } else {
                        "working".to_string()
                    },
                    detail: outcome_label,
                    cwd: None,
                    updated_at: now_secs(),
                },
            );
        }

        build_snapshot(&guard)
    };

    let _ = app.emit("island:agents-updated", &snap);
    snap
}

#[tauri::command]
pub fn install_opencode_plugin(
    app: AppHandle,
    state: State<'_, AgentsBridgeState>,
) -> Result<AgentsSnapshotPayload, String> {
    let port = state
        .inner
        .lock()
        .map(|g| g.port)
        .unwrap_or(AGENTS_HOOK_PORT);
    let en = crate::i18n::app_is_en(&app);
    let path = opencode_plugin_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            if en {
                format!("Failed to create plugin directory: {e}")
            } else {
                format!("Не удалось создать папку плагина: {e}")
            }
        })?;
    }
    fs::write(&path, build_opencode_plugin_source(port)).map_err(|e| {
        if en {
            format!("Failed to write OpenCode plugin: {e}")
        } else {
            format!("Не удалось записать плагин OpenCode: {e}")
        }
    })?;

    let snap = state
        .inner
        .lock()
        .map(|g| build_snapshot(&g))
        .unwrap_or_else(|_| build_snapshot(&AgentsInner::default()));
    let _ = app.emit("island:agents-updated", &snap);
    Ok(snap)
}

#[tauri::command]
pub fn uninstall_opencode_plugin(
    app: AppHandle,
    state: State<'_, AgentsBridgeState>,
) -> Result<AgentsSnapshotPayload, String> {
    let en = crate::i18n::app_is_en(&app);
    let path = opencode_plugin_path();
    if path.exists() {
        fs::remove_file(&path).map_err(|e| {
            if en {
                format!("Failed to remove OpenCode plugin: {e}")
            } else {
                format!("Не удалось удалить плагин OpenCode: {e}")
            }
        })?;
    }
    let snap = state
        .inner
        .lock()
        .map(|g| build_snapshot(&g))
        .unwrap_or_else(|_| build_snapshot(&AgentsInner::default()));
    let _ = app.emit("island:agents-updated", &snap);
    Ok(snap)
}

#[tauri::command]
pub fn clear_agents_history(
    app: AppHandle,
    state: State<'_, AgentsBridgeState>,
) -> AgentsSnapshotPayload {
    let snap = {
        let Ok(mut guard) = state.inner.lock() else {
            return build_snapshot(&AgentsInner::default());
        };
        guard.history.clear();
        guard
            .agents
            .retain(|_, a| matches!(a.state.as_str(), "working" | "thinking" | "waiting"));
        build_snapshot(&guard)
    };
    let _ = app.emit("island:agents-updated", &snap);
    snap
}

#[tauri::command]
pub fn clear_agent_tasks(
    app: AppHandle,
    state: State<'_, AgentsBridgeState>,
    agent: Option<String>,
) -> AgentsSnapshotPayload {
    let snap = {
        let Ok(mut guard) = state.inner.lock() else {
            return build_snapshot(&AgentsInner::default());
        };
        if let Some(raw) = agent.filter(|s| !s.trim().is_empty()) {
            let (id, _) = normalize_agent_id(&raw);
            guard.tasks.remove(&id);
        } else {
            guard.tasks.clear();
        }
        build_snapshot(&guard)
    };
    let _ = app.emit("island:agents-updated", &snap);
    snap
}

#[tauri::command]
pub async fn open_agent_cwd(path: String) -> Result<(), String> {
    let trimmed = path.trim().to_string();
    if trimmed.is_empty() {
        return Err("Empty path".to_string());
    }
    tauri::async_runtime::spawn_blocking(move || {
        crate::modules::launcher::actions::open_shell_item(&trimmed)
    })
    .await
    .map_err(|e| format!("Failed to open folder: {e}"))?
}
