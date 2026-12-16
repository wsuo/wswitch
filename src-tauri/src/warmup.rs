//! 定时预热：每天固定时刻对每个勾选的 ChatGPT oauth 账号做一次降智探测（见 iq.rs），
//! 探测即真实问答，让各账号的 5h 额度窗口在同一时刻起算（例如 6:00 预热 → 11:00 重置，一天能吃满 4 个窗口）。

use crate::db::Db;
use crate::models::Profile;
use crate::AppState;
use anyhow::{bail, Context, Result};
use chrono::{Local, NaiveTime, Timelike};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Emitter, Manager};

const KEY_PREFIX: &str = "warmup:";
const KEY_TIME: &str = "warmup_time";
const KEY_LAST_DATE: &str = "warmup_last_date";
const KEY_LAST_AT: &str = "warmup_last_at";
const KEY_LAST_RESULT: &str = "warmup_last_result";
const DEFAULT_TIME: &str = "06:00";
/// 错过预约时刻（睡眠/关机）后，多久以内醒来仍补跑；再晚预热就失去意义
const CATCH_UP_SECS: i64 = 3 * 3600;

static RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Serialize)]
pub struct WarmupStatus {
    /// 勾选了预热的账号 id；为空即未启用
    pub ids: Vec<String>,
    pub time: String,
    pub running: bool,
    pub last_date: Option<String>,
    /// 上次预热的完整时间（YYYY-MM-DD HH:MM）
    pub last_at: Option<String>,
    pub last_result: Option<String>,
}

fn is_selected(db: &Db, id: &str) -> bool {
    db.get_setting(&format!("{KEY_PREFIX}{id}"))
        .ok()
        .flatten()
        .as_deref()
        == Some("1")
}

pub fn status(db: &Db) -> WarmupStatus {
    let ids = db
        .list_profiles(Some("codex"))
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.kind == "oauth_chatgpt" && is_selected(db, &p.id))
        .map(|p| p.id)
        .collect();
    WarmupStatus {
        ids,
        time: schedule_time(db).format("%H:%M").to_string(),
        running: RUNNING.load(Ordering::SeqCst),
        last_date: db.get_setting(KEY_LAST_DATE).ok().flatten(),
        last_at: db.get_setting(KEY_LAST_AT).ok().flatten(),
        last_result: db.get_setting(KEY_LAST_RESULT).ok().flatten(),
    }
}

pub fn set_account(db: &Db, id: &str, on: bool) -> Result<()> {
    db.set_setting(&format!("{KEY_PREFIX}{id}"), if on { "1" } else { "0" })
}

pub fn set_time(db: &Db, time: &str) -> Result<()> {
    NaiveTime::parse_from_str(time, "%H:%M").context("时间格式应为 HH:MM")?;
    db.set_setting(KEY_TIME, time)
}

fn schedule_time(db: &Db) -> NaiveTime {
    db.get_setting(KEY_TIME)
        .ok()
        .flatten()
        .and_then(|t| NaiveTime::parse_from_str(&t, "%H:%M").ok())
        .unwrap_or_else(|| NaiveTime::parse_from_str(DEFAULT_TIME, "%H:%M").unwrap())
}

/// 常驻调度线程：每 30 秒检查一次，今天还没跑且已过预约时刻（且没错过太久）就触发
pub fn spawn_scheduler(app: AppHandle) {
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(30));
        let due = {
            let state = app.state::<AppState>();
            let st = status(&state.db);
            let now = Local::now();
            let today = now.format("%Y-%m-%d").to_string();
            let overdue = now.time().num_seconds_from_midnight() as i64
                - schedule_time(&state.db).num_seconds_from_midnight() as i64;
            !st.ids.is_empty()
                && st.last_date.as_deref() != Some(today.as_str())
                && (0..=CATCH_UP_SECS).contains(&overdue)
        };
        if due {
            tauri::async_runtime::block_on(run(&app));
        }
    });
}

/// 执行一轮预热（定时触发与「立即预热」共用）。已有一轮在跑则直接返回
pub async fn run(app: &AppHandle) {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = app.emit("state-changed", ());
    let summary = match run_inner(app).await {
        Ok(s) => s,
        Err(e) => format!("预热失败：{e:#}"),
    };
    log::info!("{summary}");
    {
        let state = app.state::<AppState>();
        let _ = state
            .db
            .set_setting(KEY_LAST_DATE, &Local::now().format("%Y-%m-%d").to_string());
        let _ = state.db.set_setting(
            KEY_LAST_AT,
            &Local::now().format("%Y-%m-%d %H:%M").to_string(),
        );
        let _ = state.db.set_setting(KEY_LAST_RESULT, &summary);
    }
    RUNNING.store(false, Ordering::SeqCst);
    crate::commands::notify("wswitch", &summary);
    let _ = app.emit("state-changed", ());
}

/// 预热 = 对每个勾选账号做一次降智探测：探测本身就是一次真实问答，会开启该账号的 5h 窗口，
/// 同时刷新「智力」标记。直接用账号 token 请求，不切换账号、不重启 ChatGPT
async fn run_inner(app: &AppHandle) -> Result<String> {
    let state = app.state::<AppState>();
    let targets: Vec<Profile> = state
        .db
        .list_profiles(Some("codex"))?
        .into_iter()
        .filter(|p| p.kind == "oauth_chatgpt" && is_selected(&state.db, &p.id))
        .collect();
    if targets.is_empty() {
        bail!("没有勾选要预热的账号");
    }

    let (mut fine, mut dumb, mut failed) = (0, Vec::new(), Vec::new());
    for p in &targets {
        match crate::iq::test(&state.db, &state.client, &p.id).await {
            Ok(m) if m.dumb => dumb.push(p.name.clone()),
            Ok(_) => fine += 1,
            Err(e) => failed.push(format!("{}（{e:#}）", p.name)),
        }
        let _ = app.emit("state-changed", ());
    }

    let mut s = format!("预热 {} 个账号：正常 {fine}，降智 {}", targets.len() - failed.len(), dumb.len());
    if !dumb.is_empty() {
        s.push_str(&format!("（{}）", dumb.join("、")));
    }
    if !failed.is_empty() {
        s.push_str(&format!("；失败：{}", failed.join("；")));
    }
    Ok(s)
}
