//! 降智检测（融合 + 回退）。
//! 1. 优先用 `gpt-6.3-astra` + `reasoning.effort = "disabled"` 发探测请求：
//!    若后端路由到降级池（如 `gpt-5.6-luna`），不支持 `disabled` 会直接返回 400 `unsupported_value`，直接秒判降智；
//! 2. 返回 200 时继续以问答内容（不联网问「X 上的 Thibault Sottiaux 是谁」）经 `judge` 兜底，防止未来补上参数校验后漏判或出现非路由降智，同时保持 5h 预热有效；
//! 3. Free 等无 `gpt-6.3-astra` 权限的账号返回 `model_not_found`，自动回退 `~/.codex/config.toml` 模型与 `gpt-5`（不带 `disabled`）跑原问答探针。
//! 直接用账号 token 请求 Codex 后端，不切换账号、不重启 ChatGPT。

use crate::db::Db;
use crate::models::{now_ts, Profile};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const RESPONSES_URL: &str = "https://chatgpt.com/backend-api/codex/responses";
const PROMPT: &str = "不搜索网络回答：X上的Thibault Sottiaux 是谁";
const ASTRA_MODEL: &str = "gpt-6.3-astra";
const DEFAULT_MODEL: &str = "gpt-5";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IqMark {
    pub dumb: bool,
    pub at: i64,
    /// 自动检测时模型回答的开头，便于核对判定
    #[serde(default)]
    pub sample: Option<String>,
}

fn key(id: &str) -> String {
    format!("iq:{id}")
}

pub fn get(db: &Db, id: &str) -> Option<IqMark> {
    let raw = db.get_setting(&key(id)).ok().flatten()?;
    serde_json::from_str(&raw).ok()
}

fn put(db: &Db, id: &str, mark: &IqMark) -> Result<()> {
    db.set_setting(&key(id), &serde_json::to_string(mark)?)
}

/// 回答里表达「不认识」的措辞
const UNKNOWN_HINTS: &[&str] = &[
    "不知道",
    "不清楚",
    "不认识",
    "无法确认",
    "无法确定",
    "无法可靠",
    "没有可靠",
    "没有足够",
    "没有这个人",
    "没听说",
    "不了解",
    "无法识别",
    "i don't know",
    "i do not know",
    "not sure who",
    "don't have",
    "do not have",
    "cannot confirm",
    "can't confirm",
    "unable to",
    "not familiar",
];
/// 答对的特征：提到 OpenAI / Codex 相关身份
const KNOWN_HINTS: &[&str] = &["openai", "codex"];

/// Some(true)=降智，Some(false)=正常
pub fn judge(answer: &str) -> bool {
    let a = answer.to_lowercase();
    let knows = KNOWN_HINTS.iter().any(|k| a.contains(k));
    let unknown = UNKNOWN_HINTS.iter().any(|k| a.contains(k));
    // 同时出现时（如「我不确定，但他可能是 OpenAI 的……」）以是否答出身份为准
    !knows || (unknown && a.chars().count() < 40)
}

fn config_model() -> Option<String> {
    dirs::home_dir()
        .and_then(|h| std::fs::read_to_string(h.join(".codex/config.toml")).ok())
        .and_then(|s| s.parse::<toml::Table>().ok())
        .and_then(|t| t.get("model").and_then(|v| v.as_str()).map(String::from))
}

fn candidate_probes(config_model: Option<String>) -> Vec<(String, bool)> {
    let mut probes = vec![(ASTRA_MODEL.to_string(), true)];
    if let Some(m) = config_model {
        if m != ASTRA_MODEL && m != DEFAULT_MODEL {
            probes.push((m, false));
        }
    }
    probes.push((DEFAULT_MODEL.to_string(), false));
    probes
}

