use crate::alert::{AlertItem, AlertState};
use crate::quota_view::TraySnapshot;
use crate::AppState;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, WebviewUrl, WebviewWindowBuilder};

pub const ALERT_HUD_LABEL: &str = "alert-hud";
const HUD_WIDTH: f64 = 420.0;
const HUD_INIT_HEIGHT: f64 = 136.0;

struct HudRuntime {
    gen: u64,
    timer_active: bool,
    alert: AlertState,
}

impl HudRuntime {
    fn new() -> Self {
        Self {
            gen: 0,
            timer_active: false,
            alert: AlertState {
                items: Vec::new(),
                auto_switch: false,
                auto_delay: 8,
                deadline_ms: None,
                is_preview: false,
            },
        }
    }

    fn apply_confirm(&mut self, tool: Option<&str>) -> (bool, Vec<String>, AlertState, bool) {
        let is_preview = self.alert.is_preview;
        let tools_to_switch: Vec<String> = match tool {
            Some(t) => {
                self.alert.items.retain(|item| item.tool != t);
                vec![t.to_string()]
            }
            None => {
                let all = self
                    .alert
                    .items
                    .iter()
                    .filter(|i| i.pick_id.is_some())
                    .map(|i| i.tool.clone())
                    .collect();
                self.alert.items.clear();
                all
            }
        };
        let should_hide = self.alert.items.is_empty();
        if should_hide {
            self.gen += 1;
            self.timer_active = false;
            self.alert.deadline_ms = None;
            self.alert.is_preview = false;
        }
        (is_preview, tools_to_switch, self.alert.clone(), should_hide)
    }

    fn apply_dismiss(&mut self, tool: Option<&str>) -> (bool, Vec<String>, AlertState, bool) {
        let is_preview = self.alert.is_preview;
        let mut fps = Vec::new();
        match tool {
            Some(t) => {
                self.alert.items.retain(|item| {
                    if item.tool == t {
                        fps.push(item.fingerprint.clone());
                        false
                    } else {
                        true
                    }
                });
            }
            None => {
                for item in self.alert.items.drain(..) {
                    fps.push(item.fingerprint);
                }
            }
        }
        let should_hide = self.alert.items.is_empty();
        if should_hide {
            self.gen += 1;
            self.timer_active = false;
            self.alert.deadline_ms = None;
            self.alert.is_preview = false;
        }
        (is_preview, fps, self.alert.clone(), should_hide)
    }
}

static HUD_STATE: OnceLock<Mutex<HudRuntime>> = OnceLock::new();

