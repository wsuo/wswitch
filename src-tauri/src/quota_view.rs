use crate::db::Db;
use crate::models::{now_ts, Profile, TOOLS};
use crate::prefs::StatusbarConfig;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Manager};

const STALE_AFTER_SECS: i64 = 900;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WindowQuota {
    pub remaining: f64,
    pub reset_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QuotaWindows {
    pub five_h: Option<WindowQuota>,
    pub weekly: Option<WindowQuota>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountCard {
    pub id: String,
    pub tool: String,
    pub name: String,
    pub kind_label: String,
    pub is_active: bool,
    pub sort_index: i64,
    pub five_h: Option<WindowQuota>,
    pub weekly: Option<WindowQuota>,
    pub display_pct: Option<f64>,
    pub effective_pct: Option<f64>,
    pub summary: String,
    pub error: Option<String>,
    pub fetched_at: Option<i64>,
    pub stale: bool,
    pub dumb: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSnapshot {
    pub tool: String,
    pub label: String,
    pub active: Option<AccountCard>,
    pub accounts: Vec<AccountCard>,
    pub pick: Option<AccountCard>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraySnapshot {
    pub tools: Vec<ToolSnapshot>,
    pub config: StatusbarConfig,
    pub platform: String,
}

static SWITCHING_TOOLS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn switching_set() -> &'static Mutex<HashSet<String>> {
    SWITCHING_TOOLS.get_or_init(|| Mutex::new(HashSet::new()))
}

pub struct SwitchGuard {
    tool: String,
}

impl Drop for SwitchGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = switching_set().lock() {
            set.remove(&self.tool);
        }
    }
}

pub fn try_lock_tool(tool: &str) -> Option<SwitchGuard> {
    let mut set = switching_set().lock().ok()?;
    if !set.insert(tool.to_string()) {
        return None;
    }
    Some(SwitchGuard {
        tool: tool.to_string(),
    })
}

pub fn is_switching(tool: &str) -> bool {
    switching_set()
        .lock()
        .map(|set| set.contains(tool))
        .unwrap_or(false)
}

fn parse_rfc3339(val: Option<&Value>) -> Option<i64> {
    val.and_then(|v| v.as_str())
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp())
}

fn parse_codex_window(w: &Value, fetched_at: i64) -> Option<WindowQuota> {
    let used = w.get("used_percent").and_then(|v| v.as_f64())?;
    let remaining = (100.0 - used).clamp(0.0, 100.0);
    let reset_at = w.get("reset_at").and_then(|v| v.as_i64()).or_else(|| {
        w.get("reset_after_seconds")
            .and_then(|v| v.as_i64())
            .map(|d| fetched_at + d)
    });
    Some(WindowQuota {
        remaining,
        reset_at,
    })
}

fn parse_claude_window(w: &Value) -> Option<WindowQuota> {
    let u = w.get("utilization").and_then(|v| v.as_f64())?;
    let remaining = (100.0 - u).clamp(0.0, 100.0);
    let reset_at = parse_rfc3339(w.get("resets_at"));
    Some(WindowQuota {
        remaining,
        reset_at,
    })
}

fn parse_google_bucket(b: &Value) -> Option<WindowQuota> {
    let frac = match b.get("remainingFraction").and_then(|v| v.as_f64()) {
        Some(f) => f,
        None if b.get("resetTime").and_then(|v| v.as_str()).is_some() => 0.0,
        None => return None,
    };
    let remaining = (frac * 100.0).clamp(0.0, 100.0);
    let reset_at = parse_rfc3339(b.get("resetTime"));
    Some(WindowQuota {
        remaining,
        reset_at,
    })
}

