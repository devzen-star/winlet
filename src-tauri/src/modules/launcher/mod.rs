pub mod actions;
pub mod icon;

use crate::modules::launcher::actions::{
    open_shell_item, open_terminal, pick_shortcut_file_dialog,
};
use crate::modules::launcher::icon::extract_file_icon_data_url;
use crate::modules::screenshot::capture::capture_fullscreen_to_clipboard;
use crate::settings::{save_config, AppConfig, AppShortcut};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, State};

/// Доизвлекает системные иконки для сохранённых ярлыков, если у них ещё нет кэшированной PNG-иконки
pub fn ensure_shortcut_icons(app: &AppHandle) {
    let cfg_state = app.state::<Mutex<AppConfig>>();
    let mut snapshot = {
        let Ok(guard) = cfg_state.lock() else {
            return;
        };
        guard.clone()
    };

    let mut updated = false;
    for sc in &mut snapshot.shortcuts {
        if sc.icon.is_none() && Path::new(&sc.path).exists() {
            if let Some(data_url) = extract_file_icon_data_url(&sc.path) {
                sc.icon = Some(data_url);
                updated = true;
            }
        }
    }

    if updated {
        if let Ok(mut guard) = cfg_state.lock() {
            guard.shortcuts = snapshot.shortcuts.clone();
            let _ = save_config(&guard);
        }
        let _ = app.emit("island:shortcuts-updated", &snapshot.shortcuts);
    }
}

/// Добавляет один или несколько файлов (.exe, .lnk и др.) в список ярлыков config.json
pub fn add_shortcuts_from_paths(
    app: &AppHandle,
    paths: Vec<String>,
) -> Result<Vec<AppShortcut>, String> {
    let cfg_state = app.state::<Mutex<AppConfig>>();
    let mut added = Vec::new();
    let updated_list = {
        let mut guard = cfg_state
            .lock()
            .map_err(|_| "Failed to lock config state".to_string())?;

        for raw_path in paths {
            let trimmed = raw_path.trim().trim_matches('"').to_string();
            if trimmed.is_empty() || !Path::new(&trimmed).exists() {
                continue;
            }

            let exists_already = guard
                .shortcuts
                .iter()
                .any(|s| s.path.eq_ignore_ascii_case(&trimmed));
            if exists_already {
                continue;
            }

            let shortcut = build_shortcut(&trimmed);
            added.push(shortcut.clone());
            guard.shortcuts.push(shortcut);
        }

        if !added.is_empty() {
            save_config(&guard)?;
        }
        guard.shortcuts.clone()
    };

    if !added.is_empty() {
        let _ = app.emit("island:shortcuts-updated", &updated_list);
    }

    Ok(added)
}

fn build_shortcut(path: &str) -> AppShortcut {
    let p = Path::new(path);
    let stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("App");

    let mut chars = stem.chars();
    let name = match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => "App".to_string(),
    };

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let id = format!("sc-{stamp}");
    let icon = extract_file_icon_data_url(path);

    AppShortcut {
        id,
        name,
        path: path.to_string(),
        icon,
    }
}

#[tauri::command]
pub fn get_shortcuts(state: State<'_, Mutex<AppConfig>>) -> Vec<AppShortcut> {
    state
        .lock()
        .map(|g| g.shortcuts.clone())
        .unwrap_or_default()
}

#[tauri::command]
pub async fn pick_and_add_shortcut(app: AppHandle) -> Result<Option<AppShortcut>, String> {
    let en = crate::i18n::app_is_en(&app);
    let selected = tauri::async_runtime::spawn_blocking(move || pick_shortcut_file_dialog(en))
        .await
        .map_err(|e| format!("Dialog task failed: {e}"))?;

    let Some(path) = selected else {
        return Ok(None);
    };

    let added = add_shortcuts_from_paths(&app, vec![path])?;
    Ok(added.into_iter().next())
}

/// Добавляет ярлык напрямую из поиска приложений Windows (поддерживает .lnk, .exe, .url и команды вида ms-settings:)
#[tauri::command]
pub fn add_shortcut_direct(
    app: AppHandle,
    state: State<'_, Mutex<AppConfig>>,
    name: String,
    path: String,
) -> Result<Option<AppShortcut>, String> {
    let trimmed_path = path.trim().trim_matches('"').to_string();
    if trimmed_path.is_empty() {
        return Ok(None);
    }

    let trimmed_name = name.trim().to_string();
    let icon = if Path::new(&trimmed_path).exists() {
        extract_file_icon_data_url(&trimmed_path)
    } else {
        None
    };

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let mut shortcut = build_shortcut(&trimmed_path);
    shortcut.id = format!("sc-{stamp}");
    if !trimmed_name.is_empty() {
        shortcut.name = trimmed_name;
    }
    if icon.is_some() {
        shortcut.icon = icon;
    }

    let updated = {
        let mut guard = state
            .lock()
            .map_err(|_| "Failed to lock config state".to_string())?;
        if guard
            .shortcuts
            .iter()
            .any(|s| s.path.eq_ignore_ascii_case(&trimmed_path))
        {
            return Ok(None);
        }
        guard.shortcuts.push(shortcut.clone());
        save_config(&guard)?;
        guard.shortcuts.clone()
    };

    let _ = app.emit("island:shortcuts-updated", &updated);
    Ok(Some(shortcut))
}

