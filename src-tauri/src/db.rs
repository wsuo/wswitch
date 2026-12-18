use crate::models::Profile;
use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use std::path::PathBuf;
use std::sync::Mutex;

pub struct Db {
    pub conn: Mutex<Connection>,
}

pub fn data_dir() -> PathBuf {
    dirs::home_dir()
        .expect("无法定位用户主目录")
        .join(".wswitch")
}

impl Db {
    pub fn open() -> Result<Self> {
        let dir = data_dir();
        std::fs::create_dir_all(&dir)?;
        Self::open_path(dir.join("wswitch.db"))
    }

    pub fn open_path(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        migrate(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn list_profiles(&self, tool: Option<&str>) -> Result<Vec<Profile>> {
        let conn = self.conn.lock().unwrap();
        let sql = match tool {
            Some(_) => "SELECT id, tool, name, kind, payload, base_url, is_active, sort_index FROM profiles WHERE tool = ?1 ORDER BY sort_index, created_at",
            None => "SELECT id, tool, name, kind, payload, base_url, is_active, sort_index FROM profiles ORDER BY tool, sort_index, created_at",
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = match tool {
            Some(t) => stmt.query_map(params![t], row_to_profile)?,
            None => stmt.query_map([], row_to_profile)?,
        };
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_profile(&self, id: &str) -> Result<Profile> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, tool, name, kind, payload, base_url, is_active, sort_index FROM profiles WHERE id = ?1",
            params![id],
            row_to_profile,
        )
        .context("profile 不存在")
    }

    /// 插入或更新，返回 id。oauth 账号先按身份（account_id/email）去重——
    /// 不同工具会给同一账号起不同名字（如 cc-switch 的 "OpenAI Official" 和
    /// Codex-Manager 的邮箱名），按 (tool, name) 去重会存成重复行
    pub fn upsert_profile(&self, p: &Profile) -> Result<String> {
        let conn = self.conn.lock().unwrap();
        let now = crate::models::now_ts();

        let mut existing: Option<(String, String, bool)> = None;
        if let Some(identity) = crate::models::oauth_identity(p) {
            let mut stmt = conn.prepare(
                "SELECT id, name, payload, is_active FROM profiles WHERE tool = ?1 AND kind = ?2",
            )?;
            let rows = stmt.query_map(params![p.tool, p.kind], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)? != 0,
                ))
            })?;
            for r in rows.flatten() {
                let payload: serde_json::Value =
                    serde_json::from_str(&r.2).unwrap_or(serde_json::Value::Null);
                let ep = Profile {
                    id: r.0.clone(),
                    tool: p.tool.clone(),
                    name: r.1.clone(),
                    kind: p.kind.clone(),
                    payload,
                    base_url: None,
                    is_active: false,
                    sort_index: 0,
                };
                if crate::models::oauth_identity(&ep).as_deref() == Some(identity.as_str()) {
                    existing = Some((r.0, r.1, r.3));
                    break;
                }
            }
        }
        if existing.is_none() {
            existing = conn
                .query_row(
                    "SELECT id, name, is_active FROM profiles WHERE tool = ?1 AND name = ?2",
                    params![p.tool, p.name],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)),
                )
                .ok();
        }

        let payload = serde_json::to_string(&p.payload)?;
        if let Some((id, old_name, old_active)) = existing {
            // 新名字带邮箱而旧名字不带时，顺手改成更好认的邮箱名
            let name = if p.name.contains('@') && !old_name.contains('@') {
                &p.name
            } else {
                &old_name
            };
            // 保留原 active 状态：重复导入/重新登录不应取消当前生效账号
            let active = p.is_active || old_active;
            conn.execute(
                "UPDATE profiles SET name = ?1, kind = ?2, payload = ?3, base_url = ?4, is_active = ?5, updated_at = ?6 WHERE id = ?7",
                params![name, p.kind, payload, p.base_url, active as i64, now, id],
            )?;
            Ok(id)
        } else {
            let id = if p.id.is_empty() {
                uuid::Uuid::new_v4().to_string()
            } else {
                p.id.clone()
            };
            conn.execute(
                "INSERT INTO profiles (id, tool, name, kind, payload, base_url, is_active, sort_index, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                params![id, p.tool, p.name, p.kind, payload, p.base_url, p.is_active as i64, p.sort_index, now, now],
            )?;
            Ok(id)
        }
    }

    pub fn update_payload(&self, id: &str, payload: &serde_json::Value) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE profiles SET payload = ?1, updated_at = ?2 WHERE id = ?3",
            params![serde_json::to_string(payload)?, crate::models::now_ts(), id],
        )?;
        Ok(())
    }

    pub fn delete_profile(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM profiles WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// 同 tool 下唯一 active
    pub fn set_active(&self, tool: &str, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE profiles SET is_active = 0 WHERE tool = ?1",
            params![tool],
        )?;
        conn.execute(
            "UPDATE profiles SET is_active = 1 WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    }

    /// 手动排序：按给定 id 顺序重写该 tool 下的 sort_index（从 1 起；不在列表里的账号保持原值）
    pub fn set_order(&self, tool: &str, ids: &[String]) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        for (i, id) in ids.iter().enumerate() {
            tx.execute(
                "UPDATE profiles SET sort_index = ?1 WHERE id = ?2 AND tool = ?3",
                params![i as i64 + 1, id, tool],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        match conn.query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |r| r.get(0),
        ) {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_quota(&self, profile_id: &str) -> Result<Option<(String, Option<String>, i64)>> {
        let conn = self.conn.lock().unwrap();
        let row = conn.query_row(
            "SELECT summary, error, fetched_at FROM quota_cache WHERE profile_id = ?1",
            params![profile_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        );
        match row {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn set_quota(
        &self,
        profile_id: &str,
        summary: &str,
        detail: &serde_json::Value,
        error: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO quota_cache (profile_id, summary, detail, error, fetched_at) VALUES (?1,?2,?3,?4,?5)
             ON CONFLICT(profile_id) DO UPDATE SET summary=?2, detail=?3, error=?4, fetched_at=?5",
            params![profile_id, summary, serde_json::to_string(detail)?, error, crate::models::now_ts()],
        )?;
        Ok(())
    }

    pub fn list_quota_rows(&self) -> Result<std::collections::HashMap<String, QuotaRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT profile_id, summary, detail, error, fetched_at FROM quota_cache",
        )?;
        let rows = stmt.query_map([], |r| {
            let pid: String = r.get(0)?;
            let summary: String = r.get(1)?;
            let detail_raw: Option<String> = r.get(2)?;
            let detail = detail_raw
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or(serde_json::Value::Null);
            let error: Option<String> = r.get(3)?;
            let fetched_at: i64 = r.get(4)?;
            Ok((
                pid,
                QuotaRow {
                    summary,
                    detail,
                    error,
                    fetched_at,
                },
            ))
        })?;
        let mut out = std::collections::HashMap::new();
        for r in rows {
            let (pid, row) = r?;
            out.insert(pid, row);
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct QuotaRow {
    pub summary: String,
    pub detail: serde_json::Value,
    pub error: Option<String>,
    pub fetched_at: i64,
}

fn row_to_profile(row: &rusqlite::Row) -> rusqlite::Result<Profile> {
    let payload: String = row.get(4)?;
    Ok(Profile {
        id: row.get(0)?,
        tool: row.get(1)?,
        name: row.get(2)?,
        kind: row.get(3)?,
        payload: serde_json::from_str(&payload).unwrap_or(serde_json::Value::Null),
        base_url: row.get(5)?,
        is_active: row.get::<_, i64>(6)? != 0,
        sort_index: row.get(7)?,
    })
}

fn migrate(conn: &Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version < 1 {
        conn.execute_batch(
            "
            CREATE TABLE profiles (
                id TEXT PRIMARY KEY,
                tool TEXT NOT NULL,
                name TEXT NOT NULL,
                kind TEXT NOT NULL,
                payload TEXT NOT NULL,
                base_url TEXT,
                is_active INTEGER NOT NULL DEFAULT 0,
                sort_index INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE quota_cache (
                profile_id TEXT PRIMARY KEY REFERENCES profiles(id) ON DELETE CASCADE,
                summary TEXT NOT NULL DEFAULT '',
                detail TEXT,
                error TEXT,
                fetched_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            PRAGMA user_version = 1;
            ",
        )?;
    }
    if version < 2 {
        conn.execute_batch(
            "
            CREATE TABLE token_usage (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts INTEGER NOT NULL,
                account TEXT,
                model TEXT,
                input INTEGER NOT NULL DEFAULT 0,
                output INTEGER NOT NULL DEFAULT 0,
                cache_read INTEGER NOT NULL DEFAULT 0,
                reasoning INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX idx_token_usage_ts ON token_usage(ts);
            CREATE INDEX idx_token_usage_account_ts ON token_usage(account, ts);
            CREATE TABLE token_ticks (
                ts INTEGER NOT NULL,
                account TEXT,
                out INTEGER NOT NULL
            );
            CREATE INDEX idx_token_ticks_ts ON token_ticks(ts);
            PRAGMA user_version = 2;
            ",
        )?;
    }
    if version < 3 {
        conn.execute_batch(
            "
            CREATE TABLE ag_seen (resp_id TEXT PRIMARY KEY);
            PRAGMA user_version = 3;
            ",
        )?;
    }
    if version < 4 {
        // 账号键加工具前缀（Claude 与 Antigravity 邮箱相同会串用量）：按模型把旧记录归回各自工具。
        // 旧速度刻度没有模型信息无法归属，直接丢弃（只影响“最近速度”显示）
        conn.execute_batch(
            "
            UPDATE token_usage SET account = 'google:' || account
                WHERE account LIKE '%@%' AND model LIKE 'gemini%';
            UPDATE token_usage SET account = 'claude:' || account
                WHERE account LIKE '%@%' AND account NOT LIKE 'google:%';
            DELETE FROM token_ticks WHERE account LIKE '%@%';
            PRAGMA user_version = 4;
            ",
        )?;
    }
    if version < 5 {
        // 剩下没前缀的就是 Codex（ChatGPT account_id）：统一成 `工具:身份`
        conn.execute_batch(
            "
            UPDATE token_usage SET account = 'codex:' || account
                WHERE account IS NOT NULL AND account NOT LIKE 'claude:%' AND account NOT LIKE 'google:%' AND account NOT LIKE 'codex:%';
            UPDATE token_ticks SET account = 'codex:' || account
                WHERE account IS NOT NULL AND account NOT LIKE 'claude:%' AND account NOT LIKE 'google:%' AND account NOT LIKE 'codex:%';
            PRAGMA user_version = 5;
            ",
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn test_db(tag: &str) -> Db {
        let dir =
            std::env::temp_dir().join(format!("wswitch-dbtest-{}-{}", tag, uuid::Uuid::new_v4()));
        Db::open_path(dir.join("t.db")).unwrap()
    }

    fn chatgpt_profile(name: &str, account_id: &str) -> Profile {
        Profile {
            id: String::new(),
            tool: "codex".into(),
            name: name.into(),
            kind: "oauth_chatgpt".into(),
            payload: json!({
                "tokens": {"access_token": "a", "refresh_token": "r", "id_token": "i"},
                "meta": {"chatgptAccountId": account_id},
            }),
            base_url: None,
            is_active: false,
            sort_index: 0,
        }
    }

    #[test]
    fn upsert_dedupes_oauth_by_identity_across_names() {
        let db = test_db("dedup");
        db.upsert_profile(&chatgpt_profile("OpenAI Official", "uuid-1"))
            .unwrap();
        // 同一账号换个名字（Codex-Manager 导入的邮箱名）再进来 → 更新而不是新增
        let id2 = db
            .upsert_profile(&chatgpt_profile("alice@example.com", "uuid-1"))
            .unwrap();
        let list = db.list_profiles(Some("codex")).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, id2);
        // 名字升级成更好认的邮箱名
        assert_eq!(list[0].name, "alice@example.com");
    }

    #[test]
    fn upsert_preserves_active_when_updating() {
        let db = test_db("active");
        let id = db
            .upsert_profile(&chatgpt_profile("a@gmail.com", "uuid-1"))
            .unwrap();
        db.set_active("codex", &id).unwrap();
        // 重复导入同一账号不应取消 active
        db.upsert_profile(&chatgpt_profile("a@gmail.com", "uuid-1"))
            .unwrap();
        assert!(db.get_profile(&id).unwrap().is_active);
    }

    #[test]
    fn set_order_rewrites_sort_index_per_tool() {
        let db = test_db("order");
        let a = db.upsert_profile(&chatgpt_profile("a", "acct-a")).unwrap();
        let b = db.upsert_profile(&chatgpt_profile("b", "acct-b")).unwrap();
        let c = db.upsert_profile(&chatgpt_profile("c", "acct-c")).unwrap();
        db.set_order("codex", &[c.clone(), a.clone(), b.clone()]).unwrap();
        let ids: Vec<String> = db.list_profiles(Some("codex")).unwrap().into_iter().map(|p| p.id).collect();
        assert_eq!(ids, vec![c, a, b]);
    }

    #[test]
    fn upsert_keeps_distinct_accounts() {
        let db = test_db("distinct");
        db.upsert_profile(&chatgpt_profile("a@gmail.com", "uuid-1"))
            .unwrap();
        db.upsert_profile(&chatgpt_profile("b@gmail.com", "uuid-2"))
            .unwrap();
        assert_eq!(db.list_profiles(Some("codex")).unwrap().len(), 2);
    }
}