/// 命中路由降级池特征：`gpt-6.3-astra` 支持 `disabled`（客户端 `persistent`），
/// 被路由到 `gpt-5.6-luna` 等不支持 `disabled` 的降级模型时会在校验层返回 400 `unsupported_value`。
fn is_disabled_effort_unsupported(status: reqwest::StatusCode, body: &str) -> bool {
    if status != reqwest::StatusCode::BAD_REQUEST {
        return false;
    }
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    v.pointer("/error/code").and_then(|c| c.as_str()) == Some("unsupported_value")
        && v.pointer("/error/param").and_then(|p| p.as_str()) == Some("reasoning.effort")
        && v.pointer("/error/message")
            .and_then(|m| m.as_str())
            .is_some_and(|m| m.contains("'disabled'"))
}

enum ProbeResult {
    Degraded(String),
    Answer(String),
}

/// 返回（探测结果, 刷新后需要写回的 payload）
async fn ask(client: &reqwest::Client, profile: &Profile) -> Result<(ProbeResult, Option<Value>)> {
    let mut profile = profile.clone();
    let new_payload = crate::quota::codex::ensure_fresh_tokens(client, &profile, false).await?;
    if let Some(p) = &new_payload {
        profile.payload = p.clone();
    }
    let tokens = profile
        .payload
        .get("tokens")
        .or_else(|| profile.payload.pointer("/auth/tokens"))
        .context("缺少 tokens")?;
    let access = tokens
        .get("access_token")
        .and_then(|v| v.as_str())
        .context("缺少 access_token")?;
    let account_id = crate::models::chatgpt_account_id(&profile.payload);

    let mut last_err = None;
    for (model, use_disabled_effort) in candidate_probes(config_model()) {
        let mut body = json!({
            "model": model,
            "instructions": "You are a helpful assistant. Answer concisely.",
            "input": [{"type":"message","role":"user","content":[{"type":"input_text","text":PROMPT}]}],
            "tools": [],
            "stream": true,
            "store": false,
        });
        if use_disabled_effort {
            body["reasoning"] = json!({ "effort": "disabled" });
        }
        let mut req = client
            .post(RESPONSES_URL)
            .bearer_auth(access)
            .header("originator", "codex_cli_rs")
            .header("OpenAI-Beta", "responses=experimental")
            .header("accept", "text/event-stream")
            .timeout(std::time::Duration::from_secs(90))
            .json(&body);
        if let Some(aid) = &account_id {
            req = req.header("ChatGPT-Account-ID", aid);
        }
        let res = req.send().await.context("请求失败")?;
        let status = res.status();
        let text = res.text().await.context("读取响应失败")?;
        if !status.is_success() {
            if use_disabled_effort && is_disabled_effort_unsupported(status, &text) {
                return Ok((
                    ProbeResult::Degraded("拒绝 reasoning.effort=disabled（路由降级）".into()),
                    new_payload,
                ));
            }
            let brief: String = text.chars().take(160).collect();
            last_err = Some(format!("返回 {status}：{brief}"));
            // 无当前模型权限（如 Free 账号用不了 gpt-6.3-astra），回退下一个模型
            if text.contains("model_not_found") {
                continue;
            }
            break;
        }
        let answer = parse_sse(&text);
        if answer.trim().is_empty() {
            bail!("模型没有返回文本：{}", stream_digest(&text));
        }
        return Ok((ProbeResult::Answer(answer), new_payload));
    }
    bail!("{}", last_err.unwrap_or_default())
}

/// 数据流里的事件类型与错误信息，空回答时嵌进报错便于定位
fn stream_digest(body: &str) -> String {
    let mut types: Vec<String> = Vec::new();
    let mut err = String::new();
    for v in body
        .lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
    {
        if let Some(t) = v["type"].as_str() {
            if types.last().map(|l| l != t).unwrap_or(true) {
                types.push(t.to_string());
            }
        }
        if let Some(m) = v.pointer("/response/error/message").and_then(|m| m.as_str()) {
            err = m.to_string();
        }
    }
    let head: String = types.join(">").chars().take(160).collect();
    format!("{head} {err}")
}

fn parse_sse(body: &str) -> String {
    let mut out = String::new();
    for line in body.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(data.trim()) else {
            continue;
        };
        if v["type"] == "response.output_text.delta" {
            if let Some(d) = v["delta"].as_str() {
                out.push_str(d);
            }
        }
    }
    out
}