pub fn extract_windows(detail: &Value, fetched_at: i64) -> QuotaWindows {
    if let Some(rl) = detail.get("rate_limit").filter(|v| v.is_object()) {
        let mut five_h = None;
        let mut weekly = None;
        for (slot_key, is_primary) in [("primary_window", true), ("secondary_window", false)] {
            let Some(w) = rl.get(slot_key).filter(|v| v.is_object()) else {
                continue;
            };
            let Some(wq) = parse_codex_window(w, fetched_at) else {
                continue;
            };
            let secs = w.get("limit_window_seconds").and_then(|v| v.as_i64());
            match secs {
                Some(s) if s <= 21_600 => {
                    if five_h.is_none() {
                        five_h = Some(wq);
                    }
                }
                Some(s) if s >= 259_200 => {
                    if weekly.is_none() {
                        weekly = Some(wq);
                    }
                }
                _ => {
                    if is_primary {
                        if five_h.is_none() {
                            five_h = Some(wq);
                        }
                    } else if weekly.is_none() {
                        weekly = Some(wq);
                    }
                }
            }
        }
        return QuotaWindows { five_h, weekly };
    }

    if detail.get("five_hour").is_some_and(|v| v.is_object())
        || detail.get("seven_day").is_some_and(|v| v.is_object())
    {
        return QuotaWindows {
            five_h: detail.get("five_hour").and_then(parse_claude_window),
            weekly: detail.get("seven_day").and_then(parse_claude_window),
        };
    }

    if let Some(buckets) = crate::quota::google::gemini_buckets(detail) {
        let find = |win: &str| {
            buckets.iter().find(|b| {
                b.get("window").and_then(|v| v.as_str()) == Some(win)
                    || b.get("bucketId")
                        .and_then(|v| v.as_str())
                        .is_some_and(|i| i.ends_with(win))
            })
        };
        return QuotaWindows {
            five_h: find("5h").and_then(parse_google_bucket),
            weekly: find("weekly").and_then(parse_google_bucket),
        };
    }

    QuotaWindows {
        five_h: None,
        weekly: None,
    }
}

pub fn is_stale(fetched_at: Option<i64>, error: Option<&str>, now: i64) -> bool {
    error.is_some() || fetched_at.map_or(true, |ts| now - ts > STALE_AFTER_SECS)
}

pub fn compute_effective_pct(w: &QuotaWindows) -> Option<f64> {
    match (&w.five_h, &w.weekly) {
        (Some(f), Some(wk)) => Some(f.remaining.min(wk.remaining)),
        (Some(f), None) => Some(f.remaining),
        (None, Some(wk)) => Some(wk.remaining),
        (None, None) => None,
    }
}

pub fn compute_display_pct(w: &QuotaWindows, window: &str) -> Option<f64> {
    match window {
        "5h" => w
            .five_h
            .as_ref()
            .map(|q| q.remaining)
            .or_else(|| w.weekly.as_ref().map(|q| q.remaining)),
        "7d" => w
            .weekly
            .as_ref()
            .map(|q| q.remaining)
            .or_else(|| w.five_h.as_ref().map(|q| q.remaining)),
        _ => compute_effective_pct(w),
    }
}

fn kind_label(p: &Profile) -> String {
    match p.kind.as_str() {
        "oauth_google" => p
            .payload
            .get("plan")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Google")
            .to_string(),
        "oauth_chatgpt" => "ChatGPT".to_string(),
        "oauth_claude" => "Claude 订阅".to_string(),
        "api_key" => "API Key".to_string(),
        other => other.to_string(),
    }
}

