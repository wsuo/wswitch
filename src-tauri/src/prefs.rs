use crate::db::Db;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

const KEY_STATUSBAR_CONFIG: &str = "statusbar_config";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct StatusbarConfig {
    pub icon_style: String,
    pub title_mode: String,
    pub window: String,
    pub privacy: bool,
    pub alert_enabled: bool,
    pub alert_threshold: i32,
    pub auto_switch: bool,
    pub auto_delay: i32,
}

impl Default for StatusbarConfig {
    fn default() -> Self {
        Self {
            icon_style: "bars".to_string(),
            title_mode: "lowest".to_string(),
            window: "min".to_string(),
            privacy: false,
            alert_enabled: true,
            alert_threshold: 10,
            auto_switch: false,
            auto_delay: 8,
        }
    }
}

impl StatusbarConfig {
    pub fn clamped(mut self) -> Self {
        if !matches!(self.icon_style.as_str(), "bars" | "columns" | "minimal") {
            self.icon_style = "bars".to_string();
        }
        if !matches!(
            self.title_mode.as_str(),
            "off" | "lowest" | "all" | "codex" | "claude" | "google"
        ) {
            self.title_mode = "lowest".to_string();
        }
        if !matches!(self.window.as_str(), "5h" | "7d" | "min") {
            self.window = "min".to_string();
        }
        self.alert_threshold = self.alert_threshold.clamp(1, 50);
        self.auto_delay = self.auto_delay.clamp(3, 60);
        self
    }
}

pub fn load(db: &Db) -> StatusbarConfig {
    db.get_setting(KEY_STATUSBAR_CONFIG)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<StatusbarConfig>(&raw).ok())
        .map(StatusbarConfig::clamped)
        .unwrap_or_default()
}

pub fn save(db: &Db, cfg: &StatusbarConfig) -> anyhow::Result<StatusbarConfig> {
    let clean = cfg.clone().clamped();
    let json = serde_json::to_string(&clean)?;
    db.set_setting(KEY_STATUSBAR_CONFIG, &json)?;
    Ok(clean)
}

#[tauri::command]
pub fn get_statusbar_config(state: State<crate::AppState>) -> StatusbarConfig {
    load(&state.db)
}

#[tauri::command]
pub fn set_statusbar_config(app: AppHandle, cfg: StatusbarConfig) -> Result<StatusbarConfig, String> {
    let state = app.state::<crate::AppState>();
    let saved = save(&state.db, &cfg).map_err(|e| e.to_string())?;
    let _ = app.emit("state-changed", ());
    crate::tray::rebuild(&app);
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db(tag: &str) -> Db {
        let dir =
            std::env::temp_dir().join(format!("wswitch-prefstest-{}-{}", tag, uuid::Uuid::new_v4()));
        Db::open_path(dir.join("t.db")).unwrap()
    }

    #[test]
    fn default_values_match_spec() {
        let cfg = StatusbarConfig::default();
        assert_eq!(cfg.icon_style, "bars");
        assert_eq!(cfg.title_mode, "lowest");
        assert_eq!(cfg.window, "min");
        assert!(!cfg.privacy);
        assert!(cfg.alert_enabled);
        assert_eq!(cfg.alert_threshold, 10);
        assert!(!cfg.auto_switch);
        assert_eq!(cfg.auto_delay, 8);
    }

    #[test]
    fn load_save_and_clamping_work() {
        let db = test_db("roundtrip");
        assert_eq!(load(&db), StatusbarConfig::default());

        let dirty = StatusbarConfig {
            icon_style: "bogus".into(),
            title_mode: "unknown".into(),
            window: "1y".into(),
            privacy: true,
            alert_enabled: false,
            alert_threshold: 999,
            auto_switch: true,
            auto_delay: 1,
        };
        let saved = save(&db, &dirty).unwrap();
        assert_eq!(saved.icon_style, "bars");
        assert_eq!(saved.title_mode, "lowest");
        assert_eq!(saved.window, "min");
        assert!(saved.privacy);
        assert!(!saved.alert_enabled);
        assert_eq!(saved.alert_threshold, 50);
        assert!(saved.auto_switch);
        assert_eq!(saved.auto_delay, 3);

        let loaded = load(&db);
        assert_eq!(loaded, saved);

        db.set_setting(KEY_STATUSBAR_CONFIG, "{invalid-json").unwrap();
        assert_eq!(load(&db), StatusbarConfig::default());

        db.set_setting(KEY_STATUSBAR_CONFIG, r#"{"alert_threshold":0,"auto_delay":100}"#)
            .unwrap();
        let partial = load(&db);
        assert_eq!(partial.alert_threshold, 1);
        assert_eq!(partial.auto_delay, 60);
        assert_eq!(partial.window, "min");
    }
}
