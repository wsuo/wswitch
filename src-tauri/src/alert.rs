use crate::db::Db;
use crate::prefs::StatusbarConfig;
use crate::quota_view::TraySnapshot;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const KEY_ALERT_DISMISSED: &str = "alert_dismissed";
const MAX_ALERT_ITEMS: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AlertItem {
    pub fingerprint: String,
    pub tool: String,
    pub tool_label: String,
    pub account_id: String,
    pub account_name: String,
    pub remaining_5h: f64,
    pub reset_at: Option<i64>,
    pub pick_id: Option<String>,
    pub pick_name: Option<String>,
    pub pick_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertState {
    pub items: Vec<AlertItem>,
    pub auto_switch: bool,
    pub auto_delay: i32,
    pub deadline_ms: Option<i64>,
    pub is_preview: bool,
}

pub fn make_fingerprint(tool: &str, account_id: &str, reset_at: Option<i64>) -> String {
    format!("{tool}|{account_id}|{}", reset_at.unwrap_or(0) / 600)
}

pub fn evaluate(
    snap: &TraySnapshot,
    cfg: &StatusbarConfig,
    dismissed: &HashSet<String>,
) -> Vec<AlertItem> {
    if !cfg.alert_enabled {
        return Vec::new();
    }
    let threshold = f64::from(cfg.alert_threshold.clamp(1, 50));
    let mut items = Vec::new();

    for tool_snap in &snap.tools {
        let Some(active) = &tool_snap.active else {
            continue;
        };
        if active.stale {
            continue;
        }
        let Some(five_h) = &active.five_h else {
            continue;
        };
        if five_h.remaining > threshold {
            continue;
        }
        let Some(pick) = &tool_snap.pick else {
            continue;
        };
        if pick.five_h.is_none() {
            continue;
        }
        let Some(pick_pct) = pick.effective_pct else {
            continue;
        };
        if pick_pct <= threshold {
            continue;
        }
        let fingerprint = make_fingerprint(&tool_snap.tool, &active.id, five_h.reset_at);
        if dismissed.contains(&fingerprint) {
            continue;
        }
        items.push(AlertItem {
            fingerprint,
            tool: tool_snap.tool.clone(),
            tool_label: tool_snap.label.clone(),
            account_id: active.id.clone(),
            account_name: active.name.clone(),
            remaining_5h: five_h.remaining,
            reset_at: five_h.reset_at,
            pick_id: Some(pick.id.clone()),
            pick_name: Some(pick.name.clone()),
            pick_pct: Some(pick_pct),
        });
    }

    items.sort_by(|a, b| a.remaining_5h.total_cmp(&b.remaining_5h));
    items.truncate(MAX_ALERT_ITEMS);
    items
}

pub fn load_dismissed(db: &Db) -> HashSet<String> {
    db.get_setting(KEY_ALERT_DISMISSED)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .map(|list| list.into_iter().collect())
        .unwrap_or_default()
}

pub fn save_dismissed(db: &Db, dismissed: &HashSet<String>) {
    let mut items: Vec<&String> = dismissed.iter().collect();
    items.sort();
    if let Ok(json) = serde_json::to_string(&items) {
        let _ = db.set_setting(KEY_ALERT_DISMISSED, &json);
    }
}

pub fn prune_dismissed(
    dismissed: &mut HashSet<String>,
    snap: &TraySnapshot,
    cfg: &StatusbarConfig,
    now: i64,
) -> bool {
    let threshold = f64::from(cfg.alert_threshold.clamp(1, 50));
    let before = dismissed.len();

    dismissed.retain(|fp| {
        let mut parts = fp.split('|');
        let (Some(tool), Some(account_id), Some(bucket_str), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let Ok(bucket) = bucket_str.parse::<i64>() else {
            return false;
        };

        if bucket > 0 && (bucket + 1) * 600 <= now {
            return false;
        }

        let Some(tool_snap) = snap.tools.iter().find(|t| t.tool == tool) else {
            return true;
        };

        if let Some(acct) = tool_snap.accounts.iter().find(|a| a.id == account_id) {
            if !acct.stale {
                if let Some(five_h) = &acct.five_h {
                    if five_h.remaining > threshold {
                        return false;
                    }
                    if let Some(reset_at) = five_h.reset_at {
                        if reset_at <= now {
                            return false;
                        }
                        if bucket > 0 && reset_at / 600 != bucket {
                            return false;
                        }
                    }
                }
            }
            return true;
        }

        if let Some(active) = &tool_snap.active {
            if !active.stale
                && active
                    .five_h
                    .as_ref()
                    .is_some_and(|q| q.remaining > threshold)
            {
                return false;
            }
        }
        true
    });

    dismissed.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota_view::{AccountCard, ToolSnapshot, WindowQuota};

    fn test_db(tag: &str) -> Db {
        let dir =
            std::env::temp_dir().join(format!("wswitch-alerttest-{}-{}", tag, uuid::Uuid::new_v4()));
        Db::open_path(dir.join("t.db")).unwrap()
    }

    fn mk_card(
        id: &str,
        tool: &str,
        active: bool,
        five_h: Option<f64>,
        effective: Option<f64>,
        reset_at: Option<i64>,
        stale: bool,
    ) -> AccountCard {
        AccountCard {
            id: id.into(),
            tool: tool.into(),
            name: format!("{id}@example.com"),
            kind_label: "ChatGPT".into(),
            is_active: active,
            sort_index: 0,
            five_h: five_h.map(|r| WindowQuota {
                remaining: r,
                reset_at,
            }),
            weekly: None,
            display_pct: effective,
            effective_pct: effective,
            summary: String::new(),
            error: None,
            fetched_at: Some(1_800_000_000),
            stale,
            dumb: false,
        }
    }

    fn mk_snap(tools: Vec<ToolSnapshot>) -> TraySnapshot {
        TraySnapshot {
            tools,
            config: StatusbarConfig::default(),
            platform: "macos".into(),
        }
    }

    #[test]
    fn evaluate_respects_enabled_threshold_stale_pick_dismissed_and_sort_cap() {
        let reset = Some(1_800_003_600);
        let mk_tool = |tool: &str, label: &str, rem: f64, pick_eff: Option<f64>| {
            let active = mk_card(&format!("{tool}-a"), tool, true, Some(rem), Some(rem), reset, false);
            let pick = pick_eff.map(|p| {
                mk_card(&format!("{tool}-b"), tool, false, Some(p), Some(p), reset, false)
            });
            let mut accounts = vec![active.clone()];
            if let Some(pk) = &pick {
                accounts.push(pk.clone());
            }
            ToolSnapshot {
                tool: tool.into(),
                label: label.into(),
                active: Some(active),
                accounts,
                pick,
            }
        };

        let snap = mk_snap(vec![
            mk_tool("codex", "Codex", 8.0, Some(88.0)),
            mk_tool("claude", "Claude", 3.0, Some(75.0)),
            mk_tool("google", "Antigravity", 10.0, Some(60.0)),
            mk_tool("extra", "Extra", 1.0, Some(50.0)),
        ]);

        let cfg = StatusbarConfig {
            alert_enabled: true,
            alert_threshold: 10,
            ..StatusbarConfig::default()
        };

        let items = evaluate(&snap, &cfg, &HashSet::new());
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].tool, "extra");
        assert_eq!(items[1].tool, "claude");
        assert_eq!(items[2].tool, "codex");
        assert_eq!(items[2].fingerprint, "codex|codex-a|3000006");

        // Disabled -> empty
        let off = StatusbarConfig {
            alert_enabled: false,
            ..cfg.clone()
        };
        assert!(evaluate(&snap, &off, &HashSet::new()).is_empty());

        // Dismissed hides matching tool
        let mut dismissed = HashSet::new();
        dismissed.insert("extra|extra-a|3000006".to_string());
        let after_dismiss = evaluate(&snap, &cfg, &dismissed);
        assert_eq!(after_dismiss.len(), 3);
        assert_eq!(after_dismiss[0].tool, "claude");
        assert_eq!(after_dismiss[2].tool, "google");

        // Stale active or pick <= threshold or pick without 5h are skipped
        let mut stale_snap = snap.clone();
        stale_snap.tools[0].active.as_mut().unwrap().stale = true;
        stale_snap.tools[1].pick.as_mut().unwrap().effective_pct = Some(10.0);
        stale_snap.tools[2].pick.as_mut().unwrap().five_h = None;
        let filtered = evaluate(&stale_snap, &cfg, &dismissed);
        assert!(filtered.is_empty());
    }

    #[test]
    fn dismissed_persistence_and_pruning() {
        let db = test_db("dismissed");
        assert!(load_dismissed(&db).is_empty());

        let reset = 1_800_003_600;
        let fp_recovered = make_fingerprint("codex", "cx-1", Some(reset));
        let fp_still_low = make_fingerprint("claude", "cl-1", Some(reset));
        let fp_expired = make_fingerprint("google", "gg-1", Some(1_799_990_000));

        let mut set = HashSet::new();
        set.insert(fp_recovered.clone());
        set.insert(fp_still_low.clone());
        set.insert(fp_expired.clone());
        save_dismissed(&db, &set);

        let mut loaded = load_dismissed(&db);
        assert_eq!(loaded, set);

        let snap = mk_snap(vec![
            ToolSnapshot {
                tool: "codex".into(),
                label: "Codex".into(),
                active: Some(mk_card("cx-1", "codex", true, Some(80.0), Some(80.0), Some(reset), false)),
                accounts: vec![mk_card("cx-1", "codex", true, Some(80.0), Some(80.0), Some(reset), false)],
                pick: None,
            },
            ToolSnapshot {
                tool: "claude".into(),
                label: "Claude".into(),
                active: Some(mk_card("cl-1", "claude", true, Some(5.0), Some(5.0), Some(reset), false)),
                accounts: vec![mk_card("cl-1", "claude", true, Some(5.0), Some(5.0), Some(reset), false)],
                pick: None,
            },
        ]);

        let cfg = StatusbarConfig::default();
        let changed = prune_dismissed(&mut loaded, &snap, &cfg, 1_800_000_000);
        assert!(changed);
        assert!(!loaded.contains(&fp_recovered));
        assert!(!loaded.contains(&fp_expired));
        assert!(loaded.contains(&fp_still_low));

        // Once reset_at itself passes (even before next 600s bucket boundary), prune removes it
        let changed2 = prune_dismissed(&mut loaded, &snap, &cfg, reset);
        assert!(changed2);
        assert!(loaded.is_empty());
    }
}