fn hud_state() -> &'static Mutex<HudRuntime> {
    HUD_STATE.get_or_init(|| Mutex::new(HudRuntime::new()))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HudWorkArea {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub fn compute_hud_position(work_area: HudWorkArea, hud_width_px: i32, scale: f64) -> (i32, i32) {
    let x = work_area.x + (work_area.width - hud_width_px) / 2;
    let y = work_area.y + (8.0 * scale).round() as i32;
    (x, y)
}

enum SyncAction {
    Noop,
    EnsureVisible,
    Hide(AlertState),
    Show {
        state: AlertState,
        timer: Option<(u64, u64)>,
    },
}

pub fn sync(app: &AppHandle, snap: &TraySnapshot) {
    let app_state = app.state::<AppState>();
    let mut dismissed = crate::alert::load_dismissed(&app_state.db);
    if crate::alert::prune_dismissed(&mut dismissed, snap, &snap.config, crate::models::now_ts()) {
        crate::alert::save_dismissed(&app_state.db, &dismissed);
    }
    let items: Vec<AlertItem> = crate::alert::evaluate(snap, &snap.config, &dismissed)
        .into_iter()
        .filter(|item| !crate::quota_view::is_switching(&item.tool))
        .collect();

    let action = {
        let mut guard = hud_state().lock().unwrap();
        if guard.alert.is_preview {
            return;
        }

        if items.is_empty() {
            if guard.alert.items.is_empty() && guard.alert.deadline_ms.is_none() {
                SyncAction::Noop
            } else {
                guard.gen += 1;
                guard.timer_active = false;
                guard.alert.items.clear();
                guard.alert.auto_switch = snap.config.auto_switch;
                guard.alert.auto_delay = snap.config.auto_delay;
                guard.alert.deadline_ms = None;
                guard.alert.is_preview = false;
                SyncAction::Hide(guard.alert.clone())
            }
        } else {
            let same_items = guard.alert.items == items
                && guard.alert.auto_switch == snap.config.auto_switch
                && guard.alert.auto_delay == snap.config.auto_delay
                && (!guard.alert.auto_switch || guard.timer_active);
            if same_items {
                SyncAction::EnsureVisible
            } else {
                guard.gen += 1;
                let current_gen = guard.gen;
                guard.timer_active = snap.config.auto_switch;
                let deadline_ms = if snap.config.auto_switch {
                    Some(now_ms() + (snap.config.auto_delay as i64) * 1000)
                } else {
                    None
                };
                guard.alert = AlertState {
                    items,
                    auto_switch: snap.config.auto_switch,
                    auto_delay: snap.config.auto_delay,
                    deadline_ms,
                    is_preview: false,
                };
                let timer = snap
                    .config
                    .auto_switch
                    .then_some((current_gen, snap.config.auto_delay.max(1) as u64));
                SyncAction::Show {
                    state: guard.alert.clone(),
                    timer,
                }
            }
        }
    };

    match action {
        SyncAction::Noop => {}
        SyncAction::EnsureVisible => {
            if let Some(win) = app.get_webview_window(ALERT_HUD_LABEL) {
                if !win.is_visible().unwrap_or(false) {
                    position_top_center(app, &win);
                    let _ = win.show();
                }
            }
        }
        SyncAction::Hide(state) => {
            if let Some(win) = app.get_webview_window(ALERT_HUD_LABEL) {
                let _ = win.hide();
            }
            let _ = app.emit("alert-changed", &state);
        }
        SyncAction::Show { state, timer } => {
            show_hud_window(app);
            let _ = app.emit("alert-changed", &state);
            if let Some((expected_gen, delay_secs)) = timer {
                spawn_auto_switch_timer(app.clone(), expected_gen, delay_secs);
            }
        }
    }
}

fn spawn_auto_switch_timer(app: AppHandle, expected_gen: u64, delay_secs: u64) {
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(delay_secs);
        while std::time::Instant::now() < deadline {
            if hud_state().lock().unwrap().gen != expected_gen {
                return;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            std::thread::sleep(remaining.min(Duration::from_millis(250)));
        }

        let tools: Vec<String> = {
            let mut guard = hud_state().lock().unwrap();
            if guard.gen != expected_gen
                || guard.alert.is_preview
                || !guard.alert.auto_switch
                || guard.alert.items.is_empty()
            {
                return;
            }
            let tools = guard
                .alert
                .items
                .iter()
                .filter(|i| i.pick_id.is_some())
                .map(|i| i.tool.clone())
                .collect::<Vec<_>>();
            guard.gen += 1;
            guard.timer_active = false;
            guard.alert.items.clear();
            guard.alert.deadline_ms = None;
            let cleared = guard.alert.clone();
            drop(guard);

            if let Some(win) = app.get_webview_window(ALERT_HUD_LABEL) {
                let _ = win.hide();
            }
            let _ = app.emit("alert-changed", &cleared);
            tools
        };

        if tools.is_empty() {
            return;
        }
        tauri::async_runtime::spawn(async move {
            for tool in tools {
                if let Err(e) = crate::quota_view::smart_switch(app.clone(), tool.clone()).await {
                    log::warn!("低配额自动切号失败 ({tool}): {e}");
                }
            }
        });
    });
}

fn spawn_preview_timer(app: AppHandle, preview_gen: u64, delay_secs: u64) {
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(delay_secs);
        while std::time::Instant::now() < deadline {
            if hud_state().lock().unwrap().gen != preview_gen {
                return;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            std::thread::sleep(remaining.min(Duration::from_millis(250)));
        }

        let cleared = {
            let mut guard = hud_state().lock().unwrap();
            if guard.gen != preview_gen || !guard.alert.is_preview {
                return;
            }
            guard.gen += 1;
            guard.timer_active = false;
            guard.alert.items.clear();
            guard.alert.deadline_ms = None;
            guard.alert.is_preview = false;
            guard.alert.clone()
        };

        if let Some(win) = app.get_webview_window(ALERT_HUD_LABEL) {
            let _ = win.hide();
        }
        let _ = app.emit("alert-changed", &cleared);
    });
}

