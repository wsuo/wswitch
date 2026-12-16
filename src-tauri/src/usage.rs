//! Bounded request-log aggregates for the standalone usage page.
use crate::{
    db::Db,
    models,
    monitor::{self, UsageWindow},
};
use anyhow::{bail, Result};
use chrono::{DateTime, Duration, Local, NaiveTime, TimeZone, Timelike};
use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Serialize)]
pub struct AccountUsage {
    pub account_id: Option<String>,
    pub name: String,
    /// codex | claude | google；未关联到任何账号时为空
    pub tool: Option<String>,
    pub usage: UsageWindow,
}

#[derive(Debug, Serialize)]
pub struct SeriesPoint {
    pub ts: i64,
    pub by_tool: HashMap<String, UsageWindow>,
}

#[derive(Debug, Serialize)]
pub struct UsageReport {
    pub start: i64,
    pub end: i64,
    pub accounts: Vec<AccountUsage>,
    pub granularity: String,
    pub series: Vec<SeriesPoint>,
}

pub fn report(db: &Db, start: i64, end: i64) -> Result<UsageReport> {
    if start >= end {
        bail!("统计开始时间必须早于结束时间");
    }
    monitor::ingest(db);
    let mut names = HashMap::new();
    for p in db.list_profiles(None)? {
        if let Some(key) = models::usage_account_key(&p) {
            names.insert(key, (p.name, p.tool));
        }
    }
    let conn = db.conn.lock().unwrap();
    let hourly = end - start <= 2 * 86400;
    Ok(UsageReport {
        start,
        end,
        accounts: aggregate(&conn, start, end, &names)?,
        granularity: if hourly { "hour".into() } else { "day".into() },
        series: series(&conn, start, end, &names, hourly)?,
    })
}

fn bucket_start(ts: i64, hourly: bool) -> i64 {
    let Some(dt) = DateTime::from_timestamp(ts, 0) else {
        return ts;
    };
    let local = dt.with_timezone(&Local);
    let ndt = if hourly {
        local
            .date_naive()
            .and_hms_opt(local.hour(), 0, 0)
            .unwrap_or_else(|| local.naive_local())
    } else {
        local.date_naive().and_time(NaiveTime::MIN)
    };
    Local
        .from_local_datetime(&ndt)
        .earliest()
        .map(|d| d.timestamp())
        .unwrap_or(ts)
}

fn next_bucket_ts(ts: i64, hourly: bool) -> Option<i64> {
    let dt = DateTime::from_timestamp(ts, 0)?.with_timezone(&Local);
    let next = if hourly {
        (dt + Duration::hours(1)).timestamp()
    } else {
        let next_day = dt.date_naive().succ_opt()?;
        Local
            .from_local_datetime(&next_day.and_time(NaiveTime::MIN))
            .earliest()?
            .timestamp()
    };
    (next > ts).then_some(next)
}

fn resolve_account(
    id: &str,
    names: &HashMap<String, (String, String)>,
) -> (Option<String>, String) {
    for (prefix, tool) in [
        (monitor::WORKBUDDY_PREFIX, "workbuddy"),
        (monitor::QODER_PREFIX, "qoder"),
        (monitor::GEMINI_APP_PREFIX, "gemini_app"),
    ] {
        if let Some(label) = id.strip_prefix(prefix) {
            return (Some(tool.to_string()), label.to_string());
        }
    }
    if id.is_empty() {
        return (None, "未识别账号".into());
    }
    if let Some((name, tool)) = names.get(id) {
        return (Some(tool.clone()), name.clone());
    }
    (None, format!("未关联账号 · {id}"))
}

fn series(
    conn: &Connection,
    start: i64,
    end: i64,
    names: &HashMap<String, (String, String)>,
    hourly: bool,
) -> Result<Vec<SeriesPoint>> {
    let mut buckets: BTreeMap<i64, HashMap<String, UsageWindow>> = BTreeMap::new();
    let mut cur = bucket_start(start, hourly);
    while cur < end {
        buckets.insert(cur, HashMap::new());
        let Some(next) = next_bucket_ts(cur, hourly) else {
            break;
        };
        cur = next;
    }

    let mut stmt = conn.prepare(
        "SELECT ts, COALESCE(account, ''), input, output, cache_read
         FROM token_usage WHERE ts >= ?1 AND ts < ?2",
    )?;
    let mut rows = stmt.query(params![start, end])?;
    while let Some(r) = rows.next()? {
        let ts: i64 = r.get(0)?;
        let id = r.get_ref(1)?.as_str().unwrap_or("");
        let (tool, _) = resolve_account(id, names);
        let tool_key = tool.unwrap_or_else(|| "other".into());
        let b = bucket_start(ts, hourly);
        let entry = buckets
            .entry(b)
            .or_default()
            .entry(tool_key)
            .or_default();
        entry.input += r.get::<_, i64>(2)?;
        entry.output += r.get::<_, i64>(3)?;
        entry.cache_read += r.get::<_, i64>(4)?;
        entry.requests += 1;
    }

    Ok(buckets
        .into_iter()
        .map(|(ts, by_tool)| SeriesPoint { ts, by_tool })
        .collect())
}