pub fn build_snapshot_at(db: &Db, sync_disk: bool, now: i64) -> TraySnapshot {
    if sync_disk {
        crate::switcher::sync_active_from_disk(db);
    }
    let cfg = crate::prefs::load(db);
    let profiles = db.list_profiles(None).unwrap_or_default();
    let quota_rows = db.list_quota_rows().unwrap_or_default();

    let tools = TOOLS
        .iter()
        .map(|(tool, label)| {
            let accounts: Vec<AccountCard> = profiles
                .iter()
                .filter(|p| p.tool == *tool)
                .map(|p| {
                    let qrow = quota_rows.get(&p.id);
                    let fetched_at = qrow.map(|r| r.fetched_at);
                    let error = qrow.and_then(|r| r.error.clone());
                    let summary = qrow.map(|r| r.summary.clone()).unwrap_or_default();
                    let stale = is_stale(fetched_at, error.as_deref(), now);
                    let windows = qrow
                        .map(|r| extract_windows(&r.detail, r.fetched_at))
                        .unwrap_or(QuotaWindows {
                            five_h: None,
                            weekly: None,
                        });
                    let effective_pct = compute_effective_pct(&windows);
                    let display_pct = compute_display_pct(&windows, &cfg.window);
                    let dumb = if *tool == "codex" {
                        crate::iq::get(db, &p.id).is_some_and(|m| m.dumb)
                    } else {
                        false
                    };
                    AccountCard {
                        id: p.id.clone(),
                        tool: p.tool.clone(),
                        name: crate::privacy::mask_label(&p.name, cfg.privacy),
                        kind_label: kind_label(p),
                        is_active: p.is_active,
                        sort_index: p.sort_index,
                        five_h: windows.five_h,
                        weekly: windows.weekly,
                        display_pct,
                        effective_pct,
                        summary,
                        error,
                        fetched_at,
                        stale,
                        dumb,
                    }
                })
                .collect();

            let active = accounts.iter().find(|a| a.is_active).cloned();
            let pick = smart_pick(&accounts).cloned();

            ToolSnapshot {
                tool: (*tool).to_string(),
                label: (*label).to_string(),
                active,
                accounts,
                pick,
            }
        })
        .collect();

    TraySnapshot {
        tools,
        config: cfg,
        platform: std::env::consts::OS.to_string(),
    }
}

pub fn build_snapshot(db: &Db, sync_disk: bool) -> TraySnapshot {
    build_snapshot_at(db, sync_disk, now_ts())
}

pub fn smart_pick<'a>(accounts: &'a [AccountCard]) -> Option<&'a AccountCard> {
    accounts
        .iter()
        .filter(|c| {
            !c.is_active
                && !c.stale
                && c.effective_pct.is_some()
                && (c.tool != "codex" || !c.dumb)
        })
        .min_by(|a, b| {
            let pa = a.effective_pct.unwrap_or(0.0);
            let pb = b.effective_pct.unwrap_or(0.0);
            pb.total_cmp(&pa).then_with(|| a.sort_index.cmp(&b.sort_index))
        })
}

#[tauri::command]
pub fn get_tray_snapshot(app: AppHandle) -> Result<TraySnapshot, String> {
    let state = app.state::<crate::AppState>();
    Ok(build_snapshot(&state.db, true))
}