fn show_hud_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(ALERT_HUD_LABEL) {
        position_top_center(app, &win);
        let _ = win.show();
        return;
    }

    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        let win = match app_clone.get_webview_window(ALERT_HUD_LABEL) {
            Some(existing) => existing,
            None => match WebviewWindowBuilder::new(
                &app_clone,
                ALERT_HUD_LABEL,
                WebviewUrl::App("hud.html".into()),
            )
            .title("wswitch 配额预警")
            .inner_size(HUD_WIDTH, HUD_INIT_HEIGHT)
            .resizable(false)
            .decorations(false)
            .transparent(true)
            .always_on_top(true)
            .skip_taskbar(true)
            .visible_on_all_workspaces(true)
            .focused(false)
            .accept_first_mouse(true)
            .shadow(false)
            .visible(false)
            .disable_drag_drop_handler()
            .build()
            {
                Ok(w) => w,
                Err(e) => {
                    log::warn!("创建预警 HUD 窗口失败: {e}");
                    return;
                }
            },
        };
        position_top_center(&app_clone, &win);
        let _ = win.show();
    });
}

fn position_top_center(app: &AppHandle, win: &tauri::WebviewWindow) {
    let cursor_monitor = app
        .cursor_position()
        .ok()
        .and_then(|pos| app.monitor_from_point(pos.x, pos.y).ok().flatten());
    let Some(monitor) = cursor_monitor
        .or_else(|| win.current_monitor().ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten())
    else {
        return;
    };
    let scale = monitor.scale_factor();
    let wa = monitor.work_area();
    let work_area = HudWorkArea {
        x: wa.position.x,
        y: wa.position.y,
        width: wa.size.width as i32,
        height: wa.size.height as i32,
    };
    let hud_w = (HUD_WIDTH * scale).round() as i32;
    let (x, y) = compute_hud_position(work_area, hud_w, scale);
    let _ = win.set_position(PhysicalPosition::new(x, y));
}

#[tauri::command]
pub fn get_alert() -> AlertState {
    hud_state().lock().unwrap().alert.clone()
}

#[tauri::command]
pub async fn alert_confirm(app: AppHandle, tool: Option<String>) -> Result<(), String> {
    let (is_preview, tools_to_switch, updated_state, should_hide) = {
        let mut guard = hud_state().lock().unwrap();
        guard.apply_confirm(tool.as_deref())
    };

    if should_hide {
        if let Some(win) = app.get_webview_window(ALERT_HUD_LABEL) {
            let _ = win.hide();
        }
    }
    let _ = app.emit("alert-changed", &updated_state);

    if is_preview {
        return Ok(());
    }

    for t in tools_to_switch {
        crate::quota_view::smart_switch(app.clone(), t).await?;
    }
    Ok(())
}

#[tauri::command]
pub fn alert_dismiss(app: AppHandle, tool: Option<String>) -> Result<(), String> {
    let (is_preview, dismissed_fps, updated_state, should_hide) = {
        let mut guard = hud_state().lock().unwrap();
        guard.apply_dismiss(tool.as_deref())
    };

    if should_hide {
        if let Some(win) = app.get_webview_window(ALERT_HUD_LABEL) {
            let _ = win.hide();
        }
    }
    let _ = app.emit("alert-changed", &updated_state);

    if !is_preview && !dismissed_fps.is_empty() {
        let db = &app.state::<AppState>().db;
        let mut set = crate::alert::load_dismissed(db);
        for fp in dismissed_fps {
            set.insert(fp);
        }
        crate::alert::save_dismissed(db, &set);
    }

    Ok(())
}

#[tauri::command]
pub fn alert_preview(app: AppHandle) -> Result<(), String> {
    let cfg = crate::prefs::load(&app.state::<AppState>().db);
    let mask = |s: &str| crate::privacy::mask_label(s, cfg.privacy);
    let preview_items = vec![AlertItem {
        fingerprint: "preview|codex|0".to_string(),
        tool: "codex".to_string(),
        tool_label: "Codex".to_string(),
        account_id: "preview-1".to_string(),
        account_name: mask("alpha@example.com"),
        remaining_5h: 6.0,
        reset_at: Some(crate::models::now_ts() + 3600),
        pick_id: Some("preview-2".to_string()),
        pick_name: Some(mask("beta@example.com")),
        pick_pct: Some(88.0),
    }];

    let (preview_gen, delay_secs, next_state) = {
        let mut guard = hud_state().lock().unwrap();
        guard.gen += 1;
        guard.timer_active = cfg.auto_switch;
        let deadline_ms = if cfg.auto_switch {
            Some(now_ms() + (cfg.auto_delay as i64) * 1000)
        } else {
            None
        };
        guard.alert = AlertState {
            items: preview_items,
            auto_switch: cfg.auto_switch,
            auto_delay: cfg.auto_delay,
            deadline_ms,
            is_preview: true,
        };
        (guard.gen, cfg.auto_delay.max(1) as u64, guard.alert.clone())
    };

    show_hud_window(&app);
    let _ = app.emit("alert-changed", &next_state);
    if next_state.auto_switch {
        spawn_preview_timer(app, preview_gen, delay_secs);
    }
    Ok(())
}

