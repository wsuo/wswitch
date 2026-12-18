use crate::import::ImportResult;
use crate::models::{Profile, ProfileView};
use crate::AppState;
use anyhow::{Context, Result};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;

/// 切换核心流程：写配置文件 → 更新 active → 刷新额度 → 重建托盘
pub async fn do_switch(app: &AppHandle, profile_id: &str) -> Result<()> {
    let tool = {
        let state = app.state::<AppState>();
        state.db.get_profile(profile_id)?.tool
    };
    let guard = crate::quota_view::try_lock_tool(&tool)
        .ok_or_else(|| anyhow::anyhow!("{tool} 正在切换中，请稍候"))?;
    do_switch_with_guard(app, profile_id, guard).await
}

pub async fn do_switch_with_guard(
    app: &AppHandle,
    profile_id: &str,
    _guard: crate::quota_view::SwitchGuard,
) -> Result<()> {
    let state = app.state::<AppState>();
    let mut profile = state.db.get_profile(profile_id)?;
    let tool = profile.tool.clone();
    let privacy = crate::prefs::load(&state.db).privacy;
    let shown_name = crate::privacy::mask_label(&profile.name, privacy);

    // 覆写磁盘配置前，先把磁盘上被桌面端/CLI 轮换过的新 token 收编回 DB
    //（否则一切换，目标账号最新一轮的 refresh_token 就随覆写永久丢失）
    crate::switcher::sync_active_from_disk(&state.db);
    // sync 可能纠正了 active 标记，也收养了 token；重新读目标 profile 保持一致
    profile = state.db.get_profile(profile_id)?;

    // ChatGPT oauth：切换前确保 id_token/access_token 新鲜
    //（id_token 只有 1 小时，过期后 ChatGPT 桌面端会弹重新登录）
    if profile.kind == "oauth_chatgpt" {
        if let Some(new_payload) = crate::quota::codex::ensure_fresh_tokens(&state.client, &profile, true)
            .await
            .context("ChatGPT token 已失效且刷新失败（refresh_token 可能已被其他工具轮换），请在设置页用「登录 ChatGPT 账号」重新登录该账号")?
        {
            state.db.update_payload(profile_id, &new_payload)?;
            profile = state.db.get_profile(profile_id)?;
        }
    }

    // 切换前把旧账号已产生的 Antigravity 用量入账，避免被记到新账号头上
    crate::monitor::ingest(&state.db);

    crate::switcher::apply(&state.client, &profile)
        .await
        .with_context(|| format!("写入 {} 配置失败", shown_name))?;

    state.db.set_active(&tool, profile_id)?;
    log::info!("已切换 {} → {}", tool, profile.name);

    // 切换后重启对应桌面应用，让它加载新凭据
    crate::platform::restart_app_for_tool(&tool);
    // codex app-server 由 IDE/桌面端独立拉起，只在启动时读 config.toml，
    // 重启桌面端不会杀掉它，必须单独结束让它带新配置重启。
    // 注意内置的启动命令是 `codex -c ... app-server`，
    // "codex" 和 "app-server" 不相邻，模式要匹配两者之间的参数
    if tool == "codex" {
        crate::platform::kill_codex_app_server();
    }
    // CLI 工具（终端里的 claude/codex/gemini 会话）只在启动时读 config，无法代重启，通知用户
    if matches!(tool.as_str(), "claude" | "codex" | "gemini") {
        notify(
            "wswitch",
            &format!(
                "已切换到「{}」。正在运行的 CLI 会话需重启后生效",
                shown_name
            ),
        );
    }
    // 切到 Claude 官方（无 ANTHROPIC_* env，走 Keychain OAuth）：登录态已死时给出明确指引
    if tool == "claude"
        && !has_anthropic_key(&profile)
        && crate::switcher::claude_official_session_dead()
    {
        notify(
            "wswitch",
            "Claude 官方登录态已过期且无法自动刷新：请在终端运行 claude，输入 /login 重新登录",
        );
    }

    refresh_one(app, profile_id).await;
    crate::tray::rebuild(app);
    let _ = app.emit("state-changed", ());
    Ok(())
}

/// claude 配置是否自带第三方 key（没有则是走系统凭据 OAuth 的官方登录）
fn has_anthropic_key(profile: &Profile) -> bool {
    let env = profile.payload.get("env");
    let get = |k: &str| env.and_then(|e| e.get(k)).and_then(|v| v.as_str());
    get("ANTHROPIC_AUTH_TOKEN").is_some_and(|s| !s.is_empty())
        || get("ANTHROPIC_API_KEY").is_some_and(|s| !s.is_empty())
}

