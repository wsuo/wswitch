use crate::db::Db;
use crate::models::Profile;
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Serialize)]
pub struct ImportResult {
    pub imported: usize,
    pub updated: usize,
    pub skipped: usize,
    pub notes: Vec<String>,
}

/// 入口：按来源类型分发
pub fn import_file(db: &Db, source: &str, path: &str) -> Result<ImportResult> {
    match source {
        "cc-switch" => import_cc_switch(db, path),
        "codex-manager" => import_codex_manager(db, path),
        "sub2api" => import_sub2api(db, path),
        "antigravity" => import_antigravity(db, path),
        s => anyhow::bail!("未知来源: {s}"),
    }
}

// sync from: cc-switch SQLite 导出格式（providers 表）
fn import_cc_switch(db: &Db, path: &str) -> Result<ImportResult> {
    let sql = std::fs::read_to_string(path).context("读取导出文件失败")?;
    let mem = rusqlite::Connection::open_in_memory()?;
    mem.execute_batch(&sql)
        .context("解析 SQL 导出文件失败（不是有效的 cc-switch 导出？）")?;

    let mut stmt = mem.prepare(
        "SELECT id, app_type, name, settings_config, is_current, sort_index FROM providers",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, Option<i64>>(5)?,
        ))
    })?;

    let mut result = ImportResult {
        imported: 0,
        updated: 0,
        skipped: 0,
        notes: Vec::new(),
    };
    // 每个工具记录导出里标记为 current 的 profile id，最后统一 set_active，避免多 active
    let mut current_ids: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();

    for row in rows {
        let (_id, app_type, name, settings_config, is_current, sort_index) = row?;
        let tool = match app_type.as_str() {
            "claude" | "codex" | "gemini" => app_type.clone(),
            other => {
                result.skipped += 1;
                result
                    .notes
                    .push(format!("跳过 {name}（{other} 暂不支持）"));
                continue;
            }
        };
        let payload: Value = match serde_json::from_str(&settings_config) {
            Ok(v) => v,
            Err(_) => {
                result.skipped += 1;
                result.notes.push(format!("跳过 {name}（配置解析失败）"));
                continue;
            }
        };
        let kind = detect_kind(&tool, &payload);
        let base_url = extract_base_url(&tool, &payload);
        let existed = db
            .list_profiles(Some(&tool))?
            .iter()
            .any(|p| p.name == name);
        let id = db.upsert_profile(&Profile {
            id: String::new(),
            tool: tool.clone(),
            name,
            kind: kind.to_string(),
            payload,
            base_url,
            is_active: false,
            sort_index: sort_index.unwrap_or(0),
        })?;
        if is_current != 0 {
            current_ids.entry(tool).or_insert(id);
        }
        if existed {
            result.updated += 1;
        } else {
            result.imported += 1;
        }
    }
    for (tool, id) in current_ids {
        db.set_active(&tool, &id)?;
    }
    Ok(result)
}

fn detect_kind(tool: &str, payload: &Value) -> &'static str {
    if tool == "codex" {
        let auth = &payload["auth"];
        if auth.get("auth_mode").and_then(|v| v.as_str()) == Some("chatgpt")
            || auth.get("tokens").is_some()
        {
            return "oauth_chatgpt";
        }
    }
    "api_key"
}

fn extract_base_url(tool: &str, payload: &Value) -> Option<String> {
    match tool {
        "claude" => payload["env"]["ANTHROPIC_BASE_URL"]
            .as_str()
            .map(String::from),
        "gemini" => payload["env"]["GOOGLE_GEMINI_BASE_URL"]
            .as_str()
            .or_else(|| payload["env"]["GEMINI_BASE_URL"].as_str())
            .map(String::from),
        "codex" => {
            let config = payload["config"].as_str()?;
            let doc: toml::Value = toml::from_str(config).ok()?;
            doc.get("model_providers")?
                .get("custom")?
                .get("base_url")?
                .as_str()
                .map(String::from)
        }
        _ => None,
    }
}

// sync from: Codex-Manager accounts.json 导出格式 [{tokens, meta}]
fn import_codex_manager(db: &Db, path: &str) -> Result<ImportResult> {
    let text = std::fs::read_to_string(path).context("读取导出文件失败")?;
    let items: Vec<Value> =
        serde_json::from_str(&text).context("解析失败（不是有效的 Codex-Manager 导出？）")?;

    let mut result = ImportResult {
        imported: 0,
        updated: 0,
        skipped: 0,
        notes: Vec::new(),
    };
    for item in items {
        let meta = &item["meta"];
        let name = meta
            .get("label")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| "未命名账号".to_string());
        if item.get("tokens").is_none() {
            result.skipped += 1;
            result.notes.push(format!("跳过 {name}（缺少 tokens）"));
            continue;
        }
        let existed = db
            .list_profiles(Some("codex"))?
            .iter()
            .any(|p| p.name == name);
        db.upsert_profile(&Profile {
            id: String::new(),
            tool: "codex".to_string(),
            name: name.clone(),
            kind: "oauth_chatgpt".to_string(),
            payload: item,
            base_url: None,
            is_active: false,
            sort_index: 0,
        })?;
        if existed {
            result.updated += 1;
        } else {
            result.imported += 1;
        }
    }
    Ok(result)
}

