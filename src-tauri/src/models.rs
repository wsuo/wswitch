use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    /// claude | codex | gemini | google
    pub tool: String,
    pub name: String,
    /// api_key | oauth_chatgpt | oauth_google | oauth_claude
    pub kind: String,
    /// 原始配置，原样保留上游格式，导入后仍可导出回去
    pub payload: serde_json::Value,
    pub base_url: Option<String>,
    pub is_active: bool,
    pub sort_index: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileView {
    #[serde(flatten)]
    pub profile: Profile,
    /// oauth_chatgpt 的 ChatGPT account_id，供前端关联 token 统计
    pub account_id: Option<String>,
    pub quota_summary: Option<String>,
    pub quota_error: Option<String>,
    pub quota_fetched_at: Option<i64>,
    /// 降智标记（手动或自动检测），仅 codex 账号有
    pub iq: Option<crate::iq::IqMark>,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuotaResult {
    pub summary: String,
    pub detail: serde_json::Value,
}

pub const TOOLS: [(&str, &str); 3] = [
    ("codex", "Codex"),
    ("claude", "Claude"),
    ("google", "Antigravity"),
];

pub fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

/// 从 JWT 里取 exp（不验签，仅用于判断过期）
pub fn jwt_exp(token: &str) -> Option<i64> {
    jwt_claims(token)?.get("exp")?.as_i64()
}

/// 从 JWT 里取 ChatGPT account_id 声明
pub fn jwt_claim_account_id(token: &str) -> Option<String> {
    jwt_claims(token)?
        .get("https://api.openai.com/auth")?
        .get("chatgpt_account_id")?
        .as_str()
        .map(String::from)
}

/// 从 JWT 里取 email 声明
pub fn jwt_claim_email(token: &str) -> Option<String> {
    jwt_claims(token)?.get("email")?.as_str().map(String::from)
}

/// oauth 账号的身份标识，用于跨来源去重（不同工具会给同一账号起不同名字）。
/// oauth_chatgpt → account_id；oauth_google → email
pub fn oauth_identity(p: &Profile) -> Option<String> {
    match p.kind.as_str() {
        "oauth_google" | "oauth_claude" => p
            .payload
            .get("email")
            .and_then(|v| v.as_str())
            .map(String::from),
        "oauth_chatgpt" => chatgpt_account_id(&p.payload),
        _ => None,
    }
}

/// 用量统计里的账号键 = `工具:身份`。同一个人的 Codex / Claude / Antigravity 常用同一个邮箱，
/// 键必须带工具前缀，否则三个工具的用量会串到一起。API key 账号没有身份，退回 profile id
pub fn usage_account_key(p: &Profile) -> Option<String> {
    match p.tool.as_str() {
        "codex" | "claude" | "google" => {
            let id = oauth_identity(p).unwrap_or_else(|| p.id.clone());
            Some(format!("{}:{id}", p.tool))
        }
        _ => None,
    }
}

/// 从 codex payload 里提取 ChatGPT account_id：
/// meta.chatgptAccountId 优先，其次 tokens.account_id（可能是 Codex-Manager 复合 id），
/// 最后从 id_token 的 JWT 声明兜底
pub fn chatgpt_account_id(payload: &serde_json::Value) -> Option<String> {
    if let Some(id) = payload
        .pointer("/meta/chatgptAccountId")
        .and_then(|v| v.as_str())
    {
        return Some(id.to_string());
    }
    let tokens = payload
        .get("tokens")
        .or_else(|| payload.pointer("/auth/tokens"))?;
    if let Some(aid) = tokens.get("account_id").and_then(|v| v.as_str()) {
        // Codex-Manager 复合 id：auth0|...::cgpt=<uuid>|ws=...
        let id = aid
            .split("cgpt=")
            .nth(1)
            .and_then(|x| x.split('|').next())
            .unwrap_or(aid);
        return Some(id.to_string());
    }
    jwt_claim_account_id(tokens.get("id_token")?.as_str()?)
}

fn jwt_claims(token: &str) -> Option<serde_json::Value> {
    let part = token.split('.').nth(1)?;
    let bytes =
        base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, part).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prof(tool: &str, kind: &str, email: Option<&str>) -> Profile {
        Profile {
            id: "pid".into(),
            tool: tool.into(),
            name: "n".into(),
            kind: kind.into(),
            payload: email.map_or(serde_json::json!({}), |e| serde_json::json!({ "email": e })),
            base_url: None,
            is_active: false,
            sort_index: 0,
        }
    }

    #[test]
    fn same_email_across_tools_gets_distinct_usage_keys() {
        let c = usage_account_key(&prof("claude", "oauth_claude", Some("a@x.com")));
        let g = usage_account_key(&prof("google", "oauth_google", Some("a@x.com")));
        assert_eq!(c.as_deref(), Some("claude:a@x.com"));
        assert_eq!(g.as_deref(), Some("google:a@x.com"));
        assert_eq!(
            usage_account_key(&prof("claude", "api_key", None)).as_deref(),
            Some("claude:pid")
        );
        let x = usage_account_key(&prof("codex", "api_key", None));
        assert_eq!(x.as_deref(), Some("codex:pid"));
    }
}