/// 系统通知（被动提醒，不抢焦点）
pub fn notify(title: &str, body: &str) {
    crate::platform::notify(title, body);
}

/// 刷新单个 profile 额度并写缓存（失败也写错误，不阻塞）
pub async fn refresh_one(app: &AppHandle, profile_id: &str) {
    let state = app.state::<AppState>();
    let profile = match state.db.get_profile(profile_id) {
        Ok(p) => p,
        Err(_) => return,
    };
    match crate::quota::fetch(&state.client, &profile).await {
        Ok((result, new_payload)) => {
            let _ = state
                .db
                .set_quota(profile_id, &result.summary, &result.detail, None);
            if let Some(p) = new_payload {
                let _ = state.db.update_payload(profile_id, &p);
            }
        }
        Err(e) => {
            let _ = state.db.set_quota(
                profile_id,
                "",
                &serde_json::Value::Null,
                Some(&format!("{e:#}")),
            );
        }
    }
}

pub async fn refresh_all(app: &AppHandle) {
    {
        let state = app.state::<AppState>();
        crate::switcher::sync_active_from_disk(&state.db);
    }
    let profiles = {
        let state = app.state::<AppState>();
        state.db.list_profiles(None).unwrap_or_default()
    };
    for p in profiles {
        refresh_one(app, &p.id).await;
    }
    crate::tray::rebuild(app);
    let _ = app.emit("state-changed", ());
}

pub fn open_settings(app: &AppHandle) {
    let win = match app.get_webview_window("settings") {
        Some(w) => w,
        None => {
            match WebviewWindowBuilder::new(app, "settings", WebviewUrl::App("index.html".into()))
                .title("wswitch")
                .inner_size(1200.0, 655.0)
                .resizable(true)
                .disable_drag_drop_handler()
                .build()
            {
                Ok(w) => w,
                Err(e) => {
                    log::warn!("创建主窗口失败: {e}");
                    return;
                }
            }
        }
    };
    let _ = win.unminimize();
    let _ = win.show();
    // Accessory 应用没有 Dock 图标、不会自动成为前台应用，set_focus 常常压不过其他窗口；
    // 临时置顶一下把窗口抬到最前（随即还原，不常驻置顶）
    let _ = win.set_always_on_top(true);
    let _ = win.set_always_on_top(false);
    let _ = win.set_focus();
}

// ---- Tauri commands（设置页调用） ----

#[tauri::command]
pub fn list_profiles(state: tauri::State<AppState>) -> Result<Vec<ProfileView>, String> {
    crate::switcher::sync_active_from_disk(&state.db);
    let profiles = state.db.list_profiles(None).map_err(|e| e.to_string())?;
    Ok(profiles
        .into_iter()
        .map(|p| {
            let quota = state.db.get_quota(&p.id).ok().flatten();
            let p_id = p.id.clone();
            let account_id = crate::models::usage_account_key(&p);
            ProfileView {
                profile: p,
                account_id,
                quota_summary: quota.as_ref().map(|q| q.0.clone()),
                quota_error: quota.as_ref().and_then(|q| q.1.clone()),
                quota_fetched_at: quota.as_ref().map(|q| q.2),
                iq: crate::iq::get(&state.db, &p_id),
            }
        })
        .collect())
}

#[tauri::command]
pub fn reorder_profiles(app: AppHandle, tool: String, ids: Vec<String>) -> Result<(), String> {
    let state = app.state::<AppState>();
    state.db.set_order(&tool, &ids).map_err(|e| e.to_string())?;
    crate::tray::rebuild(&app);
    Ok(())
}

