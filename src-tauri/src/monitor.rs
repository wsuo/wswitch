//! 本地用量入账：Codex / Claude / Antigravity / WorkBuddy / Qoder / Gemini 桌面端
//! 均直接读各自落盘的记录，不经任何代理。统一写入 token_usage / token_ticks，并按账号聚合统计。

use crate::db::Db;
use chrono::{Local, NaiveDateTime, TimeZone};
use serde::Serialize;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Default, Serialize)]
pub struct UsageWindow {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub requests: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SpeedInfo {
    /// 最近一个有产出的秒的真实 output tokens（按流式 delta 时间回填）
    pub tokens_per_sec: i64,
    /// 该秒的时间戳，unix 秒
    pub as_of: i64,
    /// 60s 内有产出 = 实时（绿色）
    pub live: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AccountTokenStats {
    pub account_id: String,
    pub h24: UsageWindow,
    pub d7: UsageWindow,
    pub d30: UsageWindow,
    pub speed: Option<SpeedInfo>,
}

/// 扫描各工具的本地记录入账（均为增量，首次只设基线）
pub fn ingest(db: &Db) {
    ingest_codex(db);
    ingest_claude(db);
    ingest_antigravity(db);
    ingest_workbuddy(db);
    ingest_qoder(db);
    ingest_gemini_app(db);
}

// ---- Antigravity：直接读本地对话库，不经代理 ----
// ~/.gemini/antigravity/conversations/*.db 的 gen_metadata 每行是一次模型生成，
// 其 usage 在 field 1.4：2=非缓存 input、3=output、5=cache_read、7=response id、10=thinking；
// response id（bot-…）同时出现在对应 step 的 metadata 里，step 的 field 1 / 6 是
// 生成开始 / 结束时间（Timestamp{秒,纳秒}），据此把 output 摊到每秒作为速度。

enum Pb<'a> {
    Int(u64),
    Bytes(&'a [u8]),
}

fn pb_varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let (mut v, mut shift) = (0u64, 0);
    loop {
        let x = *b.get(*i)?;
        *i += 1;
        v |= u64::from(x & 0x7f).checked_shl(shift)?;
        if x & 0x80 == 0 {
            return Some(v);
        }
        shift += 7;
    }
}

/// 解析一层 protobuf（不认 schema）；遇到截断/未知 wire type 就停，返回已解析部分
fn pb_fields(b: &[u8]) -> Vec<(u64, Pb<'_>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some(key) = pb_varint(b, &mut i) else {
            break;
        };
        let item = match key & 7 {
            0 => pb_varint(b, &mut i).map(Pb::Int),
            1 => b.get(i..i + 8).map(|_| {
                i += 8;
                Pb::Int(0)
            }),
            2 => pb_varint(b, &mut i).and_then(|l| {
                let end = i.checked_add(l as usize)?;
                let s = b.get(i..end)?;
                i = end;
                Some(Pb::Bytes(s))
            }),
            5 => b.get(i..i + 4).map(|_| {
                i += 4;
                Pb::Int(0)
            }),
            _ => None,
        };
        match item {
            Some(v) => out.push((key >> 3, v)),
            None => break,
        }
    }
    out
}

fn pb_int(fs: &[(u64, Pb)], n: u64) -> i64 {
    fs.iter()
        .find_map(|(k, v)| match v {
            Pb::Int(x) if *k == n => Some(*x as i64),
            _ => None,
        })
        .unwrap_or(0)
}

fn pb_bytes<'a>(fs: &'a [(u64, Pb<'a>)], n: u64) -> Option<&'a [u8]> {
    fs.iter().find_map(|(k, v)| match v {
        Pb::Bytes(s) if *k == n => Some(*s),
        _ => None,
    })
}

/// Timestamp{1:秒} → unix 秒
fn pb_ts(fs: &[(u64, Pb)], n: u64) -> Option<i64> {
    let sub = pb_fields(pb_bytes(fs, n)?);
    Some(pb_int(&sub, 1)).filter(|s| *s > 0)
}

struct AgGen {
    resp_id: String,
    model: Option<String>,
    input: i64,
    output: i64,
    cache_read: i64,
    reasoning: i64,
}

fn parse_ag_gen(data: &[u8]) -> Option<AgGen> {
    let top = pb_fields(data);
    let inner = pb_fields(pb_bytes(&top, 1)?);
    let usage = pb_fields(pb_bytes(&inner, 4)?);
    let resp_id = String::from_utf8(pb_bytes(&usage, 7)?.to_vec()).ok()?;
    let cache_read = pb_int(&usage, 5);
    Some(AgGen {
        resp_id,
        model: pb_bytes(&inner, 19).and_then(|m| String::from_utf8(m.to_vec()).ok()),
        // Gemini 的 2 是非缓存部分；统一成 OpenAI 口径（input 含缓存）
        input: pb_int(&usage, 2) + cache_read,
        output: pb_int(&usage, 3),
        cache_read,
        reasoning: pb_int(&usage, 10),
    })
}

/// 该次生成的 (开始, 结束) unix 秒：response id 出现在对应 step 的 metadata 里
fn ag_gen_span(conn: &rusqlite::Connection, resp_id: &str) -> Option<(i64, i64)> {
    let meta: Vec<u8> = conn
        .query_row(
            "SELECT metadata FROM steps WHERE instr(metadata, ?1) > 0 LIMIT 1",
            [resp_id.as_bytes()],
            |r| r.get(0),
        )
        .ok()?;
    let fs = pb_fields(&meta);
    let start = pb_ts(&fs, 1)?;
    let end = pb_ts(&fs, 6).or_else(|| pb_ts(&fs, 7)).unwrap_or(start);
    Some((start, end.max(start)))
}

fn ag_dir() -> Option<PathBuf> {
    Some(dirs::home_dir()?.join(".gemini/antigravity/conversations"))
}

fn ag_db_files() -> Vec<PathBuf> {
    let Some(entries) = ag_dir().and_then(|d| std::fs::read_dir(d).ok()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "db"))
        .collect()
}

fn ag_open(path: &std::path::Path) -> Option<rusqlite::Connection> {
    let c = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = c.busy_timeout(Duration::from_millis(500));
    Some(c)
}

/// 每个对话库已处理到的 gen_metadata idx（只增不改）
fn ag_idx_key(path: &std::path::Path) -> String {
    format!("ag_idx:{}", path.file_name().unwrap_or_default().to_string_lossy())
}

/// 一次本地读到的生成记录入账：按 response id 去重；output 均摊到 [start, end] 的每一秒
/// （本地记录没有流式 delta，只能是平均速率）
fn record_gen(conn: &rusqlite::Connection, account: Option<&str>, g: &AgGen, start: i64, end: i64) {
    let fresh = conn
        .execute("INSERT OR IGNORE INTO ag_seen (resp_id) VALUES (?1)", [&g.resp_id])
        .unwrap_or(0)
        > 0;
    if !fresh {
        return;
    }
    let _ = conn.execute(
        "INSERT INTO token_usage (ts, account, model, input, output, cache_read, reasoning) VALUES (?1,?2,?3,?4,?5,?6,?7)",
        rusqlite::params![end, account, g.model, g.input, g.output, g.cache_read, g.reasoning],
    );
    let secs = (end - start + 1).clamp(1, 600);
    let (each, rest) = (g.output / secs, g.output % secs);
    for i in 0..secs {
        let n = each + if i == secs - 1 { rest } else { 0 };
        if n > 0 {
            let _ = conn.execute(
                "INSERT INTO token_ticks (ts, account, out) VALUES (?1,?2,?3)",
                rusqlite::params![end - (secs - 1) + i, account, n],
            );
        }
    }
}

fn active_account(db: &Db, tool: &str) -> Option<String> {
    let p = db.list_profiles(Some(tool)).ok()?.into_iter().find(|p| p.is_active)?;
    crate::models::usage_account_key(&p)
}

// ---- Claude Code：读本地会话 jsonl ----
// ~/.claude/projects/**/*.jsonl 每行一条消息，助手消息带 message.usage / message.id / timestamp。
// 同一 message.id 会因流式写盘重复多行，取最后一行；最后一组若刚写完（<10s）可能还没写全，留到下轮。
// 起点取该消息之前一行的时间戳（用户提问/工具结果），终点取该消息最后一行时间戳。

fn claude_jsonl_files(dir: &std::path::Path, depth: u8, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth > 0 {
                claude_jsonl_files(&p, depth - 1, out);
            }
        } else if p.extension().is_some_and(|x| x == "jsonl") {
            out.push(p);
        }
    }
}

