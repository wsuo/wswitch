use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, Position, Size, WebviewUrl,
    WebviewWindowBuilder, WindowEvent,
};

pub const TRAY_PANEL_LABEL: &str = "tray-panel";
const PANEL_WIDTH: f64 = 360.0;
const PANEL_HEIGHT: f64 = 520.0;
const BLUR_DEBOUNCE: Duration = Duration::from_millis(250);

static LAST_BLUR_HIDE: Mutex<Option<Instant>> = Mutex::new(None);
static CREATING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RectI32 {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub fn compute_panel_position(
    click_pos: (i32, i32),
    click_size: (i32, i32),
    work_area: RectI32,
    panel_size: (i32, i32),
    scale: f64,
) -> (i32, i32) {
    let gap = (8.0 * scale).round() as i32;
    let margin = (8.0 * scale).round() as i32;

    let min_x = work_area.x + margin;
    let max_x = (work_area.x + work_area.width - panel_size.0 - margin).max(min_x);
    let x = (click_pos.0 + click_size.0 / 2 - panel_size.0 / 2).clamp(min_x, max_x);

    let min_y = work_area.y + margin;
    let max_y = (work_area.y + work_area.height - panel_size.1 - margin).max(min_y);
    let below_y = click_pos.1 + click_size.1 + gap;
    let y = if below_y + panel_size.1 <= work_area.y + work_area.height {
        below_y.clamp(min_y, max_y)
    } else {
        let above_y = click_pos.1 - panel_size.1 - gap;
        above_y.clamp(min_y, max_y)
    };

    (x, y)
}

pub fn toggle(app: &AppHandle, click_pos: Position, click_size: Size) {
    if LAST_BLUR_HIDE
        .lock()
        .unwrap()
        .is_some_and(|t| t.elapsed() < BLUR_DEBOUNCE)
    {
        return;
    }

    if let Some(win) = app.get_webview_window(TRAY_PANEL_LABEL) {
        if win.is_visible().unwrap_or(false) {
            let _ = win.hide();
            return;
        }
        position_panel(app, &win, click_pos, click_size);
        let _ = win.show();
        let _ = win.set_focus();
        let _ = app.emit("panel-shown", ());
        return;
    }

    if CREATING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        struct ResetFlag;
        impl Drop for ResetFlag {
            fn drop(&mut self) {
                CREATING.store(false, Ordering::SeqCst);
            }
        }
        let _guard = ResetFlag;

        let win = match app_clone.get_webview_window(TRAY_PANEL_LABEL) {
            Some(existing) => existing,
            None => match build_panel_window(&app_clone) {
                Ok(w) => w,
                Err(e) => {
                    log::warn!("创建状态栏弹窗失败: {e}");
                    return;
                }
            },
        };
        position_panel(&app_clone, &win, click_pos, click_size);
        let _ = win.show();
        let _ = win.set_focus();
        let _ = app_clone.emit("panel-shown", ());
    });
}

fn build_panel_window(app: &AppHandle) -> tauri::Result<tauri::WebviewWindow> {
    let win = WebviewWindowBuilder::new(app, TRAY_PANEL_LABEL, WebviewUrl::App("tray.html".into()))
        .title("wswitch 状态栏面板")
        .inner_size(PANEL_WIDTH, PANEL_HEIGHT)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible_on_all_workspaces(true)
        .accept_first_mouse(true)
        .shadow(false)
        .visible(false)
        .disable_drag_drop_handler()
        .build()?;

    let win_clone = win.clone();
    win.on_window_event(move |event| match event {
        WindowEvent::Focused(false) => {
            *LAST_BLUR_HIDE.lock().unwrap() = Some(Instant::now());
            let _ = win_clone.hide();
        }
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            let _ = win_clone.hide();
        }
        _ => {}
    });

    Ok(win)
}

fn position_panel(app: &AppHandle, win: &tauri::WebviewWindow, click_pos: Position, click_size: Size) {
    let (probe_x, probe_y) = match click_pos {
        Position::Physical(p) => (p.x as f64, p.y as f64),
        Position::Logical(p) => (p.x, p.y),
    };
    let monitor = app
        .monitor_from_point(probe_x, probe_y)
        .ok()
        .flatten()
        .or_else(|| win.current_monitor().ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());

    let Some(monitor) = monitor else {
        return;
    };

    let scale = monitor.scale_factor();
    let wa = monitor.work_area();
    let work_area = RectI32 {
        x: wa.position.x,
        y: wa.position.y,
        width: wa.size.width as i32,
        height: wa.size.height as i32,
    };

    let cpos = match click_pos {
        Position::Physical(p) => (p.x, p.y),
        Position::Logical(p) => ((p.x * scale).round() as i32, (p.y * scale).round() as i32),
    };
    let csize = match click_size {
        Size::Physical(s) => (s.width as i32, s.height as i32),
        Size::Logical(s) => ((s.width * scale).round() as i32, (s.height * scale).round() as i32),
    };
    let panel_size = (
        (PANEL_WIDTH * scale).round() as i32,
        (PANEL_HEIGHT * scale).round() as i32,
    );

    let (x, y) = compute_panel_position(cpos, csize, work_area, panel_size, scale);
    let _ = win.set_position(PhysicalPosition::new(x, y));
}

#[tauri::command]
pub fn hide_tray_panel(app: AppHandle) {
    if let Some(win) = app.get_webview_window(TRAY_PANEL_LABEL) {
        let _ = win.hide();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_below_macos_menubar() {
        let wa = RectI32 {
            x: 0,
            y: 25,
            width: 1440,
            height: 875,
        };
        let (x, y) = compute_panel_position((1200, 0), (44, 24), wa, (360, 520), 1.0);
        assert_eq!(x, 1200 + 22 - 180);
        assert_eq!(y, 33);
    }

    #[test]
    fn flips_above_windows_bottom_taskbar() {
        let wa = RectI32 {
            x: 0,
            y: 0,
            width: 1920,
            height: 1032,
        };
        let (x, y) = compute_panel_position((1800, 1040), (24, 32), wa, (360, 520), 1.0);
        assert_eq!(x, 1920 - 360 - 8);
        assert_eq!(y, 1032 - 520 - 8);
    }

    #[test]
    fn handles_windows_right_side_taskbar() {
        let wa = RectI32 {
            x: 0,
            y: 0,
            width: 1840,
            height: 1080,
        };
        let (x, y) = compute_panel_position((1860, 960), (32, 32), wa, (360, 520), 1.0);
        assert_eq!(x, 1840 - 360 - 8);
        assert_eq!(y, 960 - 520 - 8);
    }

    #[test]
    fn handles_negative_multi_monitor_coordinates() {
        let wa = RectI32 {
            x: -1920,
            y: -100,
            width: 1920,
            height: 1040,
        };
        let (x, y) = compute_panel_position((-1900, -100), (44, 24), wa, (360, 520), 1.0);
        assert_eq!(x, -1920 + 8);
        assert_eq!(y, -68);
    }
}