#[tauri::command]
pub async fn smart_switch(app: AppHandle, tool: String) -> Result<String, String> {
    let guard = try_lock_tool(&tool).ok_or_else(|| format!("{tool} 正在切换中"))?;
    let (pick_id, pick_name) = {
        let state = app.state::<crate::AppState>();
        let snap = build_snapshot(&state.db, true);
        let tool_snap = snap
            .tools
            .into_iter()
            .find(|t| t.tool == tool)
            .ok_or_else(|| format!("未知工具: {tool}"))?;
        let pick = tool_snap
            .pick
            .ok_or_else(|| format!("{} 没有可切换的备用账号", tool_snap.label))?;
        (pick.id, pick.name)
    };
    crate::commands::do_switch_with_guard(&app, &pick_id, guard)
        .await
        .map_err(|e| format!("{e:#}"))?;
    Ok(pick_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn test_db(tag: &str) -> Db {
        let dir =
            std::env::temp_dir().join(format!("wswitch-qvtest-{}-{}", tag, uuid::Uuid::new_v4()));
        Db::open_path(dir.join("t.db")).unwrap()
    }

    fn card(
        id: &str,
        tool: &str,
        is_active: bool,
        sort_index: i64,
        effective_pct: Option<f64>,
        stale: bool,
        dumb: bool,
    ) -> AccountCard {
        let five_h = effective_pct.map(|p| WindowQuota {
            remaining: p,
            reset_at: Some(1_800_003_600),
        });
        AccountCard {
            id: id.into(),
            tool: tool.into(),
            name: id.into(),
            kind_label: "ChatGPT".into(),
            is_active,
            sort_index,
            five_h,
            weekly: None,
            display_pct: effective_pct,
            effective_pct,
            summary: String::new(),
            error: None,
            fetched_at: Some(1_800_000_000),
            stale,
            dumb,
        }
    }

    #[test]
    fn extract_codex_windows_with_and_without_limit_window_seconds() {
        let fetched_at = 1_800_000_000;
        let detail = json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 38.5,
                    "limit_window_seconds": 18000,
                    "reset_after_seconds": 3600
                },
                "secondary_window": {
                    "used_percent": 12.0,
                    "limit_window_seconds": 604800,
                    "reset_at": 1_800_500_000
                }
            }
        });
        let w = extract_windows(&detail, fetched_at);
        assert_eq!(
            w.five_h,
            Some(WindowQuota {
                remaining: 61.5,
                reset_at: Some(fetched_at + 3600),
            })
        );
        assert_eq!(
            w.weekly,
            Some(WindowQuota {
                remaining: 88.0,
                reset_at: Some(1_800_500_000),
            })
        );

        // Weekly-only plan in primary_window (limit_window_seconds >= 3d)
        let weekly_only = json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 110.0,
                    "limit_window_seconds": 604800,
                    "reset_after_seconds": 7200
                }
            }
        });
        let w2 = extract_windows(&weekly_only, fetched_at);
        assert_eq!(w2.five_h, None);
        assert_eq!(
            w2.weekly,
            Some(WindowQuota {
                remaining: 0.0,
                reset_at: Some(fetched_at + 7200),
            })
        );

        // Fallback without limit_window_seconds: primary -> five_h, secondary -> weekly
        let fallback = json!({
            "rate_limit": {
                "primary_window": { "used_percent": 25.0, "reset_at": 1_800_001_000 },
                "secondary_window": { "used_percent": -5.0, "reset_after_seconds": 86400 }
            }
        });
        let w3 = extract_windows(&fallback, fetched_at);
        assert_eq!(
            w3.five_h,
            Some(WindowQuota {
                remaining: 75.0,
                reset_at: Some(1_800_001_000),
            })
        );
        assert_eq!(
            w3.weekly,
            Some(WindowQuota {
                remaining: 100.0,
                reset_at: Some(fetched_at + 86400),
            })
        );
    }

    #[test]
    fn extract_claude_and_google_windows() {
        let claude = json!({
            "five_hour": { "utilization": 36.0, "resets_at": "2027-01-15T12:00:00Z" },
            "seven_day": { "utilization": 20.0, "resets_at": "2027-01-20T00:00:00Z" }
        });
        let cw = extract_windows(&claude, 0);
        assert_eq!(
            cw.five_h,
            Some(WindowQuota {
                remaining: 64.0,
                reset_at: Some(1_800_014_400),
            })
        );
        assert_eq!(
            cw.weekly,
            Some(WindowQuota {
                remaining: 80.0,
                reset_at: Some(1_800_403_200),
            })
        );

        let google = json!({
            "groups": [
                {"displayName": "Claude and GPT models", "buckets": [
                    {"bucketId": "3p-5h", "window": "5h", "remainingFraction": 0.1, "resetTime": "2027-01-15T12:00:00Z"}
                ]},
                {"displayName": "Gemini Models", "buckets": [
                    {"bucketId": "gemini-weekly", "remainingFraction": 0.79, "resetTime": "2027-01-20T00:00:00Z"},
                    {"bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.666, "resetTime": "2027-01-15T12:00:00Z"}
                ]}
            ]
        });
        let gw = extract_windows(&google, 0);
        assert!((gw.five_h.as_ref().unwrap().remaining - 66.6).abs() < 1e-9);
        assert_eq!(gw.five_h.as_ref().unwrap().reset_at, Some(1_800_014_400));
        assert!((gw.weekly.as_ref().unwrap().remaining - 79.0).abs() < 1e-9);
        assert_eq!(gw.weekly.as_ref().unwrap().reset_at, Some(1_800_403_200));
    }

    #[test]
    fn stale_effective_and_display_pct_rules() {
        let now = 1_800_000_000;
        assert!(is_stale(None, None, now));
        assert!(is_stale(Some(now), Some("http 500"), now));
        assert!(is_stale(Some(now - 901), None, now));
        assert!(!is_stale(Some(now - 900), None, now));

        let w = QuotaWindows {
            five_h: Some(WindowQuota {
                remaining: 92.0,
                reset_at: None,
            }),
            weekly: Some(WindowQuota {
                remaining: 45.0,
                reset_at: None,
            }),
        };
        assert_eq!(compute_effective_pct(&w), Some(45.0));
        assert_eq!(compute_display_pct(&w, "5h"), Some(92.0));
        assert_eq!(compute_display_pct(&w, "7d"), Some(45.0));
        assert_eq!(compute_display_pct(&w, "min"), Some(45.0));
    }

    #[test]
    fn smart_pick_filters_and_sorts_correctly() {
        let accounts = vec![
            card("active", "codex", true, 0, Some(99.0), false, false),
            card("stale", "codex", false, 1, Some(95.0), true, false),
            card("dumb", "codex", false, 2, Some(90.0), false, true),
            card("no-quota", "codex", false, 3, None, false, false),
            card("tie-later", "codex", false, 5, Some(80.0), false, false),
            card("tie-earlier", "codex", false, 4, Some(80.0), false, false),
        ];
        let picked = smart_pick(&accounts).unwrap();
        assert_eq!(picked.id, "tie-earlier");

        // Non-codex ignores dumb flag
        let claude_accounts = vec![card("cl-1", "claude", false, 1, Some(70.0), false, true)];
        assert_eq!(smart_pick(&claude_accounts).unwrap().id, "cl-1");
    }

    #[test]
    fn switch_guard_prevents_concurrent_same_tool_and_releases_on_drop() {
        let tool_a = "test-guard-tool-a";
        let tool_b = "test-guard-tool-b";
        assert!(!is_switching(tool_a));
        assert!(!is_switching(tool_b));
        let g1 = try_lock_tool(tool_a);
        assert!(g1.is_some());
        assert!(is_switching(tool_a));
        assert!(try_lock_tool(tool_a).is_none());
        // Locking a different tool succeeds independently
        let g2 = try_lock_tool(tool_b);
        assert!(g2.is_some());
        assert!(is_switching(tool_b));
        drop(g1);
        assert!(!is_switching(tool_a));
        assert!(is_switching(tool_b));
        assert!(try_lock_tool(tool_a).is_some());
        drop(g2);
        assert!(!is_switching(tool_b));
    }

    #[test]
    fn build_snapshot_applies_privacy_mask_and_smart_pick() {
        let db = test_db("snapshot");
        crate::prefs::save(
            &db,
            &StatusbarConfig {
                privacy: true,
                window: "min".into(),
                ..StatusbarConfig::default()
            },
        )
        .unwrap();

        let p1 = Profile {
            id: "cx-1".into(),
            tool: "codex".into(),
            name: "alpha@gmail.com".into(),
            kind: "oauth_chatgpt".into(),
            payload: json!({}),
            base_url: None,
            is_active: true,
            sort_index: 1,
        };
        let p2 = Profile {
            id: "cx-2".into(),
            tool: "codex".into(),
            name: "beta@gmail.com".into(),
            kind: "oauth_chatgpt".into(),
            payload: json!({}),
            base_url: None,
            is_active: false,
            sort_index: 2,
        };
        db.upsert_profile(&p1).unwrap();
        db.upsert_profile(&p2).unwrap();
        db.set_quota(
            "cx-1",
            "5h-10%",
            &json!({"rate_limit": {"primary_window": {"used_percent": 90.0}}}),
            None,
        )
        .unwrap();
        db.set_quota(
            "cx-2",
            "5h-88%",
            &json!({"rate_limit": {"primary_window": {"used_percent": 12.0}}}),
            None,
        )
        .unwrap();

        let snap = build_snapshot(&db, false);
        let codex = snap.tools.iter().find(|t| t.tool == "codex").unwrap();
        assert_eq!(codex.active.as_ref().unwrap().name, "a***@g***.com");
        assert_eq!(codex.pick.as_ref().unwrap().id, "cx-2");
        assert_eq!(codex.pick.as_ref().unwrap().name, "b***@g***.com");
    }
}