fn rfc3339_ts(v: &serde_json::Value) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(v.as_str()?).ok().map(|d| d.timestamp())
}

struct ClGroup {
    gen: AgGen,
    start: i64,
    end: i64,
    /// 该组第一行在文件里的起始偏移，用于“留到下轮”时回退
    first_off: u64,
}

fn ingest_claude(db: &Db) {
    let now = crate::models::now_ts();
    let Some(root) = dirs::home_dir().map(|h| h.join(".claude/projects")) else {
        return;
    };
    let mut files = Vec::new();
    claude_jsonl_files(&root, 3, &mut files);
    let first_run = db.get_setting("cl_since").ok().flatten().is_none();
    if first_run {
        // 现有会话的历史一律不算：以当前文件长度为基线
        let _ = db.set_setting("cl_since", &now.to_string());
        for p in files {
            if let Ok(m) = std::fs::metadata(&p) {
                let _ = db.set_setting(&cl_off_key(&p), &m.len().to_string());
            }
        }
        return;
    }

    let account = active_account(db, "claude");
    let mut groups: Vec<ClGroup> = Vec::new();
    let mut marks: Vec<(String, u64)> = Vec::new();
    for path in files {
        let key = cl_off_key(&path);
        let mut offset: u64 = db.get_setting(&key).ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(0);
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.len() < offset {
            offset = 0; // 被截断/重建
        }
        if meta.len() == offset {
            continue;
        }
        let Ok(mut f) = std::fs::File::open(&path) else { continue };
        if f.seek(SeekFrom::Start(offset)).is_err() {
            continue;
        }
        let mut reader = BufReader::new(f);
        let mut pos = offset;
        let mut prev_ts: Option<i64> = None;
        let mut file_groups: Vec<ClGroup> = Vec::new();
        loop {
            let mut line = String::new();
            let n = match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if !line.ends_with('\n') {
                break; // 末尾半行：下次再读
            }
            let line_off = pos;
            pos += n as u64;
            let Ok(r) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                continue;
            };
            let ts = r.get("timestamp").and_then(rfc3339_ts);
            let msg = r.get("message");
            let usage = msg.and_then(|m| m.get("usage")).filter(|u| u.is_object());
            let id = msg.and_then(|m| m.get("id")).and_then(|v| v.as_str());
            let model = msg.and_then(|m| m.get("model")).and_then(|v| v.as_str());
            if let (Some(u), Some(id), Some(ts)) = (usage, id, ts) {
                let i = |k: &str| u.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
                let cache_read = i("cache_read_input_tokens");
                let g = AgGen {
                    resp_id: id.to_string(),
                    model: model.map(String::from),
                    input: i("input_tokens") + cache_read + i("cache_creation_input_tokens"),
                    output: i("output_tokens"),
                    cache_read,
                    reasoning: u
                        .pointer("/output_tokens_details/thinking_tokens")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0),
                };
                match file_groups.last_mut().filter(|c| c.gen.resp_id == id) {
                    Some(c) => {
                        c.gen = g;
                        c.end = ts.max(c.end);
                    }
                    None => file_groups.push(ClGroup {
                        gen: g,
                        start: prev_ts.unwrap_or(ts).min(ts),
                        end: ts,
                        first_off: line_off,
                    }),
                }
            }
            if let Some(ts) = ts {
                // 同一消息的重复行不当作下一条的起点
                if usage.is_none() {
                    prev_ts = Some(ts);
                }
            }
        }
        let mut consumed = pos;
        // 末组刚写完可能还在流式更新：留到下轮（偏移回退到它的第一行）
        if file_groups.last().is_some_and(|c| now - c.end < 10) {
            let c = file_groups.pop().unwrap();
            consumed = c.first_off;
        }
        groups.extend(file_groups);
        marks.push((key, consumed));
    }

    {
        let conn = db.conn.lock().unwrap();
        for c in groups {
            if c.gen.input + c.gen.output == 0 || c.gen.model.as_deref() == Some("<synthetic>") {
                continue;
            }
            record_gen(&conn, account.as_deref(), &c.gen, c.start.max(c.end - 600), c.end);
        }
    }
    for (key, off) in marks {
        let _ = db.set_setting(&key, &off.to_string());
    }
}

