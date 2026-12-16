use crate::AppState;
use serde::Serialize;
use std::sync::Mutex;
use tauri::menu::{CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder};
use tauri::{AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, Runtime, WebviewUrl, WebviewWindowBuilder, WindowEvent};

pub const FLOAT_LABEL: &str = "float";
const KEY_OPEN: &str = "float_open";
const KEY_POS: &str = "float_pos";
const KEY_TOOL: &str = "float_tool";

const FLOAT_TOOLS: [(&str, &str); 7] = [
    ("all", "全部工具"),
    ("codex", "Codex"),
    ("claude", "Claude"),
    ("google", "Antigravity"),
    ("workbuddy", "WorkBuddy"),
    ("qoder", "Qoder"),
    ("gemini_app", "Gemini"),
];

/// Debounce position persistence so dragging does not write SQLite on every pixel.
static PENDING_POS: Mutex<Option<(i32, i32, bool)>> = Mutex::new(None);

#[derive(Debug, Clone, Serialize)]
pub struct FloatState {
    pub open: bool,
    pub tool: String,
}

pub fn normalize_tool(tool: &str) -> String {
    if FLOAT_TOOLS.iter().any(|(k, _)| *k == tool) {
        tool.to_string()
    } else {
        "all".to_string()
    }
}

pub fn get_tool(app: &AppHandle) -> String {
    let state = app.state::<AppState>();
    state
        .db
        .get_setting(KEY_TOOL)
        .ok()
        .flatten()
        .map(|s| normalize_tool(&s))
        .unwrap_or_else(|| "all".to_string())
}

pub fn set_tool(app: &AppHandle, tool: &str) {
    let normalized = normalize_tool(tool);
    let _ = app.state::<AppState>().db.set_setting(KEY_TOOL, &normalized);
    let _ = app.emit("float-changed", ());
}

pub fn is_open<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.get_webview_window(FLOAT_LABEL)
        .is_some_and(|w| w.is_visible().unwrap_or(true))
}

pub fn should_restore_on_launch(app: &AppHandle) -> bool {
    app.state::<AppState>()
        .db
        .get_setting(KEY_OPEN)
        .ok()
        .flatten()
        .as_deref()
        == Some("1")
}

fn parse_pos(raw: &str) -> Option<(i32, i32)> {
    let (x_str, y_str) = raw.split_once(',')?;
    let x: i32 = x_str.trim().parse().ok()?;
    let y: i32 = y_str.trim().parse().ok()?;
    Some((x, y))
}

fn is_pos_in_rect(x: i32, y: i32, rect_x: i32, rect_y: i32, rect_w: i32, rect_h: i32) -> bool {
    x >= rect_x - 40 && x <= rect_x + rect_w - 40 && y >= rect_y && y <= rect_y + rect_h - 24
}

fn load_saved_pos(app: &AppHandle) -> Option<(i32, i32)> {
    let raw = app.state::<AppState>().db.get_setting(KEY_POS).ok()??;
    let (x, y) = parse_pos(&raw)?;
    let monitors = app.available_monitors().ok()?;
    let visible = monitors.iter().any(|m| {
        let pos = m.position();
        let size = m.size();
        is_pos_in_rect(x, y, pos.x, pos.y, size.width as i32, size.height as i32)
    });
    visible.then_some((x, y))
}

fn schedule_save_pos(app: AppHandle, x: i32, y: i32) {
    let mut guard = PENDING_POS.lock().unwrap();
    let already_scheduled = guard.as_ref().is_some_and(|(_, _, s)| *s);
    *guard = Some((x, y, true));
    if already_scheduled {
        return;
    }
    drop(guard);

    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(350));
        let coords = {
            let mut g = PENDING_POS.lock().unwrap();
            let pos = g.map(|(px, py, _)| (px, py));
            *g = None;
            pos
        };
        if let Some((px, py)) = coords {
            let _ = app
                .state::<AppState>()
                .db
                .set_setting(KEY_POS, &format!("{px},{py}"));
        }
    });
}

fn default_pos(app: &AppHandle, width_logical: f64) -> Option<PhysicalPosition<i32>> {
    let monitor = app.primary_monitor().ok().flatten()?;
    let scale = monitor.scale_factor();
    let pos = monitor.position();
    let size = monitor.size();
    let margin_x = (28.0 * scale) as i32;
    let margin_y = (44.0 * scale) as i32;
    let win_w = (width_logical * scale) as i32;
    Some(PhysicalPosition::new(
        pos.x + size.width as i32 - win_w - margin_x,
        pos.y + margin_y,
    ))
}