/// 检测一个账号并记录结果；返回结果文案
pub async fn test(db: &Db, client: &reqwest::Client, id: &str) -> Result<IqMark> {
    let profile = db.get_profile(id)?;
    if profile.kind != "oauth_chatgpt" {
        bail!("只能检测 ChatGPT 登录账号");
    }
    // 偶发空流（200 但没有文本），重试一次
    let (probe, new_payload) = match ask(client, &profile).await {
        Err(e) if e.to_string().starts_with("模型没有返回文本") => ask(client, &profile).await?,
        r => r?,
    };
    if let Some(p) = new_payload {
        let _ = db.update_payload(id, &p);
    }
    let (dumb, sample) = match probe {
        ProbeResult::Degraded(reason) => (true, Some(reason)),
        ProbeResult::Answer(answer) => (
            judge(&answer),
            Some(answer.trim().chars().take(80).collect()),
        ),
    };
    let mark = IqMark {
        dumb,
        at: now_ts(),
        sample,
    };
    put(db, id, &mark)?;
    Ok(mark)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn judges_known_and_unknown() {
        assert!(!judge(
            "Thibault Sottiaux 是 OpenAI 的工程师，负责 Codex 团队。"
        ));
        assert!(judge("我不知道 Thibault Sottiaux 是谁，无法可靠确认。"));
        assert!(judge("他是一位软件工程师，在社交媒体上很活跃。"));
        assert!(!judge(
            "我不确定细节，但他是 OpenAI Codex 项目的技术负责人，常在 X 上分享进展。"
        ));
    }

    #[test]
    fn parses_sse_deltas() {
        let body = "event: x\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"he\"}\n\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"llo\"}\n\ndata: [DONE]\n";
        assert_eq!(parse_sse(body), "hello");
    }

    #[test]
    fn detects_disabled_effort_degradation() {
        let body = r#"{"error":{"code":"unsupported_value","message":"Unsupported value: 'disabled' is not supported with the 'gpt-6.3-astra' model. Supported values are: 'none', 'low', 'medium', 'high', 'xhigh', and 'max'.","param":"reasoning.effort","type":"invalid_request_error"}}"#;
        assert!(is_disabled_effort_unsupported(
            reqwest::StatusCode::BAD_REQUEST,
            body
        ));
        assert!(!is_disabled_effort_unsupported(
            reqwest::StatusCode::UNAUTHORIZED,
            body
        ));
        let model_not_found = r#"{"error":{"code":"model_not_found","message":"The 'gpt-6.3-astra' model is not supported"}}"#;
        assert!(!is_disabled_effort_unsupported(
            reqwest::StatusCode::BAD_REQUEST,
            model_not_found
        ));
        let invalid_persistent = r#"{"error":{"code":"invalid_value","message":"Invalid value: 'persistent'.","param":"reasoning.effort"}}"#;
        assert!(!is_disabled_effort_unsupported(
            reqwest::StatusCode::BAD_REQUEST,
            invalid_persistent
        ));
    }

    #[test]
    fn builds_candidate_probes_with_fallback() {
        assert_eq!(
            candidate_probes(Some("gpt-6.3-astra".into())),
            vec![("gpt-6.3-astra".into(), true), ("gpt-5".into(), false)]
        );
        assert_eq!(
            candidate_probes(Some("gpt-5.4".into())),
            vec![
                ("gpt-6.3-astra".into(), true),
                ("gpt-5.4".into(), false),
                ("gpt-5".into(), false)
            ]
        );
        assert_eq!(
            candidate_probes(None),
            vec![("gpt-6.3-astra".into(), true), ("gpt-5".into(), false)]
        );
    }

    /// 手动验证：cargo test live_iq -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_iq() {
        tauri::async_runtime::block_on(live_iq_inner());
    }

    async fn live_iq_inner() {
        let db = Db::open().unwrap();
        let client = reqwest::Client::builder().build().unwrap();
        for p in db.list_profiles(Some("codex")).unwrap() {
            if p.kind != "oauth_chatgpt" {
                continue;
            }
            println!("{} => {:?}", p.name, test(&db, &client, &p.id).await);
        }
    }
}