fn cl_off_key(path: &std::path::Path) -> String {
    format!("cl_off:{}", path.to_string_lossy())
}

// ---- WorkBuddy：读本地会话 jsonl ----
// ~/.workbuddy/projects/**/*.jsonl（含 subagents）里带 providerData.usage 的行是一次完整的模型请求
// （无流式重复行，providerData.messageId 唯一）。inputTokens 已含缓存，口径同 OpenAI。
// 没有可切换账号：按模型归档，账号键 workbuddy:<model>，起点取上一行时间戳。

pub const WORKBUDDY_PREFIX: &str = "workbuddy:";

fn ingest_workbuddy(db: &Db) {
    let Some(root) = dirs::home_dir().map(|h| h.join(".workbuddy/projects")) else {
        return;
    };
    let mut files = Vec::new();
    claude_jsonl_files(&root, 3, &mut files);
    if db.get_setting("wb_since").ok().flatten().is_none() {
        // 与其它工具一致：现有历史不算，以当前文件长度为基线
        let _ = db.set_setting("wb_since", &crate::models::now_ts().to_string());
        for p in files {
            if let Ok(m) = std::fs::metadata(&p) {
                let _ = db.set_setting(&wb_off_key(&p), &m.len().to_string());
            }
        }
        return;
    }

    let mut gens: Vec<(String, AgGen, i64, i64)> = Vec::new();
    let mut marks: Vec<(String, u64)> = Vec::new();
    for path in files {
        let key = wb_off_key(&path);
        let mut offset: u64 = db.get_setting(&key).ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(0);
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.len() < offset {
            offset = 0;
        }
        if meta.len() == offset {
            continue;
        }
        let Ok(mut f) = std::fs::File::open(&path) else { continue };
        if f.seek(SeekFrom::Start(offset)).is_err() {
            continue;
        }
        let mut reader = BufReader::new(f);
        let mut pos = offset;
        let mut prev_ts: Option<i64> = None;
        loop {
            let mut line = String::new();
            let n = match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if !line.ends_with('\n') {
                break; // 末尾半行：下次再读
            }
            pos += n as u64;
            let Ok(r) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                continue;
            };
            let ts = r.get("timestamp").and_then(|v| v.as_i64()).map(|ms| ms / 1000);
            if let (Some(g), Some(ts)) = (parse_wb_gen(&r), ts) {
                let model = g.model.clone().unwrap_or_else(|| "unknown".into());
                gens.push((model, g, prev_ts.unwrap_or(ts).min(ts), ts));
            }
            if ts.is_some() {
                prev_ts = ts;
            }
        }
        marks.push((key, pos));
    }
    {
        let conn = db.conn.lock().unwrap();
        for (model, g, start, end) in gens {
            let account = format!("{WORKBUDDY_PREFIX}{model}");
            record_gen(&conn, Some(&account), &g, start.max(end - 600), end);
        }
    }
    for (key, off) in marks {
        let _ = db.set_setting(&key, &off.to_string());
    }
}

fn parse_wb_gen(r: &serde_json::Value) -> Option<AgGen> {
    let pd = r.get("providerData")?;
    let u = pd.get("usage").filter(|u| u.is_object())?;
    let i = |k: &str| u.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
    let detail = |arr: &str, k: &str| {
        u.get(arr)
            .and_then(|a| a.as_array())
            .map(|a| a.iter().filter_map(|d| d.get(k)?.as_i64()).sum::<i64>())
            .unwrap_or(0)
    };
    let g = AgGen {
        resp_id: format!("wb:{}", pd.get("messageId")?.as_str()?),
        model: pd.get("model").and_then(|v| v.as_str()).map(String::from),
        input: i("inputTokens"),
        output: i("outputTokens"),
        cache_read: detail("inputTokensDetails", "cached_tokens"),
        reasoning: detail("outputTokensDetails", "reasoning_tokens"),
    };
    (g.input + g.output > 0).then_some(g)
}

fn wb_off_key(path: &std::path::Path) -> String {
    format!("wb_off:{}", path.to_string_lossy())
}

// ---- 共享：基于文件字节偏移的增量扫描 ----

fn scan_new_lines<F>(db: &Db, off_prefix: &str, files: &[PathBuf], mut on_line: F) -> Vec<(String, u64)>
where
    F: FnMut(&std::path::Path, u64, &str),
{
    let mut marks = Vec::new();
    for path in files {
        let key = format!("{off_prefix}{}", path.to_string_lossy());
        let mut offset: u64 = db
            .get_setting(&key)
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let Ok(meta) = std::fs::metadata(path) else { continue };
        if meta.len() < offset {
            offset = 0;
        }
        if meta.len() == offset {
            continue;
        }
        let Ok(mut f) = std::fs::File::open(path) else { continue };
        if f.seek(SeekFrom::Start(offset)).is_err() {
            continue;
        }
        let mut reader = BufReader::new(f);
        let mut pos = offset;
        loop {
            let mut line = String::new();
            let n = match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if !line.ends_with('\n') {
                break; // 末尾半行：下次再读
            }
            let line_off = pos;
            pos += n as u64;
            on_line(path, line_off, &line);
        }
        marks.push((key, pos));
    }
    marks
}

fn commit_zero_token_requests(db: &Db, gens: Vec<(String, AgGen, i64)>, marks: Vec<(String, u64)>) {
    if !gens.is_empty() {
        let conn = db.conn.lock().unwrap();
        for (account, g, ts) in gens {
            record_gen(&conn, Some(&account), &g, ts, ts);
        }
    }
    for (key, off) in marks {
        let _ = db.set_setting(&key, &off.to_string());
    }
}

// ---- Qoder CN：读本地会话 jsonl，仅统计请求次数（本地 token 字段均为 0） ----
// ~/.qoder-cn/projects/**/*.jsonl（含 subagents）里 type=="assistant" 且带 message.usage 的行
// 为一次完整模型响应（同一 message.id 的中间流式块无 usage）；按 request_id / message.id 去重，
// 按模型归档为 qoder:<model>。