pub fn open(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(FLOAT_LABEL) {
        let _ = win.show();
        let _ = app.state::<AppState>().db.set_setting(KEY_OPEN, "1");
        crate::tray::rebuild(app);
        let _ = app.emit("float-changed", ());
        return;
    }

    let initial_w = 132.0;
    let initial_h = 38.0;
    let win = match WebviewWindowBuilder::new(app, FLOAT_LABEL, WebviewUrl::App("float.html".into()))
        .title("wswitch 今日请求")
        .inner_size(initial_w, initial_h)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .resizable(false)
        .skip_taskbar(true)
        .shadow(false)
        .focused(false)
        .disable_drag_drop_handler()
        .build()
    {
        Ok(w) => w,
        Err(e) => {
            log::warn!("创建悬浮窗失败: {e}");
            return;
        }
    };

    if let Some((x, y)) = load_saved_pos(app) {
        let _ = win.set_position(PhysicalPosition::new(x, y));
    } else if let Some(pos) = default_pos(app, initial_w) {
        let _ = win.set_position(pos);
    }

    let app_for_menu = app.clone();
    win.on_menu_event(move |_window, event| {
        let id = event.id().as_ref();
        if id == "float:open_main" {
            crate::commands::open_settings(&app_for_menu);
        } else if id == "float:close" {
            close(&app_for_menu);
        } else if let Some(tool) = id.strip_prefix("float:tool:") {
            set_tool(&app_for_menu, tool);
        }
    });

    let app_for_event = app.clone();
    win.on_window_event(move |event| match event {
        WindowEvent::Moved(pos) => {
            schedule_save_pos(app_for_event.clone(), pos.x, pos.y);
        }
        WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed => {
            let _ = app_for_event.state::<AppState>().db.set_setting(KEY_OPEN, "0");
            crate::tray::rebuild(&app_for_event);
            let _ = app_for_event.emit("float-changed", ());
        }
        _ => {}
    });

    let _ = app.state::<AppState>().db.set_setting(KEY_OPEN, "1");
    crate::tray::rebuild(app);
    let _ = app.emit("float-changed", ());
}

pub fn close(app: &AppHandle) {
    let _ = app.state::<AppState>().db.set_setting(KEY_OPEN, "0");
    if let Some(win) = app.get_webview_window(FLOAT_LABEL) {
        let _ = win.destroy();
    }
    crate::tray::rebuild(app);
    let _ = app.emit("float-changed", ());
}

pub fn toggle(app: &AppHandle, tool: Option<String>) -> bool {
    if is_open(app) {
        close(app);
        false
    } else {
        if let Some(t) = tool {
            set_tool(app, &t);
        }
        open(app);
        true
    }
}

pub fn resize(app: &AppHandle, width: f64, height: f64) {
    if let Some(win) = app.get_webview_window(FLOAT_LABEL) {
        let w = width.clamp(72.0, 320.0);
        let h = height.clamp(28.0, 96.0);
        let _ = win.set_size(LogicalSize::new(w, h));
    }
}

pub fn show_menu(app: &AppHandle) -> tauri::Result<()> {
    let Some(win) = app.get_webview_window(FLOAT_LABEL) else {
        return Ok(());
    };
    let current_tool = get_tool(app);
    let mut builder = MenuBuilder::new(app)
        .item(&MenuItemBuilder::with_id("float:open_main", "打开主界面").build(app)?)
        .separator();
    for (key, label) in FLOAT_TOOLS {
        builder = builder.item(
            &CheckMenuItemBuilder::with_id(format!("float:tool:{key}"), label)
                .checked(current_tool == key)
                .build(app)?,
        );
    }
    let menu = builder
        .separator()
        .item(&MenuItemBuilder::with_id("float:close", "关闭悬浮窗").build(app)?)
        .build()?;
    win.popup_menu(&menu)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_tool_rejects_unknown_values() {
        assert_eq!(normalize_tool("google"), "google");
        assert_eq!(normalize_tool("all"), "all");
        assert_eq!(normalize_tool("unknown"), "all");
    }

    #[test]
    fn saved_position_parsing_and_monitor_bounds_check() {
        assert_eq!(parse_pos("120, 340"), Some((120, 340)));
        assert_eq!(parse_pos("bad"), None);
        assert!(is_pos_in_rect(100, 100, 0, 0, 1920, 1080));
        assert!(!is_pos_in_rect(3000, 100, 0, 0, 1920, 1080));
    }
}