#[tauri::command]
pub fn resize_hud(app: AppHandle, height: f64) {
    if let Some(win) = app.get_webview_window(ALERT_HUD_LABEL) {
        let h = height.clamp(64.0, 420.0);
        let _ = win.set_size(LogicalSize::new(HUD_WIDTH, h));
        position_top_center(&app, &win);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(tool: &str) -> AlertItem {
        AlertItem {
            fingerprint: format!("{tool}|acc-1|3000000"),
            tool: tool.to_string(),
            tool_label: tool.to_string(),
            account_id: "acc-1".to_string(),
            account_name: "a@x.com".to_string(),
            remaining_5h: 5.0,
            reset_at: Some(1800003600),
            pick_id: Some("acc-2".to_string()),
            pick_name: Some("b@x.com".to_string()),
            pick_pct: Some(90.0),
        }
    }

    fn runtime_with_two_items() -> HudRuntime {
        HudRuntime {
            gen: 42,
            timer_active: true,
            alert: AlertState {
                items: vec![sample_item("codex"), sample_item("claude")],
                auto_switch: true,
                auto_delay: 8,
                deadline_ms: Some(1_800_000_008_000),
                is_preview: false,
            },
        }
    }

    #[test]
    fn centers_hud_horizontally_at_work_area_top_plus_8() {
        let wa = HudWorkArea {
            x: 0,
            y: 25,
            width: 1440,
            height: 875,
        };
        assert_eq!(compute_hud_position(wa, 420, 1.0), (510, 33));

        let neg_wa = HudWorkArea {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(compute_hud_position(neg_wa, 840, 2.0), (-1380, 16));
    }

    #[test]
    fn partial_dismiss_preserves_gen_timer_and_deadline_until_empty() {
        let mut rt = runtime_with_two_items();
        let (is_preview, fps, state, should_hide) = rt.apply_dismiss(Some("codex"));
        assert!(!is_preview);
        assert_eq!(fps, vec!["codex|acc-1|3000000"]);
        assert!(!should_hide);
        assert_eq!(state.items.len(), 1);
        assert_eq!(rt.gen, 42);
        assert!(rt.timer_active);
        assert_eq!(rt.alert.deadline_ms, Some(1_800_000_008_000));

        let (_, fps2, state2, should_hide2) = rt.apply_dismiss(Some("claude"));
        assert_eq!(fps2, vec!["claude|acc-1|3000000"]);
        assert!(should_hide2);
        assert!(state2.items.is_empty());
        assert_eq!(rt.gen, 43);
        assert!(!rt.timer_active);
        assert_eq!(rt.alert.deadline_ms, None);
    }

    #[test]
    fn partial_confirm_preserves_gen_timer_and_deadline_until_empty() {
        let mut rt = runtime_with_two_items();
        let (is_preview, tools, state, should_hide) = rt.apply_confirm(Some("codex"));
        assert!(!is_preview);
        assert_eq!(tools, vec!["codex"]);
        assert!(!should_hide);
        assert_eq!(state.items.len(), 1);
        assert_eq!(rt.gen, 42);
        assert!(rt.timer_active);
        assert_eq!(rt.alert.deadline_ms, Some(1_800_000_008_000));

        let (_, tools2, state2, should_hide2) = rt.apply_confirm(Some("claude"));
        assert_eq!(tools2, vec!["claude"]);
        assert!(should_hide2);
        assert!(state2.items.is_empty());
        assert_eq!(rt.gen, 43);
        assert!(!rt.timer_active);
        assert_eq!(rt.alert.deadline_ms, None);
    }
}