pub const QODER_PREFIX: &str = "qoder:";

fn ingest_qoder(db: &Db) {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let mut files = Vec::new();
    for rel in [".qoder-cn/projects", ".qoder/projects"] {
        claude_jsonl_files(&home.join(rel), 4, &mut files);
    }

    let mut gens = Vec::new();
    let marks = scan_new_lines(db, "qd_off:", &files, |_path, _off, line| {
        let Ok(r) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            return;
        };
        if r.get("type").and_then(|v| v.as_str()) != Some("assistant") {
            return;
        }
        let Some(ts) = r.get("timestamp").and_then(rfc3339_ts) else {
            return;
        };
        let Some(msg) = r.get("message") else {
            return;
        };
        let Some(usage) = msg.get("usage").filter(|u| u.is_object()) else {
            return;
        };
        if usage.get("billable").and_then(|v| v.as_bool()) == Some(false) {
            return;
        }
        let Some(id) = usage
            .get("request_id")
            .and_then(|v| v.as_str())
            .or_else(|| msg.get("id").and_then(|v| v.as_str()))
        else {
            return;
        };
        let model = msg
            .get("model")
            .and_then(|v| v.as_str())
            .filter(|m| !m.is_empty() && *m != "<synthetic>");
        let account = format!("{QODER_PREFIX}{}", model.unwrap_or("Qoder"));
        gens.push((
            account,
            AgGen {
                resp_id: format!("qd:{id}"),
                model: model.map(String::from),
                input: 0,
                output: 0,
                cache_read: 0,
                reasoning: 0,
            },
            ts,
        ));
    });
    commit_zero_token_requests(db, gens, marks);
}

// ---- Gemini 桌面端 APP：读缓存诊断日志，仅统计发送请求次数 ----
// ~/Library/Caches/com.google.GeminiMacOS/Logs/diagnostic*.log 里：
// 1. 每次提交对话打印 `YYYYMMDD-HHMMSS.mmm ... [Stream] SEND#4: commitRequest`
// 2. Agent/Cowork 模式下每轮本地工具执行回传打印 `... [RemoteControl] Sent tool result`（触发下一次模型推理）
// 按文件名 + 字节偏移去重；使用 `gm2_off:` 水位线以便升级后自动回补历史工具轮次（已入账的 commitRequest 会被 ag_seen 去重）。

pub const GEMINI_APP_PREFIX: &str = "gemini_app:";
const GEMINI_APP_ACCOUNT: &str = "gemini_app:桌面端";

fn parse_gemini_log_ts(line: &str) -> Option<i64> {
    let prefix = line.get(..15)?;
    let ndt = NaiveDateTime::parse_from_str(prefix, "%Y%m%d-%H%M%S").ok()?;
    Local.from_local_datetime(&ndt).earliest().map(|d| d.timestamp())
}

fn is_gemini_request_line(line: &str) -> bool {
    line.contains("[Stream] SEND#4: commitRequest")
        || line.contains("[RemoteControl] Sent tool result")
}

fn ingest_gemini_app(db: &Db) {
    let Some(dir) = dirs::home_dir().map(|h| h.join("Library/Caches/com.google.GeminiMacOS/Logs"))
    else {
        return;
    };
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("diagnostic") && n.ends_with(".log"))
        })
        .collect();

    let mut gens = Vec::new();
    let marks = scan_new_lines(db, "gm2_off:", &files, |path, line_off, line| {
        if !is_gemini_request_line(line) {
            return;
        }
        let Some(ts) = parse_gemini_log_ts(line) else {
            return;
        };
        let fname = path.file_name().unwrap_or_default().to_string_lossy();
        gens.push((
            GEMINI_APP_ACCOUNT.to_string(),
            AgGen {
                resp_id: format!("gm:{fname}:{line_off}"),
                model: None,
                input: 0,
                output: 0,
                cache_read: 0,
                reasoning: 0,
            },
            ts,
        ));
    });
    commit_zero_token_requests(db, gens, marks);
}

// ---- Codex：读本地 rollout jsonl（桌面端 / CLI / exec 共用）----
// ~/.codex/sessions/**/rollout-*.jsonl 里 event_msg/token_count 的 info.last_token_usage 是单次请求用量
// （input 已含 cached_input，reasoning 是 output 的子集，口径与库里一致）。
// 起点取该事件之前一行的时间戳，终点取事件自身时间戳。

