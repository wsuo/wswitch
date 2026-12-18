#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod alert;
mod commands;
mod db;
mod float;
mod hud;
mod import;
mod iq;
mod models;
mod monitor;
mod oauth;
mod panel;
mod platform;
mod prefs;
mod privacy;
mod quota;
mod quota_view;
mod switcher;
mod tray;
mod tray_render;
mod usage;
mod warmup;
#[cfg(target_os = "windows")]
mod wincred;

use tauri::Manager;

pub struct AppState {
    pub db: db::Db,
    pub client: reqwest::Client,
    /// 登录流程协调器：支持随时取消当前授权，也允许新登录直接顶掉旧的未完成等待
    pub login: oauth::LoginCoordinator,
}

fn main() {
    env_logger_init();

    let state = AppState {
        db: db::Db::open().expect("数据库初始化失败"),
        client: reqwest::Client::builder()
            .user_agent("wswitch/0.1")
            .build()
            .expect("HTTP 客户端初始化失败"),
        login: oauth::LoginCoordinator::new(),
    };

    // 无界面 CLI 模式：wswitch --import <cc-switch|codex-manager|sub2api|antigravity> <文件> | --capture-claude | --list
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 2 {
        match args[1].as_str() {
            "--import" if args.len() == 4 => {
                match import::import_file(&state.db, &args[2], &args[3]) {
                    Ok(r) => {
                        println!(
                            "导入完成：新增 {}，更新 {}，跳过 {}",
                            r.imported, r.updated, r.skipped
                        );
                        for n in r.notes {
                            println!("  - {n}");
                        }
                    }
                    Err(e) => {
                        eprintln!("导入失败: {e:#}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--capture-claude" => {
                // 快照当前终端 claude /login 的官方登录态为可切换账号
                match switcher::snapshot_claude_login() {
                    Ok((email, payload)) => {
                        let p = models::Profile {
                            id: String::new(),
                            tool: "claude".to_string(),
                            name: email.clone(),
                            kind: "oauth_claude".to_string(),
                            payload,
                            base_url: None,
                            is_active: false,
                            sort_index: 0,
                        };
                        match state.db.upsert_profile(&p) {
                            Ok(_) => println!("已保存当前登录: {email}"),
                            Err(e) => {
                                eprintln!("入库失败: {e:#}");
                                std::process::exit(1);
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("快照失败: {e:#}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--list" => {
                for p in state.db.list_profiles(None).unwrap_or_default() {
                    let active = if p.is_active { "●" } else { " " };
                    let quota = state
                        .db
                        .get_quota(&p.id)
                        .ok()
                        .flatten()
                        .map(|(s, e, _)| e.unwrap_or(s))
                        .unwrap_or_default();
                    println!("{active} [{}] {} ({}) {}", p.tool, p.name, p.kind, quota);
                }
                return;
            }
            _ => {}
        }
    }

    let builder = tauri::Builder::default();
    #[cfg(target_os = "windows")]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
        commands::open_settings(app);
    }));

    builder
        .plugin(tauri_plugin_dialog::init())
        .manage(state)
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            tray::setup(app.handle())?;
            // 启动即显示主窗口（否则只有菜单栏图标，得手动点「设置」才出现）
            commands::open_settings(app.handle());
            if float::should_restore_on_launch(app.handle()) {
                float::open(app.handle());
            }

            // 启动后后台刷新一次额度
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                commands::refresh_all(&handle).await;
            });

            // 每 5 分钟自动刷新额度并重建托盘菜单
            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(300));
                // 三个工具的用量都读本地记录，定时入账
                monitor::ingest(&handle.state::<AppState>().db);
                tauri::async_runtime::block_on(commands::refresh_all(&handle));
            });

            warmup::spawn_scheduler(app.handle().clone());

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_profiles,
            commands::switch_profile,
            commands::reorder_profiles,
            commands::delete_profile,
            commands::add_profile,
            commands::import_pick,
            commands::refresh_quota,
            commands::open_settings_cmd,
            commands::login_google,
            commands::login_chatgpt,
            commands::cancel_login,
            commands::capture_claude_login,
            commands::get_token_stats,
            commands::get_usage_report,
            commands::get_warmup_status,
            commands::set_warmup_account,
            commands::set_warmup_time,
            commands::run_warmup_now,
            commands::test_iq,
            commands::get_float_state,
            commands::toggle_float_widget,
            commands::set_float_tool,
            commands::resize_float_widget,
            commands::show_float_menu,
            quota_view::get_tray_snapshot,
            quota_view::smart_switch,
            panel::hide_tray_panel,
            prefs::get_statusbar_config,
            prefs::set_statusbar_config,
            hud::get_alert,
            hud::alert_confirm,
            hud::alert_dismiss,
            hud::alert_preview,
            hud::resize_hud,
        ])
        .build(tauri::generate_context!())
        .expect("构建 Tauri 应用失败")
        .run(|_app, event| {
            match event {
                // 关闭设置窗口不退出进程（托盘常驻）；显式退出走 app.exit()
                tauri::RunEvent::ExitRequested { api, .. } => {
                    api.prevent_exit();
                }
                // 再次 open 已在运行的应用时唤起主窗口
                #[cfg(target_os = "macos")]
                tauri::RunEvent::Reopen { .. } => commands::open_settings(_app),
                _ => {}
            }
        });
}

fn env_logger_init() {
    if std::env::var("RUST_LOG").is_err() {
        std::env::set_var("RUST_LOG", "info");
    }
    env_logger::init();
}
