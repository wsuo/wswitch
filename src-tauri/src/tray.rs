use crate::quota_view::TraySnapshot;
use crate::tray_render::{self, TrayIconGraphic};
use crate::AppState;
use std::sync::Mutex;
use tauri::image::Image;
use tauri::menu::{CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder, SubmenuBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::DialogExt;

pub const TRAY_ID: &str = "main";

#[derive(PartialEq, Eq)]
struct TrayCache {
    icon_key: String,
    title_key: Option<String>,
    tooltip_key: String,
}

static TRAY_CACHE: Mutex<Option<TrayCache>> = Mutex::new(None);

fn compute_icon_key(snap: &TraySnapshot) -> String {
    let mut parts = vec![
        snap.config.icon_style.clone(),
        snap.config.alert_threshold.to_string(),
    ];
    for t in &snap.tools {
        let active_flag = t.active.is_some();
        let has_accounts = !t.accounts.is_empty();
        let pct = t
            .active
            .as_ref()
            .and_then(|a| a.display_pct)
            .map(|p| (p * 10.0).round() as i64);
        parts.push(format!("{}:{active_flag}:{has_accounts}:{pct:?}", t.tool));
    }
    parts.join("|")
}

fn build_tray_image(graphic: TrayIconGraphic) -> tauri::Result<(Image<'static>, bool)> {
    match graphic {
        TrayIconGraphic::MinimalTemplate(bytes) => {
            let img = Image::from_bytes(bytes)?;
            let owned = Image::new_owned(img.rgba().to_vec(), img.width(), img.height());
            Ok((owned, cfg!(target_os = "macos")))
        }
        TrayIconGraphic::Rgba {
            data,
            width,
            height,
        } => Ok((Image::new_owned(data, width, height), false)),
    }
}

pub fn setup(app: &AppHandle) -> tauri::Result<()> {
    let state = app.state::<AppState>();
    let snap = crate::quota_view::build_snapshot(&state.db, false);
    let menu = build_menu(app, &snap)?;
    let is_macos = cfg!(target_os = "macos");
    let (icon, is_template) = build_tray_image(tray_render::render_tray_graphic(&snap, is_macos))?;
    let title = tray_render::format_macos_title(&snap);
    let tooltip = tray_render::format_tooltip(&snap);

    *TRAY_CACHE.lock().unwrap() = Some(TrayCache {
        icon_key: compute_icon_key(&snap),
        title_key: title.clone(),
        tooltip_key: tooltip.clone(),
    });

    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip(&tooltip)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| handle_menu_event(app, event.id.as_ref()))
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                rect,
                ..
            } = event
            {
                crate::panel::toggle(tray.app_handle(), rect.position, rect.size);
            }
        });

    #[cfg(target_os = "macos")]
    {
        builder = builder.icon_as_template(is_template);
        if let Some(ref t) = title {
            builder = builder.title(t);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (is_template, title);

    builder.build(app)?;
    Ok(())
}

pub fn rebuild(app: &AppHandle) {
    let state = app.state::<AppState>();
    let snap = crate::quota_view::build_snapshot(&state.db, false);
    let icon_key = compute_icon_key(&snap);
    let title = tray_render::format_macos_title(&snap);
    let tooltip = tray_render::format_tooltip(&snap);

    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let (icon_changed, title_changed, tooltip_changed) = {
            let mut cache = TRAY_CACHE.lock().unwrap();
            let icon_changed = cache.as_ref().is_none_or(|c| c.icon_key != icon_key);
            let title_changed = cache.as_ref().is_none_or(|c| c.title_key != title);
            let tooltip_changed = cache.as_ref().is_none_or(|c| c.tooltip_key != tooltip);
            *cache = Some(TrayCache {
                icon_key,
                title_key: title.clone(),
                tooltip_key: tooltip.clone(),
            });
            (icon_changed, title_changed, tooltip_changed)
        };

        if icon_changed {
            let is_macos = cfg!(target_os = "macos");
            if let Ok((img, is_template)) =
                build_tray_image(tray_render::render_tray_graphic(&snap, is_macos))
            {
                let _ = tray.set_icon(Some(img));
                #[cfg(target_os = "macos")]
                let _ = tray.set_icon_as_template(is_template);
                #[cfg(not(target_os = "macos"))]
                let _ = is_template;
            }
        }

        #[cfg(target_os = "macos")]
        if title_changed {
            let _ = tray.set_title(title.as_deref());
        }
        #[cfg(not(target_os = "macos"))]
        let _ = title_changed;

        if tooltip_changed {
            let _ = tray.set_tooltip(Some(&tooltip));
        }

        match build_menu(app, &snap) {
            Ok(menu) => {
                let _ = tray.set_menu(Some(menu));
            }
            Err(e) => log::error!("重建托盘菜单失败: {e}"),
        }
    }

    crate::hud::sync(app, &snap);
}