// sync from: Sub2API 导出格式 { accounts: [{name, platform, type, credentials}] }
// 只保留 wswitch 真正需要的 OAuth 三件套和 ChatGPT 身份信息，归一化为 Codex payload。
fn import_sub2api(db: &Db, path: &str) -> Result<ImportResult> {
    let text = std::fs::read_to_string(path).context("读取导出文件失败")?;
    let root: Value =
        serde_json::from_str(&text).context("解析失败（不是有效的 Sub2API 导出？）")?;
    let items = root
        .get("accounts")
        .and_then(Value::as_array)
        .context("解析失败（Sub2API 导出缺少 accounts 数组）")?;

    let mut result = ImportResult {
        imported: 0,
        updated: 0,
        skipped: 0,
        notes: Vec::new(),
    };
    for item in items {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| item.pointer("/credentials/email").and_then(Value::as_str))
            .unwrap_or("未命名账号")
            .to_string();
        if item.get("platform").and_then(Value::as_str) != Some("openai")
            || item.get("type").and_then(Value::as_str) != Some("oauth")
        {
            result.skipped += 1;
            result
                .notes
                .push(format!("跳过 {name}（不是 OpenAI OAuth 账号）"));
            continue;
        }
        let Some(credentials) = item.get("credentials") else {
            result.skipped += 1;
            result
                .notes
                .push(format!("跳过 {name}（缺少 credentials）"));
            continue;
        };
        let required = ["access_token", "refresh_token", "id_token"];
        if required.iter().any(|key| {
            credentials
                .get(*key)
                .and_then(Value::as_str)
                .map_or(true, |s| s.trim().is_empty())
        }) {
            result.skipped += 1;
            result
                .notes
                .push(format!("跳过 {name}（缺少 OAuth token）"));
            continue;
        }
        let account_id = credentials
            .get("chatgpt_account_id")
            .and_then(Value::as_str)
            .map(String::from)
            .or_else(|| {
                credentials
                    .get("access_token")
                    .and_then(Value::as_str)
                    .and_then(crate::models::jwt_claim_account_id)
            });
        let email = credentials
            .get("email")
            .and_then(Value::as_str)
            .or_else(|| item.get("name").and_then(Value::as_str))
            .map(String::from);
        let payload = serde_json::json!({
            "tokens": {
                "access_token": credentials["access_token"],
                "refresh_token": credentials["refresh_token"],
                "id_token": credentials["id_token"],
                "account_id": account_id.clone(),
            },
            "meta": {
                "label": name,
                "email": email,
                "chatgptAccountId": account_id.clone(),
                "source": "sub2api",
            },
        });
        let existed = db.list_profiles(Some("codex"))?.iter().any(|p| {
            p.name == name
                || account_id
                    .as_ref()
                    .is_some_and(|id| crate::models::oauth_identity(p).as_ref() == Some(id))
        });
        db.upsert_profile(&Profile {
            id: String::new(),
            tool: "codex".to_string(),
            name: name.clone(),
            kind: "oauth_chatgpt".to_string(),
            payload,
            base_url: None,
            is_active: false,
            sort_index: 0,
        })?;
        if existed {
            result.updated += 1;
        } else {
            result.imported += 1;
        }
    }
    Ok(result)
}