#[tauri::command]
pub async fn switch_profile(app: AppHandle, id: String) -> Result<(), String> {
    do_switch(&app, &id).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub fn delete_profile(app: AppHandle, id: String) -> Result<(), String> {
    let state = app.state::<AppState>();
    state.db.delete_profile(&id).map_err(|e| e.to_string())?;
    crate::tray::rebuild(&app);
    Ok(())
}

#[tauri::command]
pub fn add_profile(
    app: AppHandle,
    tool: String,
    name: String,
    kind: String,
    payload_json: String,
) -> Result<(), String> {
    let payload: serde_json::Value =
        serde_json::from_str(&payload_json).map_err(|e| format!("payload 不是合法 JSON: {e}"))?;
    let state = app.state::<AppState>();
    state
        .db
        .upsert_profile(&Profile {
            id: String::new(),
            tool,
            name,
            kind,
            payload,
            base_url: None,
            is_active: false,
            sort_index: 0,
        })
        .map_err(|e| e.to_string())?;
    crate::tray::rebuild(&app);
    Ok(())
}

#[tauri::command]
pub async fn import_pick(app: AppHandle, source: String) -> Result<ImportResult, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    app.dialog().file().pick_file(move |f| {
        let _ = tx.send(f);
    });
    let picked = tauri::async_runtime::spawn_blocking(move || rx.recv())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|_| "已取消".to_string())?
        .ok_or_else(|| "已取消".to_string())?;
    let path = picked
        .as_path()
        .map(|p| p.to_string_lossy().to_string())
        .ok_or_else(|| "无法读取文件路径".to_string())?;

    let result = {
        let state = app.state::<AppState>();
        crate::import::import_file(&state.db, &source, &path).map_err(|e| format!("{e:#}"))?
    };
    crate::tray::rebuild(&app);
    let _ = app.emit("state-changed", ());
    // 导入后后台刷新额度
    let app2 = app.clone();
    tauri::async_runtime::spawn(async move {
        refresh_all(&app2).await;
    });
    Ok(result)
}

#[tauri::command]
pub async fn refresh_quota(app: AppHandle, id: Option<String>) -> Result<(), String> {
    match id {
        Some(id) => refresh_one(&app, &id).await,
        None => refresh_all(&app).await,
    }
    crate::tray::rebuild(&app);
    Ok(())
}

#[tauri::command]
pub fn open_settings_cmd(app: AppHandle) {
    open_settings(&app);
}

#[tauri::command]
pub fn get_float_state(app: AppHandle) -> crate::float::FloatState {
    crate::float::FloatState {
        open: crate::float::is_open(&app),
        tool: crate::float::get_tool(&app),
    }
}

#[tauri::command]
pub fn toggle_float_widget(app: AppHandle, tool: Option<String>) -> bool {
    crate::float::toggle(&app, tool)
}

#[tauri::command]
pub fn set_float_tool(app: AppHandle, tool: String) {
    crate::float::set_tool(&app, &tool);
}

#[tauri::command]
pub fn resize_float_widget(app: AppHandle, width: f64, height: f64) {
    crate::float::resize(&app, width, height);
}

