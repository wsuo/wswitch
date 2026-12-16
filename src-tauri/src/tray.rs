use crate::models::TOOLS;
use crate::AppState;
use tauri::menu::{CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder, SubmenuBuilder};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_dialog::DialogExt;

pub const TRAY_ID: &str = "main";

pub fn setup(app: &AppHandle) -> tauri::Result<()> {
    let menu = build_menu(app)?;
    #[cfg(target_os = "macos")]
    let builder = {
        let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?;
        TrayIconBuilder::with_id(TRAY_ID)
            .icon(icon)
            .icon_as_template(true)
    };
    #[cfg(not(target_os = "macos"))]
    let builder = {
        let mut b = TrayIconBuilder::with_id(TRAY_ID);
        if let Some(icon) = app.default_window_icon() {
            b = b.icon(icon.clone());
        } else {
            let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/32x32.png"))?;
            b = b.icon(icon);
        }
        b
    };

    builder
        .tooltip("wswitch")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| handle_menu_event(app, event.id.as_ref()))
        .build(app)?;
    Ok(())
}

pub fn rebuild<R: Runtime>(app: &AppHandle<R>) {
    match build_menu(app) {
        Ok(menu) => {
            if let Some(tray) = app.tray_by_id(TRAY_ID) {
                let _ = tray.set_menu(Some(menu));
            }
        }
        Err(e) => log::error!("重建托盘菜单失败: {e}"),
    }
}

fn build_menu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<tauri::menu::Menu<R>> {
    let state = app.state::<AppState>();
    let mut builder = MenuBuilder::new(app);

    for (tool, label) in TOOLS {
        let profiles = state.db.list_profiles(Some(tool)).unwrap_or_default();
        let mut sub = SubmenuBuilder::new(app, label);
        if profiles.is_empty() {
            sub = sub.item(
                &MenuItemBuilder::with_id(format!("empty:{tool}"), "（空，去设置页导入）")
                    .enabled(false)
                    .build(app)?,
            );
        } else {
            for p in profiles {
                let quota = state
                    .db
                    .get_quota(&p.id)
                    .ok()
                    .flatten()
                    .map(|(s, e, _)| {
                        if e.is_some() {
                            "查询失败".to_string()
                        } else {
                            s
                        }
                    })
                    .filter(|s| !s.is_empty());
                let text = match quota {
                    Some(q) => format!("{} · {}", p.name, q),
                    None => p.name.clone(),
                };
                sub = sub.item(
                    &CheckMenuItemBuilder::with_id(format!("sw:{}", p.id), text)
                        .checked(p.is_active)
                        .enabled(!p.is_active)
                        .build(app)?,
                );
            }
        }
        builder = builder.item(&sub.build()?);
    }

    builder = builder
        .separator()
        .item(&MenuItemBuilder::with_id("refresh", "刷新全部额度").build(app)?)
        .item(
            &CheckMenuItemBuilder::with_id("float_toggle", "今日请求悬浮窗")
                .checked(crate::float::is_open(app))
                .build(app)?,
        )
        .separator()
        .item(&MenuItemBuilder::with_id("settings", "设置…").build(app)?)
        .item(&MenuItemBuilder::with_id("quit", "退出 wswitch").build(app)?);

    builder.build()
}

fn handle_menu_event(app: &AppHandle, id: &str) {
    if let Some(profile_id) = id.strip_prefix("sw:") {
        let app = app.clone();
        let profile_id = profile_id.to_string();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = crate::commands::do_switch(&app, &profile_id).await {
                log::error!("切换失败: {e}");
                app.dialog()
                    .message(format!("切换失败\n{e}"))
                    .title("wswitch")
                    .show(|_| {});
            }
        });
    } else if id == "refresh" {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            crate::commands::refresh_all(&app).await;
        });
    } else if id == "float_toggle" {
        crate::float::toggle(app, None);
    } else if id == "settings" {
        crate::commands::open_settings(app);
    } else if id == "quit" {
        app.exit(0);
    }
}