// sync from: Antigravity-Manager 导出格式 [{email, refresh_token}]
fn import_antigravity(db: &Db, path: &str) -> Result<ImportResult> {
    let text = std::fs::read_to_string(path).context("读取导出文件失败")?;
    let items: Vec<Value> =
        serde_json::from_str(&text).context("解析失败（不是有效的 Antigravity 导出？）")?;

    let mut result = ImportResult {
        imported: 0,
        updated: 0,
        skipped: 0,
        notes: Vec::new(),
    };
    for item in items {
        let email = match item.get("email").and_then(|v| v.as_str()) {
            Some(e) => e.to_string(),
            None => {
                result.skipped += 1;
                continue;
            }
        };
        if item.get("refresh_token").and_then(|v| v.as_str()).is_none() {
            result.skipped += 1;
            result
                .notes
                .push(format!("跳过 {email}（缺少 refresh_token）"));
            continue;
        }
        let existed = db
            .list_profiles(Some("google"))?
            .iter()
            .any(|p| p.name == email);
        db.upsert_profile(&Profile {
            id: String::new(),
            tool: "google".to_string(),
            name: email.clone(),
            kind: "oauth_google".to_string(),
            payload: item,
            base_url: None,
            is_active: false,
            sort_index: 0,
        })?;
        if existed {
            result.updated += 1;
        } else {
            result.imported += 1;
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db(tag: &str) -> Db {
        let path =
            std::env::temp_dir().join(format!("wswitch-test-{tag}-{}.db", uuid::Uuid::new_v4()));
        Db::open_path(path).unwrap()
    }

    const CC_SWITCH_SQL: &str = r#"
CREATE TABLE providers (
    id TEXT NOT NULL, app_type TEXT NOT NULL, name TEXT NOT NULL,
    settings_config TEXT NOT NULL, website_url TEXT, category TEXT,
    created_at INTEGER, sort_index INTEGER, notes TEXT, icon TEXT, icon_color TEXT,
    meta TEXT NOT NULL DEFAULT '{}', is_current BOOLEAN NOT NULL DEFAULT 0,
    in_failover_queue BOOLEAN NOT NULL DEFAULT 0, cost_multiplier TEXT NOT NULL DEFAULT '1.0',
    limit_daily_usd TEXT, limit_monthly_usd TEXT, provider_type TEXT,
    PRIMARY KEY (id, app_type)
);
INSERT INTO "providers" ("id","app_type","name","settings_config","is_current","sort_index") VALUES
('p1','claude','relay-a','{"env":{"ANTHROPIC_AUTH_TOKEN":"sk-x","ANTHROPIC_BASE_URL":"https://relay.example.com"}}',1,0),
('p2','codex','relay-b','{"auth":{"OPENAI_API_KEY":"sk-y"},"config":"model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"https://c.example.com/v1\"\n"}',0,1),
('p3','codex','chatgpt-a','{"auth":{"auth_mode":"chatgpt","OPENAI_API_KEY":null,"tokens":{"access_token":"at","refresh_token":"rt","id_token":"it"}}}',0,2),
('p4','opencode','skip-me','{"env":{}}',0,0);
"#;

    #[test]
    fn import_cc_switch_maps_tools_and_kinds() {
        let db = test_db("cc");
        let dir = std::env::temp_dir().join(format!("wswitch-fixture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("export.sql");
        std::fs::write(&file, CC_SWITCH_SQL).unwrap();

        let r = import_cc_switch(&db, file.to_str().unwrap()).unwrap();
        assert_eq!(r.imported, 3);
        assert_eq!(r.skipped, 1);

        let claude = db.list_profiles(Some("claude")).unwrap();
        assert_eq!(claude.len(), 1);
        assert_eq!(claude[0].kind, "api_key");
        assert_eq!(
            claude[0].base_url.as_deref(),
            Some("https://relay.example.com")
        );
        assert!(claude[0].is_active);

        let codex = db.list_profiles(Some("codex")).unwrap();
        assert_eq!(codex.len(), 2);
        let chatgpt = codex.iter().find(|p| p.name == "chatgpt-a").unwrap();
        assert_eq!(chatgpt.kind, "oauth_chatgpt");
        let relay = codex.iter().find(|p| p.name == "relay-b").unwrap();
        assert_eq!(relay.base_url.as_deref(), Some("https://c.example.com/v1"));
    }

    #[test]
    fn import_cc_switch_reimport_updates_not_duplicates() {
        let db = test_db("cc2");
        let dir = std::env::temp_dir().join(format!("wswitch-fixture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("export.sql");
        std::fs::write(&file, CC_SWITCH_SQL).unwrap();

        import_cc_switch(&db, file.to_str().unwrap()).unwrap();
        let r2 = import_cc_switch(&db, file.to_str().unwrap()).unwrap();
        assert_eq!(r2.updated, 3);
        assert_eq!(r2.imported, 0);
        assert_eq!(db.list_profiles(None).unwrap().len(), 3);
        // 唯一 active
        let claude = db.list_profiles(Some("claude")).unwrap();
        assert_eq!(claude.iter().filter(|p| p.is_active).count(), 1);
    }

    #[test]
    fn import_codex_manager_format() {
        let db = test_db("cm");
        let dir = std::env::temp_dir().join(format!("wswitch-fixture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("accounts.json");
        std::fs::write(&file, r#"[{"tokens":{"access_token":"a","id_token":"i","refresh_token":"r","account_id":"auth0|x::cgpt=uuid-1|ws=org|plus"},"meta":{"label":"a@gmail.com","chatgptAccountId":"uuid-1"}},{"meta":{"label":"broken"}}]"#).unwrap();

        let r = import_codex_manager(&db, file.to_str().unwrap()).unwrap();
        assert_eq!(r.imported, 1);
        assert_eq!(r.skipped, 1);
        let codex = db.list_profiles(Some("codex")).unwrap();
        assert_eq!(codex[0].kind, "oauth_chatgpt");
        assert!(!codex[0].is_active);
    }

    #[test]
    fn import_sub2api_format_normalizes_openai_oauth() {
        let db = test_db("sub2api");
        let dir = std::env::temp_dir().join(format!("wswitch-fixture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("accounts.json");
        std::fs::write(&file, r#"{"accounts":[{"name":"a@example.com","platform":"openai","type":"oauth","credentials":{"access_token":"a","id_token":"i","refresh_token":"r","chatgpt_account_id":"uuid-1","email":"a@example.com"}},{"name":"unsupported","platform":"google","type":"oauth","credentials":{}}]}"#).unwrap();

        let r = import_sub2api(&db, file.to_str().unwrap()).unwrap();
        assert_eq!(r.imported, 1);
        assert_eq!(r.skipped, 1);
        let codex = db.list_profiles(Some("codex")).unwrap();
        assert_eq!(codex[0].kind, "oauth_chatgpt");
        assert_eq!(codex[0].payload["tokens"]["account_id"], "uuid-1");
        let auth = crate::switcher::build_codex_auth(&codex[0].payload).unwrap();
        assert_eq!(auth["tokens"]["account_id"], "uuid-1");
        assert_eq!(auth["tokens"]["refresh_token"], "r");
        db.set_active("codex", &codex[0].id).unwrap();

        // 同一账号在来源中改名后重导，仍更新原账号并保留当前使用状态。
        let text = std::fs::read_to_string(&file)
            .unwrap()
            .replace("a@example.com", "renamed@example.com");
        std::fs::write(&file, text).unwrap();
        let r = import_file(&db, "sub2api", file.to_str().unwrap()).unwrap();
        assert_eq!((r.imported, r.updated, r.skipped), (0, 1, 1));
        let profiles = db.list_profiles(Some("codex")).unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, codex[0].id);
        assert!(profiles[0].is_active);
    }

    #[test]
    fn import_sub2api_skips_incomplete_tokens_and_counts_accounts_without_identity() {
        let db = test_db("sub2api-incomplete");
        let file =
            std::env::temp_dir().join(format!("wswitch-fixture-{}.json", uuid::Uuid::new_v4()));
        std::fs::write(&file, r#"{"accounts":[
            {"name":"missing","platform":"openai","type":"oauth"},
            {"name":"empty","platform":"openai","type":"oauth","credentials":{"access_token":" ","refresh_token":"r","id_token":"i"}},
            {"name":"first","platform":"openai","type":"oauth","credentials":{"access_token":"a","refresh_token":"r","id_token":"i"}},
            {"name":"second","platform":"openai","type":"oauth","credentials":{"access_token":"a","refresh_token":"r","id_token":"i"}}
        ]}"#).unwrap();
        let r = import_file(&db, "sub2api", file.to_str().unwrap()).unwrap();
        assert_eq!((r.imported, r.updated, r.skipped), (2, 0, 2));
        assert_eq!(db.list_profiles(Some("codex")).unwrap().len(), 2);
        std::fs::write(&file, "[]").unwrap();
        assert!(import_file(&db, "sub2api", file.to_str().unwrap()).is_err());
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn import_antigravity_format() {
        let db = test_db("ag");
        let dir = std::env::temp_dir().join(format!("wswitch-fixture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("accounts.json");
        std::fs::write(
            &file,
            r#"[{"email":"a@gmail.com","refresh_token":"1//x"},{"email":"b@gmail.com"}]"#,
        )
        .unwrap();

        let r = import_antigravity(&db, file.to_str().unwrap()).unwrap();
        assert_eq!(r.imported, 1);
        assert_eq!(r.skipped, 1);
        let google = db.list_profiles(Some("google")).unwrap();
        assert_eq!(google[0].name, "a@gmail.com");
        assert_eq!(google[0].kind, "oauth_google");
    }

    #[test]
    fn codex_auth_from_manager_payload() {
        let payload = serde_json::json!({
            "tokens": {"access_token":"a","id_token":"i","refresh_token":"r","account_id":"auth0|x::cgpt=uuid-1|ws=org|plus"},
            "meta": {"chatgptAccountId":"uuid-1"}
        });
        let auth = crate::switcher::build_codex_auth(&payload).unwrap();
        assert_eq!(auth["auth_mode"], "chatgpt");
        assert_eq!(auth["tokens"]["account_id"], "uuid-1");
        assert_eq!(auth["tokens"]["access_token"], "a");
    }
}