#[tauri::command]
pub fn show_float_menu(app: AppHandle) -> Result<(), String> {
    crate::float::show_menu(&app).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_usage_report(
    app: AppHandle,
    start: i64,
    end: i64,
    privacy: Option<bool>,
) -> Result<crate::usage::UsageReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut rep = crate::usage::report(&state.db, start, end).map_err(|e| e.to_string())?;
        if privacy == Some(true) {
            for acc in &mut rep.accounts {
                acc.name = crate::privacy::mask_label(&acc.name, true);
            }
        }
        Ok(rep)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 主界面 token 列：按账号的 24h/7d/30d 用量与最近速度
#[tauri::command]
pub fn get_token_stats(state: tauri::State<AppState>) -> Vec<crate::monitor::AccountTokenStats> {
    crate::monitor::token_stats(&state.db)
}

#[tauri::command]
pub fn get_warmup_status(state: tauri::State<AppState>) -> crate::warmup::WarmupStatus {
    crate::warmup::status(&state.db)
}

#[tauri::command]
pub fn set_warmup_account(
    state: tauri::State<AppState>,
    id: String,
    on: bool,
) -> Result<(), String> {
    crate::warmup::set_account(&state.db, &id, on).map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub fn set_warmup_time(state: tauri::State<AppState>, time: String) -> Result<(), String> {
    crate::warmup::set_time(&state.db, &time).map_err(|e| format!("{e:#}"))
}

/// 立即跑一轮预热（后台执行，进度经 state-changed 事件通知）
#[tauri::command]
pub fn run_warmup_now(app: AppHandle) {
    tauri::async_runtime::spawn(async move { crate::warmup::run(&app).await });
}

/// 自动检测降智；id 为空则依次检测所有 ChatGPT 账号。返回结果摘要
#[tauri::command]
pub async fn test_iq(app: AppHandle, id: Option<String>) -> Result<String, String> {
    let state = app.state::<AppState>();
    let ids: Vec<(String, String)> = match id {
        Some(id) => {
            let name = state.db.get_profile(&id).map_err(|e| e.to_string())?.name;
            vec![(id, name)]
        }
        None => state
            .db
            .list_profiles(Some("codex"))
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|p| p.kind == "oauth_chatgpt")
            .map(|p| (p.id, p.name))
            .collect(),
    };
    let (mut dumb, mut fine, mut failed) = (Vec::new(), 0, Vec::new());
    for (id, name) in &ids {
        match crate::iq::test(&state.db, &state.client, id).await {
            Ok(m) if m.dumb => dumb.push(name.clone()),
            Ok(_) => fine += 1,
            Err(e) => failed.push(format!("{name}（{e:#}）")),
        }
    }
    let mut s = format!("检测完成：正常 {fine}，降智 {}", dumb.len());
    if !dumb.is_empty() {
        s.push_str(&format!("（{}）", dumb.join("、")));
    }
    if !failed.is_empty() {
        s.push_str(&format!("；失败：{}", failed.join("；")));
    }
    let _ = app.emit("state-changed", ());
    Ok(s)
}

/// 登录完成后的入库：传了 profile_id 就原地更新该账号的 token（重新登录），
/// 否则按「类型 + 名称」upsert（新登录）
fn persist_login(
    app: &AppHandle,
    profile: &Profile,
    profile_id: Option<String>,
) -> Result<String, String> {
    let state = app.state::<AppState>();
    match profile_id {
        Some(id) => {
            state
                .db
                .update_payload(&id, &profile.payload)
                .map_err(|e| e.to_string())?;
            Ok(id)
        }
        None => state.db.upsert_profile(profile).map_err(|e| e.to_string()),
    }
}

/// Google 账号登录（浏览器授权；profile_id 存在 = 重新登录该账号，原地更新 token）
#[tauri::command]
pub async fn login_google(app: AppHandle, profile_id: Option<String>) -> Result<String, String> {
    let profile = {
        let state = app.state::<AppState>();
        crate::oauth::google_login(&state.client, &state.login)
            .await
            .map_err(|e| format!("{e:#}"))?
    };
    let name = profile.name.clone();
    let id = persist_login(&app, &profile, profile_id)?;
    refresh_one(&app, &id).await;
    crate::tray::rebuild(&app);
    let _ = app.emit("state-changed", ());
    Ok(name)
}

/// ChatGPT 账号登录（浏览器授权；profile_id 存在 = 重新登录该账号，原地更新 token）
#[tauri::command]
pub async fn login_chatgpt(app: AppHandle, profile_id: Option<String>) -> Result<String, String> {
    let profile = {
        let state = app.state::<AppState>();
        crate::oauth::chatgpt_login(&state.client, &state.login)
            .await
            .map_err(|e| format!("{e:#}"))?
    };
    let name = profile.name.clone();
    let id = persist_login(&app, &profile, profile_id)?;
    refresh_one(&app, &id).await;
    crate::tray::rebuild(&app);
    let _ = app.emit("state-changed", ());
    Ok(name)
}

/// 取消当前等待中的浏览器 OAuth 登录
#[tauri::command]
pub async fn cancel_login(app: AppHandle) -> Result<bool, String> {
    let state = app.state::<AppState>();
    Ok(state.login.cancel_active().await)
}

/// 保存当前 Claude Code 官方登录态为可切换账号（需先在终端运行 claude 并完成 /login；
/// profile_id 存在 = 原地更新该账号的凭据）
#[tauri::command]
pub async fn capture_claude_login(
    app: AppHandle,
    profile_id: Option<String>,
) -> Result<String, String> {
    let (email, payload) =
        crate::switcher::snapshot_claude_login().map_err(|e| format!("{e:#}"))?;
    let profile = Profile {
        id: String::new(),
        tool: "claude".to_string(),
        name: email.clone(),
        kind: "oauth_claude".to_string(),
        payload,
        base_url: None,
        is_active: false,
        sort_index: 0,
    };
    let id = persist_login(&app, &profile, profile_id)?;
    refresh_one(&app, &id).await;
    crate::tray::rebuild(&app);
    let _ = app.emit("state-changed", ());
    Ok(email)
}