fn ingest_codex(db: &Db) {
    let now = crate::models::now_ts();
    let Some(root) = dirs::home_dir().map(|h| h.join(".codex/sessions")) else {
        return;
    };
    let mut files = Vec::new();
    claude_jsonl_files(&root, 4, &mut files);
    if db.get_setting("cx_since").ok().flatten().is_none() {
        // 现有会话的历史一律不算：以当前文件长度为基线
        let _ = db.set_setting("cx_since", &now.to_string());
        for p in files {
            if let Ok(m) = std::fs::metadata(&p) {
                let _ = db.set_setting(&format!("cx_off:{}", p.to_string_lossy()), &m.len().to_string());
            }
        }
        return;
    }

    let account = active_account(db, "codex");
    let mut gens: Vec<(AgGen, i64, i64)> = Vec::new();
    let mut marks: Vec<(String, u64)> = Vec::new();
    for path in files {
        let key = format!("cx_off:{}", path.to_string_lossy());
        let mut offset: u64 = db.get_setting(&key).ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(0);
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.len() < offset {
            offset = 0;
        }
        if meta.len() == offset {
            continue;
        }
        let Ok(mut f) = std::fs::File::open(&path) else { continue };
        if f.seek(SeekFrom::Start(offset)).is_err() {
            continue;
        }
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
        let mut reader = BufReader::new(f);
        let mut pos = offset;
        // 模型名只在每轮的 turn_context 里出现一次；增量扫描从中途开始读时看不到它，
        // 所以按文件记住最近一次的模型
        let model_key = format!("cx_model:{}", path.to_string_lossy());
        let (mut prev_ts, mut model, mut prev_total): (Option<i64>, Option<String>, Option<serde_json::Value>) =
            (None, db.get_setting(&model_key).ok().flatten(), None);
        loop {
            let mut line = String::new();
            let n = match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if !line.ends_with('\n') {
                break; // 末尾半行：下次再读
            }
            let line_off = pos;
            pos += n as u64;
            let Ok(r) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                continue;
            };
            let ts = r.get("timestamp").and_then(rfc3339_ts);
            let payload = r.get("payload");
            if r.get("type").and_then(|v| v.as_str()) == Some("turn_context") {
                if let Some(m) = payload.and_then(|p| p.get("model")).and_then(|v| v.as_str()) {
                    model = Some(m.to_string());
                }
            }
            let info = payload
                .filter(|p| p.get("type").and_then(|v| v.as_str()) == Some("token_count"))
                .and_then(|p| p.get("info"))
                .filter(|i| i.is_object());
            if let (Some(info), Some(ts)) = (info, ts) {
                // 同一份累计值重复出现的事件不重复计
                let total = info.get("total_token_usage").cloned();
                let last = info.get("last_token_usage");
                if total != prev_total {
                    if let Some(u) = last {
                        let i = |k: &str| u.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
                        let ordinal = r.get("ordinal").and_then(|v| v.as_i64()).unwrap_or(line_off as i64);
                        let g = AgGen {
                            resp_id: format!("cx:{stem}:{ordinal}"),
                            model: model.clone(),
                            input: i("input_tokens"),
                            output: i("output_tokens"),
                            cache_read: i("cached_input_tokens"),
                            reasoning: i("reasoning_output_tokens"),
                        };
                        if g.input + g.output > 0 {
                            let start = prev_ts.unwrap_or(ts).clamp(ts - 600, ts);
                            gens.push((g, start, ts));
                        }
                    }
                }
                prev_total = total;
            }
            if ts.is_some() {
                prev_ts = ts;
            }
        }
        if let Some(m) = &model {
            let _ = db.set_setting(&model_key, m);
        }
        marks.push((key, pos));
    }

    {
        let conn = db.conn.lock().unwrap();
        for (g, start, end) in &gens {
            record_gen(&conn, account.as_deref(), g, *start, *end);
        }
    }
    for (key, off) in marks {
        let _ = db.set_setting(&key, &off.to_string());
    }
}

/// 增量扫描 Antigravity 对话库入账，归属到当前登录的 Antigravity 账号（email）。
/// 首次运行只设水位线、不回灌历史（历史无法确定属于哪个账号）；
/// 切换账号前必须先调用一次，保证切换前产生的用量记在旧账号上。
fn ingest_antigravity(db: &Db) {
    let now = crate::models::now_ts();
    let since: i64 = match db.get_setting("ag_since").ok().flatten().and_then(|v| v.parse().ok()) {
        Some(v) => v,
        None => {
            let _ = db.set_setting("ag_since", &now.to_string());
            let _ = db.set_setting("ag_scan_ts", &now.to_string());
            // 现有对话库的历史一律不算：以当前最大 idx 为基线
            for path in ag_db_files() {
                if let Some(src) = ag_open(&path) {
                    let max: Option<i64> = src
                        .query_row("SELECT MAX(idx) FROM gen_metadata", [], |r| r.get(0))
                        .ok()
                        .flatten();
                    if let Some(m) = max {
                        let _ = db.set_setting(&ag_idx_key(&path), &m.to_string());
                    }
                }
            }
            return;
        }
    };
    let scan_from: i64 = db
        .get_setting("ag_scan_ts")
        .ok()
        .flatten()
        .and_then(|v| v.parse().ok())
        .unwrap_or(since);
    // 文件 mtime 在水位线（留 5s 余量）之后的库才可能有新生成
    let dbs: Vec<PathBuf> = ag_db_files()
        .into_iter()
        .filter(|p| {
            std::fs::metadata(p)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .is_some_and(|d| d.as_secs() as i64 >= scan_from - 5)
        })
        .collect();
    if dbs.is_empty() {
        let _ = db.set_setting("ag_scan_ts", &now.to_string());
        return;
    }

    // 先取账号再加锁：list_profiles 内部也要拿 conn 锁
    let account = active_account(db, "google");

    let mut gens: Vec<(AgGen, i64, i64)> = Vec::new();
    let mut marks: Vec<(String, i64)> = Vec::new();
    for path in dbs {
        let Some(src) = ag_open(&path) else { continue };
        let key = ag_idx_key(&path);
        let from: i64 = db
            .get_setting(&key)
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(-1);
        let Ok(mut stmt) =
            src.prepare("SELECT idx, data FROM gen_metadata WHERE idx > ?1 ORDER BY idx")
        else {
            continue;
        };
        let rows: Vec<(i64, Vec<u8>)> = stmt
            .query_map([from], |r| Ok((r.get(0)?, r.get(1)?)))
            .map(|it| it.flatten().collect())
            .unwrap_or_default();
        let mut done = from;
        for (idx, data) in rows {
            if let Some(g) = parse_ag_gen(&data).filter(|g| g.input + g.output > 0) {
                // 对应 step 还没落盘就停在这里，下轮重试；没有时间信息的宁可丢也不把历史算进来
                let Some((start, end)) = ag_gen_span(&src, &g.resp_id) else {
                    break;
                };
                if end >= since {
                    gens.push((g, start, end));
                }
            }
            done = idx;
        }
        if done > from {
            marks.push((key, done));
        }
    }

    {
        let conn = db.conn.lock().unwrap();
        for (g, start, end) in gens {
            record_gen(&conn, account.as_deref(), &g, start, end);
        }
    }
    for (key, idx) in marks {
        let _ = db.set_setting(&key, &idx.to_string());
    }
    let _ = db.set_setting("ag_scan_ts", &now.to_string());
}