fn format_card_summary(card: &crate::quota_view::AccountCard) -> String {
    let mut parts = Vec::new();
    if let Some(fh) = &card.five_h {
        parts.push(format!("5h {}%", fh.remaining.round().clamp(0.0, 100.0) as i64));
    }
    if let Some(wk) = &card.weekly {
        parts.push(format!("周 {}%", wk.remaining.round().clamp(0.0, 100.0) as i64));
    }
    if !parts.is_empty() {
        parts.join(" · ")
    } else if card.error.is_some() {
        "查询失败".to_string()
    } else if !card.summary.is_empty() {
        card.summary.clone()
    } else {
        "暂无配额".to_string()
    }
}

fn build_menu(app: &AppHandle, snap: &TraySnapshot) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    let mut builder = MenuBuilder::new(app);

    for t in &snap.tools {
        let line = match &t.active {
            Some(acc) => format!("{}: {} ({})", t.label, acc.name, format_card_summary(acc)),
            None if !t.accounts.is_empty() => format!("{}: 未激活", t.label),
            None => format!("{}: （未配置）", t.label),
        };
        builder = builder.item(
            &MenuItemBuilder::with_id(format!("summary:{}", t.tool), line)
                .enabled(false)
                .build(app)?,
        );
    }

    let mut smart_sub = SubmenuBuilder::with_id(app, "smart_menu", "智能切号");
    for t in &snap.tools {
        let item = match &t.pick {
            Some(pick) => {
                let pct = pick
                    .display_pct
                    .or(pick.effective_pct)
                    .map(|p| format!(" ({}%)", p.round().clamp(0.0, 100.0) as i64))
                    .unwrap_or_default();
                MenuItemBuilder::with_id(
                    format!("smart:{}", t.tool),
                    format!("{} → {}{}", t.label, pick.name, pct),
                )
                .enabled(true)
                .build(app)?
            }
            None => MenuItemBuilder::with_id(
                format!("smart:{}", t.tool),
                format!("{}（无可切账号）", t.label),
            )
            .enabled(false)
            .build(app)?,
        };
        smart_sub = smart_sub.item(&item);
    }

    builder
        .separator()
        .item(&MenuItemBuilder::with_id("open_main", "打开主窗口").build(app)?)
        .item(&smart_sub.build()?)
        .item(&MenuItemBuilder::with_id("refresh", "刷新全部额度").build(app)?)
        .separator()
        .item(
            &CheckMenuItemBuilder::with_id("privacy_toggle", "隐私打码")
                .checked(snap.config.privacy)
                .build(app)?,
        )
        .item(
            &CheckMenuItemBuilder::with_id("float_toggle", "今日请求悬浮窗")
                .checked(crate::float::is_open(app))
                .build(app)?,
        )
        .separator()
        .item(&MenuItemBuilder::with_id("quit", "退出 wswitch").build(app)?)
        .build()
}

fn handle_menu_event(app: &AppHandle, id: &str) {
    if id == "open_main" {
        crate::commands::open_settings(app);
    } else if let Some(tool) = id.strip_prefix("smart:") {
        let app_clone = app.clone();
        let tool = tool.to_string();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = crate::quota_view::smart_switch(app_clone.clone(), tool).await {
                log::error!("智能切号失败: {e}");
                app_clone
                    .dialog()
                    .message(format!("切换失败\n{e}"))
                    .title("wswitch")
                    .show(|_| {});
            }
        });
    } else if id == "refresh" {
        let app_clone = app.clone();
        tauri::async_runtime::spawn(async move {
            crate::commands::refresh_all(&app_clone).await;
        });
    } else if id == "privacy_toggle" {
        let state = app.state::<AppState>();
        let mut cfg = crate::prefs::load(&state.db);
        cfg.privacy = !cfg.privacy;
        if crate::prefs::save(&state.db, &cfg).is_ok() {
            rebuild(app);
            let _ = app.emit("state-changed", ());
        }
    } else if id == "float_toggle" {
        crate::float::toggle(app, None);
    } else if id == "quit" {
        app.exit(0);
    }
}