/// Safe-additive helper for HTTP hook `POST /hook/shortcuts`.
/// Returns `(added, shortcut)` where `added == false` means the path already existed.
pub fn add_shortcut_from_hook(
    app: &AppHandle,
    name: String,
    path: String,
) -> Result<(bool, AppShortcut), String> {
    let trimmed_path = path.trim().trim_matches('"').to_string();
    if trimmed_path.is_empty() {
        return Err("empty shortcut path".to_string());
    }

    let trimmed_name = name.trim().to_string();
    let cfg_state = app.state::<Mutex<AppConfig>>();

    {
        let guard = cfg_state
            .lock()
            .map_err(|_| "Failed to lock config state".to_string())?;
        if let Some(existing) = guard
            .shortcuts
            .iter()
            .find(|s| s.path.eq_ignore_ascii_case(&trimmed_path))
        {
            return Ok((false, existing.clone()));
        }
    }

    let icon = if Path::new(&trimmed_path).exists() {
        extract_file_icon_data_url(&trimmed_path)
    } else {
        None
    };

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let mut shortcut = build_shortcut(&trimmed_path);
    shortcut.id = format!("sc-{stamp}");
    if !trimmed_name.is_empty() {
        shortcut.name = trimmed_name;
    }
    if icon.is_some() {
        shortcut.icon = icon;
    }

    let updated = {
        let mut guard = cfg_state
            .lock()
            .map_err(|_| "Failed to lock config state".to_string())?;
        if let Some(existing) = guard
            .shortcuts
            .iter()
            .find(|s| s.path.eq_ignore_ascii_case(&trimmed_path))
        {
            return Ok((false, existing.clone()));
        }
        guard.shortcuts.push(shortcut.clone());
        save_config(&guard)?;
        guard.shortcuts.clone()
    };

    let _ = app.emit("island:shortcuts-updated", &updated);
    Ok((true, shortcut))
}

/// Выбирает ярлык (.exe/.lnk) с извлечением иконки для тематической полки виджета (без записи в общий док)
#[tauri::command]
pub async fn pick_custom_shortcut_entry(app: AppHandle) -> Result<Option<AppShortcut>, String> {
    let en = crate::i18n::app_is_en(&app);
    let selected = tauri::async_runtime::spawn_blocking(move || pick_shortcut_file_dialog(en))
        .await
        .map_err(|e| format!("Dialog task failed: {e}"))?;

    let Some(path) = selected else {
        return Ok(None);
    };
    let trimmed = path.trim().trim_matches('"').to_string();
    if trimmed.is_empty() || !Path::new(&trimmed).exists() {
        return Ok(None);
    }
    Ok(Some(build_shortcut(&trimmed)))
}

#[tauri::command]
pub fn remove_shortcut(
    app: AppHandle,
    state: State<'_, Mutex<AppConfig>>,
    id: String,
) -> Result<Vec<AppShortcut>, String> {
    let updated = {
        let mut guard = state
            .lock()
            .map_err(|_| "Failed to lock config state".to_string())?;
        guard.shortcuts.retain(|s| s.id != id);
        save_config(&guard)?;
        guard.shortcuts.clone()
    };

    let _ = app.emit("island:shortcuts-updated", &updated);
    Ok(updated)
}

#[tauri::command]
pub fn reorder_shortcuts(
    app: AppHandle,
    state: State<'_, Mutex<AppConfig>>,
    ids: Vec<String>,
) -> Result<Vec<AppShortcut>, String> {
    let updated = {
        let mut guard = state
            .lock()
            .map_err(|_| "Failed to lock config state".to_string())?;

        let mut by_id: HashMap<String, AppShortcut> = guard
            .shortcuts
            .drain(..)
            .map(|s| (s.id.clone(), s))
            .collect();

        let mut reordered = Vec::with_capacity(by_id.len());
        for id in ids {
            if let Some(item) = by_id.remove(&id) {
                reordered.push(item);
            }
        }
        // На случай если какой-то элемент не попал в переданный список — сохраняем в конце
        for (_, rest) in by_id {
            reordered.push(rest);
        }

        guard.shortcuts = reordered;
        save_config(&guard)?;
        guard.shortcuts.clone()
    };

    let _ = app.emit("island:shortcuts-updated", &updated);
    Ok(updated)
}

#[tauri::command]
pub fn launch_shortcut(path: String) -> Result<(), String> {
    open_shell_item(&path)
}

#[tauri::command]
pub fn action_open_terminal() -> Result<(), String> {
    open_terminal()
}

#[tauri::command]
pub async fn action_screenshot_fullscreen(app: AppHandle) -> Result<(u32, u32), String> {
    tauri::async_runtime::spawn_blocking(move || capture_fullscreen_to_clipboard(&app))
        .await
        .map_err(|e| format!("Screenshot task failed: {e}"))?
}