/// 按账号聚合 24h / 7d / 30d 用量与最近速度（数据在 token_usage / token_ticks 表）
pub fn token_stats(db: &Db) -> Vec<AccountTokenStats> {
    ingest(db);
    let conn = db.conn.lock().unwrap();
    let now = crate::models::now_ts();
    let (h24, d7, d30) = (now - 86400, now - 7 * 86400, now - 30 * 86400);

    let mut out: Vec<AccountTokenStats> = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT account,
                SUM(CASE WHEN ts >= ?1 THEN input ELSE 0 END),
                SUM(CASE WHEN ts >= ?1 THEN output ELSE 0 END),
                SUM(CASE WHEN ts >= ?1 THEN cache_read ELSE 0 END),
                SUM(CASE WHEN ts >= ?1 THEN 1 ELSE 0 END),
                SUM(CASE WHEN ts >= ?2 THEN input ELSE 0 END),
                SUM(CASE WHEN ts >= ?2 THEN output ELSE 0 END),
                SUM(CASE WHEN ts >= ?2 THEN cache_read ELSE 0 END),
                SUM(CASE WHEN ts >= ?2 THEN 1 ELSE 0 END),
                SUM(CASE WHEN ts >= ?3 THEN input ELSE 0 END),
                SUM(CASE WHEN ts >= ?3 THEN output ELSE 0 END),
                SUM(CASE WHEN ts >= ?3 THEN cache_read ELSE 0 END),
                SUM(CASE WHEN ts >= ?3 THEN 1 ELSE 0 END)
         FROM token_usage WHERE account IS NOT NULL GROUP BY account",
    ) {
        if let Ok(rows) = stmt.query_map(rusqlite::params![h24, d7, d30], |r| {
            Ok(AccountTokenStats {
                account_id: r.get(0)?,
                h24: UsageWindow {
                    input: r.get(1)?,
                    output: r.get(2)?,
                    cache_read: r.get(3)?,
                    requests: r.get(4)?,
                },
                d7: UsageWindow {
                    input: r.get(5)?,
                    output: r.get(6)?,
                    cache_read: r.get(7)?,
                    requests: r.get(8)?,
                },
                d30: UsageWindow {
                    input: r.get(9)?,
                    output: r.get(10)?,
                    cache_read: r.get(11)?,
                    requests: r.get(12)?,
                },
                speed: None,
            })
        }) {
            for r in rows.flatten() {
                out.push(r);
            }
        }
    }

    // 速度：token_ticks 按秒回填的真实 output tokens，取最近一个有产出的秒
    if let Ok(mut stmt) = conn.prepare(
        "SELECT account, ts, SUM(out) FROM token_ticks
         WHERE account IS NOT NULL GROUP BY account, ts",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        }) {
            let mut latest: std::collections::HashMap<String, (i64, i64)> = Default::default();
            for (account, ts, n) in rows.flatten() {
                let e = latest.entry(account).or_insert((0, 0));
                if ts > e.0 {
                    *e = (ts, n);
                } else if ts == e.0 {
                    e.1 += n;
                }
            }
            for u in &mut out {
                if let Some(&(sec, tokens)) = latest.get(&u.account_id) {
                    u.speed = Some(SpeedInfo {
                        tokens_per_sec: tokens,
                        as_of: sec,
                        live: now - sec <= 60,
                    });
                }
            }
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;

    /// 这两个入账测试都要改 HOME，必须串行
    static HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn varint(mut v: u64) -> Vec<u8> {
        let mut o = vec![];
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                o.push(b);
                return o;
            }
            o.push(b | 0x80);
        }
    }
    fn int(n: u64, v: u64) -> Vec<u8> {
        [varint(n << 3), varint(v)].concat()
    }
    fn bytes(n: u64, b: &[u8]) -> Vec<u8> {
        [varint(n << 3 | 2), varint(b.len() as u64), b.to_vec()].concat()
    }

    #[test]
    fn parses_antigravity_generation_usage() {
        let usage = [
            int(1, 1318),
            int(2, 3000),
            int(3, 610),
            int(5, 20000),
            bytes(7, b"bot-abc"),
            int(10, 37),
        ]
        .concat();
        let inner = [int(3, 1318), bytes(4, &usage), bytes(19, b"gemini-x")].concat();
        let g = parse_ag_gen(&bytes(1, &inner)).unwrap();
        assert_eq!(g.resp_id, "bot-abc");
        assert_eq!(g.model.as_deref(), Some("gemini-x"));
        assert_eq!((g.input, g.output, g.cache_read, g.reasoning), (23000, 610, 20000, 37));
    }

    fn ts(sec: u64) -> Vec<u8> {
        int(1, sec)
    }

    fn add_gen(c: &rusqlite::Connection, idx: i64, id: &str, out: u64, start: u64, end: u64) {
        let usage = [int(2, 100), int(3, out), bytes(7, id.as_bytes())].concat();
        let inner = [bytes(4, &usage), bytes(19, b"m")].concat();
        c.execute("INSERT INTO gen_metadata (idx, data) VALUES (?1, ?2)", rusqlite::params![idx, bytes(1, &inner)]).unwrap();
        let meta = [bytes(1, &ts(start)), bytes(6, &ts(end)), bytes(35, id.as_bytes())].concat();
        c.execute("INSERT INTO steps (idx, metadata) VALUES (?1, ?2)", rusqlite::params![idx, meta]).unwrap();
    }

    #[test]
    #[cfg_attr(windows, ignore)]
    fn antigravity_ingest_baselines_history_then_counts_new_once() {
        let _g = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!("wswitch-aghome-{}", uuid::Uuid::new_v4()));
        let conv = home.join(".gemini/antigravity/conversations");
        std::fs::create_dir_all(&conv).unwrap();
        std::env::set_var("HOME", &home);
        let src = rusqlite::Connection::open(conv.join("c1.db")).unwrap();
        src.execute_batch(
            "CREATE TABLE gen_metadata (idx integer PRIMARY KEY, data blob);
             CREATE TABLE steps (idx integer PRIMARY KEY, metadata blob);",
        )
        .unwrap();
        let now = crate::models::now_ts() as u64;
        add_gen(&src, 0, "bot-old", 999, now - 100, now - 90);

        let db = Db::open_path(home.join("w.db")).unwrap();
        db.upsert_profile(&crate::models::Profile {
            id: "g1".into(),
            tool: "google".into(),
            name: "G".into(),
            kind: "oauth_google".into(),
            payload: serde_json::json!({"email": "a@x.com"}),
            base_url: None,
            is_active: true,
            sort_index: 0,
        })
        .unwrap();
        db.set_active("google", "g1").unwrap();

        ingest_antigravity(&db); // 首次：只建基线
        add_gen(&src, 1, "bot-new", 10, now, now + 1);
        std::thread::sleep(Duration::from_millis(1100));
        ingest_antigravity(&db);
        ingest_antigravity(&db); // 重复扫描不应重复入账

        let stats = token_stats(&db);
        let a = stats.iter().find(|s| s.account_id == "google:a@x.com").unwrap();
        assert_eq!((a.h24.input, a.h24.output, a.h24.requests), (100, 10, 1));
        assert_eq!(a.speed.as_ref().map(|s| s.tokens_per_sec), Some(5));
    }

    #[test]
    #[cfg_attr(windows, ignore)]
    fn claude_ingest_baselines_dedupes_and_defers_fresh_tail() {
        let _g = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!("wswitch-clhome-{}", uuid::Uuid::new_v4()));
        let dir = home.join(".claude/projects/p");
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("HOME", &home);
        let file = dir.join("s.jsonl");
        let line = |id: &str, secs_ago: i64, out: i64| {
            let t = chrono::DateTime::from_timestamp(crate::models::now_ts() - secs_ago, 0).unwrap().to_rfc3339();
            format!(
                "{{\"timestamp\":\"{t}\",\"message\":{{\"id\":\"{id}\",\"model\":\"m\",\"usage\":{{\"input_tokens\":2,\"cache_read_input_tokens\":8,\"cache_creation_input_tokens\":10,\"output_tokens\":{out}}}}}}}\n"
            )
        };
        std::fs::write(&file, line("old", 500, 999)).unwrap();

        let db = Db::open_path(home.join("w.db")).unwrap();
        ingest_claude(&db); // 基线
        let mut body = std::fs::read_to_string(&file).unwrap();
        body += &line("a", 100, 5);
        body += &line("a", 98, 40); // 流式重复行，取最后一行
        body += &line("b", 1, 7); // 刚写完，延后
        std::fs::write(&file, body).unwrap();
        ingest_claude(&db);
        ingest_claude(&db);

        let conn = db.conn.lock().unwrap();
        let (n, out, inp): (i64, i64, i64) = conn
            .query_row("SELECT COUNT(*), SUM(output), SUM(input) FROM token_usage", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        assert_eq!((n, out, inp), (1, 40, 20));
    }

    #[test]
    #[cfg_attr(windows, ignore)]
    fn workbuddy_ingest_baselines_history_and_counts_each_message_once() {
        let _g = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!("wswitch-wbhome-{}", uuid::Uuid::new_v4()));
        let dir = home.join(".workbuddy/projects/p/sess/subagents");
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("HOME", &home);
        let file = dir.join("agent.jsonl");
        let line = |id: &str, out: i64| {
            let ms = crate::models::now_ts() * 1000;
            format!(
                "{{\"timestamp\":{ms},\"type\":\"function_call\",\"providerData\":{{\"messageId\":\"{id}\",\"model\":\"hy3\",\"usage\":{{\"requests\":1,\"inputTokens\":100,\"outputTokens\":{out},\"inputTokensDetails\":[{{\"cached_tokens\":60}}],\"outputTokensDetails\":[{{\"reasoning_tokens\":3}}]}}}}}}\n"
            )
        };
        std::fs::write(&file, line("old", 999)).unwrap();

        let db = Db::open_path(home.join("w.db")).unwrap();
        ingest_workbuddy(&db); // 基线
        let mut body = std::fs::read_to_string(&file).unwrap();
        body += &line("a", 5);
        body += &line("b", 7);
        body += "{\"timestamp\":1,\"type\":\"message\""; // 半行：延后
        std::fs::write(&file, body).unwrap();
        ingest_workbuddy(&db);
        ingest_workbuddy(&db);

        let conn = db.conn.lock().unwrap();
        let (n, out, inp, cr, acc): (i64, i64, i64, i64, String) = conn
            .query_row(
                "SELECT COUNT(*), SUM(output), SUM(input), SUM(cache_read), MAX(account) FROM token_usage",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!((n, out, inp, cr), (2, 12, 200, 120));
        assert_eq!(acc, "workbuddy:hy3");
    }

    #[test]
    #[cfg_attr(windows, ignore)]
    fn qoder_ingest_backfills_history_and_counts_unique_requests() {
        let _g = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!("wswitch-qdhome-{}", uuid::Uuid::new_v4()));
        let dir = home.join(".qoder-cn/projects/p/sess/subagents");
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("HOME", &home);
        let file = dir.join("agent.jsonl");
        let ts = chrono::DateTime::from_timestamp(crate::models::now_ts(), 0)
            .unwrap()
            .to_rfc3339();
        let line = |req_id: &str, model: &str, billable: bool| {
            format!(
                "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"message\":{{\"id\":\"msg-{req_id}\",\"model\":\"{model}\",\"usage\":{{\"request_id\":\"{req_id}\",\"billable\":{billable},\"input_tokens\":0,\"output_tokens\":0}}}}}}\n"
            )
        };
        std::fs::write(&file, line("old", "qfmodel", true)).unwrap();

        let db = Db::open_path(home.join("w.db")).unwrap();
        ingest_qoder(&db); // 首次即回灌现有历史

        let mut body = std::fs::read_to_string(&file).unwrap();
        // 中间流式块没有 usage，不计入
        body += &format!("{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"message\":{{\"id\":\"msg-r1\",\"model\":\"qfmodel\"}}}}\n");
        body += &line("r1", "qfmodel", true);
        body += &line("r1", "qfmodel", true); // 重复 request_id 去重
        body += &line("r2", "auto", true);
        body += &line("r3", "qfmodel", false); // 非计费跳过
        std::fs::write(&file, body).unwrap();
        ingest_qoder(&db);
        ingest_qoder(&db);

        let conn = db.conn.lock().unwrap();
        let (n, inp, out): (i64, i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), SUM(input), SUM(output) FROM token_usage",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((n, inp, out), (3, 0, 0));
        let accs: Vec<String> = conn
            .prepare("SELECT account FROM token_usage ORDER BY account")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(accs, vec!["qoder:auto", "qoder:qfmodel", "qoder:qfmodel"]);
    }

    #[test]
    #[cfg_attr(windows, ignore)]
    fn gemini_app_ingest_backfills_history_and_counts_commit_requests() {
        let _g = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!("wswitch-gmhome-{}", uuid::Uuid::new_v4()));
        let dir = home.join("Library/Caches/com.google.GeminiMacOS/Logs");
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("HOME", &home);
        let file = dir.join("diagnostic20261203-112045-A925.log");
        let log_line = "20261203-112045.100 [com.apple.root] [RobinProcessQueryStreamer.swift openTurn:672] [Stream] SEND#4: commitRequest\n";
        std::fs::write(&file, log_line).unwrap();

        let db = Db::open_path(home.join("w.db")).unwrap();
        ingest_gemini_app(&db); // 首次即回灌现有历史

        let mut body = std::fs::read_to_string(&file).unwrap();
        body += "20261203-112100.000 [com.apple.root] [Stream] SEND#1: initialRequest\n";
        body += "20261203-112100.010 [com.apple.root] [Stream] SEND#4: commitRequest\n";
        body += "20261203-112105.000 [com.apple.root] [RemoteControl] Received tool call with 1 function(s)\n";
        body += "20261203-112106.000 [com.apple.root] [RemoteControl] Sent tool result\n";
        body += "20261203-112200.020 [com.apple.root] [Stream] SEND#4: commitRequest\n";
        std::fs::write(&file, body).unwrap();

        // 模拟日志轮转新建第二个文件
        let file2 = dir.join("diagnostic20261203-154757-2945.log");
        std::fs::write(&file2, "20261203-154758.000 [com.apple.root] [Stream] SEND#4: commitRequest\n").unwrap();

        ingest_gemini_app(&db);
        ingest_gemini_app(&db);

        let conn = db.conn.lock().unwrap();
        let (n, acc): (i64, String) = conn
            .query_row(
                "SELECT COUNT(*), MAX(account) FROM token_usage",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(n, 5);
        assert_eq!(acc, "gemini_app:桌面端");
    }

    #[test]
    #[cfg_attr(windows, ignore)]
    fn codex_ingest_remembers_model_across_incremental_scans() {
        let _g = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!("wswitch-cxmodel-{}", uuid::Uuid::new_v4()));
        let dir = home.join(".codex/sessions/2026/11/13");
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("HOME", &home);
        let file = dir.join("rollout-x.jsonl");
        let ev = |ord: i64, total: i64| {
            let t = chrono::DateTime::from_timestamp(crate::models::now_ts() - 100 + ord, 0).unwrap().to_rfc3339();
            format!("{{\"timestamp\":\"{t}\",\"ordinal\":{ord},\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":{total}}},\"last_token_usage\":{{\"input_tokens\":10,\"cached_input_tokens\":5,\"output_tokens\":2,\"reasoning_output_tokens\":0}}}}}}}}\n")
        };
        std::fs::write(&file, "").unwrap();
        let db = Db::open_path(home.join("w.db")).unwrap();
        ingest_codex(&db); // 基线
        let mut body = "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-x\"}}\n".to_string();
        body += &ev(1, 12);
        std::fs::write(&file, &body).unwrap();
        ingest_codex(&db);
        body += &ev(2, 24); // 第二次扫描从中途开始，读不到 turn_context
        std::fs::write(&file, &body).unwrap();
        ingest_codex(&db);

        let conn = db.conn.lock().unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM token_usage WHERE model = 'gpt-x'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    #[cfg_attr(windows, ignore)]
    fn codex_ingest_reads_token_count_events_once() {
        let _g = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!("wswitch-cxhome-{}", uuid::Uuid::new_v4()));
        let dir = home.join(".codex/sessions/2026/11/04");
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("HOME", &home);
        let file = dir.join("rollout-x.jsonl");
        let now = crate::models::now_ts();
        let t = |ago: i64| chrono::DateTime::from_timestamp(now - ago, 0).unwrap().to_rfc3339();
        let ev = |ago: i64, ord: i64, inp: i64, out: i64, total: i64| {
            format!("{{\"timestamp\":\"{}\",\"ordinal\":{ord},\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":{total}}},\"last_token_usage\":{{\"input_tokens\":{inp},\"cached_input_tokens\":{},\"output_tokens\":{out},\"reasoning_output_tokens\":1}}}}}}}}\n", t(ago), inp / 2)
        };
        std::fs::write(&file, ev(500, 1, 999, 999, 1998)).unwrap();

        let db = Db::open_path(home.join("w.db")).unwrap();
        ingest_codex(&db); // 基线
        let mut body = std::fs::read_to_string(&file).unwrap();
        body += &format!("{{\"timestamp\":\"{}\",\"type\":\"turn_context\",\"payload\":{{\"model\":\"gpt-x\"}}}}\n", t(20));
        body += &ev(10, 2, 100, 20, 120);
        body += &ev(9, 3, 100, 20, 120); // 累计值未变：重复事件
        body += "{\"timestamp\":\"2026-01-01T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":null}}\n";
        std::fs::write(&file, body).unwrap();
        ingest_codex(&db);
        ingest_codex(&db);

        let conn = db.conn.lock().unwrap();
        let (n, inp, out, cr, model): (i64, i64, i64, i64, String) = conn
            .query_row(
                "SELECT COUNT(*), SUM(input), SUM(output), SUM(cache_read), MAX(model) FROM token_usage",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!((n, inp, out, cr, model.as_str()), (1, 100, 20, 50, "gpt-x"));
    }

    #[test]
    fn truncated_protobuf_is_ignored() {
        assert!(parse_ag_gen(&[0x0a, 0xff]).is_none());
        assert!(parse_ag_gen(&[]).is_none());
    }

    #[test]
    #[ignore = "reads the local Antigravity conversations"]
    fn real_conversation_dbs_parse() {
        let mut n = 0;
        for e in std::fs::read_dir(ag_dir().unwrap()).unwrap().flatten() {
            let Ok(c) = rusqlite::Connection::open_with_flags(
                e.path(),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            ) else {
                continue;
            };
            let Ok(mut st) = c.prepare("SELECT data FROM gen_metadata") else {
                continue;
            };
            let rows: Vec<Vec<u8>> = st.query_map([], |r| r.get(0)).unwrap().flatten().collect();
            for d in rows {
                if let Some(g) = parse_ag_gen(&d) {
                    if let Some((s, t)) = ag_gen_span(&c, &g.resp_id) {
                        n += 1;
                        if n <= 5 {
                            println!("{} in={} out={} span={}s", g.resp_id, g.input, g.output, t - s);
                        }
                    }
                }
            }
        }
        println!("parsed with span: {n}");
        assert!(n > 0);
    }
}