fn aggregate(
    conn: &Connection,
    start: i64,
    end: i64,
    names: &HashMap<String, (String, String)>,
) -> Result<Vec<AccountUsage>> {
    let mut stmt = conn.prepare(
        "SELECT COALESCE(account, ''), SUM(input), SUM(output), SUM(cache_read), COUNT(*)
         FROM token_usage WHERE ts >= ?1 AND ts < ?2
         GROUP BY COALESCE(account, '') ORDER BY SUM(input) + SUM(output) DESC, COUNT(*) DESC, COALESCE(account, '')"
    )?;
    let rows = stmt.query_map(params![start, end], |r| {
        let id: String = r.get(0)?;
        let (tool, name) = resolve_account(&id, names);
        Ok(AccountUsage {
            name,
            tool,
            account_id: if id.is_empty() { None } else { Some(id) },
            usage: UsageWindow {
                input: r.get(1)?,
                output: r.get(2)?,
                cache_read: r.get(3)?,
                requests: r.get(4)?,
            },
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE token_usage (ts INTEGER, account TEXT, input INTEGER, output INTEGER, cache_read INTEGER);
            INSERT INTO token_usage VALUES
                (99,'a',9999,9999,9999),
                (100,'a',10,2,8),
                (150,'a',20,3,15),
                (151,'b',7,4,5),
                (160,NULL,9,1,6),
                (200,'a',8888,8888,8888);").unwrap();
        conn
    }
    #[test]
    fn range_is_start_inclusive_end_exclusive_and_counts_requests() {
        let rows = aggregate(
            &fixture(),
            100,
            200,
            &HashMap::from([("a".into(), ("Alice".into(), "claude".into()))]),
        )
        .unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].name, "Alice");
        assert_eq!(rows[0].tool.as_deref(), Some("claude"));
        assert_eq!(rows[0].usage.input, 30);
        assert_eq!(rows[0].usage.output, 5);
        assert_eq!(rows[0].usage.cache_read, 23);
        assert_eq!(rows[0].usage.requests, 2);
        assert_eq!(rows.iter().map(|r| r.usage.requests).sum::<i64>(), 4);
        assert!(rows
            .iter()
            .any(|r| r.account_id.is_none() && r.usage.requests == 1));
    }
    #[test]
    fn windows_change_both_tokens_and_request_counts() {
        let conn = fixture();
        let names = HashMap::new();
        let narrow = aggregate(&conn, 150, 151, &names).unwrap();
        assert_eq!(narrow.len(), 1);
        assert_eq!(narrow[0].usage.input, 20);
        assert_eq!(narrow[0].usage.requests, 1);
        assert!(narrow[0].name.contains("a"));
        assert!(aggregate(&conn, 201, 300, &names).unwrap().is_empty());
    }
    #[test]
    fn database_errors_are_not_misreported_as_empty_usage() {
        assert!(aggregate(
            &Connection::open_in_memory().unwrap(),
            0,
            100,
            &HashMap::new()
        )
        .is_err());
    }
    #[test]
    fn series_fills_empty_buckets_and_groups_by_tool() {
        let conn = Connection::open_in_memory().unwrap();
        let d0 = bucket_start(1_795_000_000, false);
        let d1 = next_bucket_ts(d0, false).unwrap();
        let d2 = next_bucket_ts(d1, false).unwrap();
        let d3 = next_bucket_ts(d2, false).unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE token_usage (ts INTEGER, account TEXT, input INTEGER, output INTEGER, cache_read INTEGER);
             INSERT INTO token_usage VALUES
                ({d0}, 'a', 10, 2, 3),
                ({}, '{}hy3', 20, 4, 0),
                ({}, '{}qfmodel', 0, 0, 0),
                ({}, '{}桌面端', 0, 0, 0),
                ({}, 'unknown', 5, 1, 0);",
            d0 + 60,
            monitor::WORKBUDDY_PREFIX,
            d0 + 90,
            monitor::QODER_PREFIX,
            d0 + 120,
            monitor::GEMINI_APP_PREFIX,
            d2 + 120
        ))
        .unwrap();
        let names = HashMap::from([("a".into(), ("Alice".into(), "codex".into()))]);
        let pts = series(&conn, d0, d3, &names, false).unwrap();
        assert_eq!(pts.len(), 3);
        assert_eq!(pts[0].ts, d0);
        assert_eq!(pts[0].by_tool["codex"].input, 10);
        assert_eq!(pts[0].by_tool["workbuddy"].output, 4);
        assert_eq!(pts[0].by_tool["qoder"].requests, 1);
        assert_eq!(pts[0].by_tool["gemini_app"].requests, 1);
        assert!(pts[1].by_tool.is_empty());
        assert_eq!(pts[2].by_tool["other"].requests, 1);
    }
}
