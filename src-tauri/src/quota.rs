use crate::models::{jwt_exp, now_ts, Profile, QuotaResult};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

/// 返回值附带可能更新后的 payload（token 刷新后需要写回 DB）
pub async fn fetch(
    client: &reqwest::Client,
    profile: &Profile,
) -> Result<(QuotaResult, Option<Value>)> {
    match profile.kind.as_str() {
        "api_key" => {
            // Claude 官方（env 里没有 ANTHROPIC key，走 Keychain OAuth）：没有额度接口，报告登录态
            let has_key = profile
                .payload
                .get("env")
                .map(|e| {
                    ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"]
                        .iter()
                        .any(|k| {
                            e.get(k)
                                .and_then(|v| v.as_str())
                                .is_some_and(|s| !s.is_empty())
                        })
                })
                .unwrap_or(false);
            if profile.tool == "claude" && !has_key {
                if crate::switcher::claude_official_session_dead() {
                    bail!("官方登录态已过期，请在终端运行 claude 后输入 /login 重新登录");
                }
                let oauth = crate::switcher::read_keychain_claude()
                    .and_then(|(_, kc)| kc.get("claudeAiOauth").cloned())
                    .context("未检测到 Claude Code 登录态")?;
                return Ok((claude::usage(client, &oauth).await?, None));
            }
            Ok((fetch_relay(client, profile).await?, None))
        }
        "oauth_chatgpt" => codex::fetch(client, profile).await,
        "oauth_google" => google::fetch(client, profile).await,
        "oauth_claude" => claude::fetch(client, profile).await,
        k => bail!("未知账号类型: {k}"),
    }
}

// sync from: cc-switch usage_script 的常见模式（GET {base}/v1/usage, Bearer key）
async fn fetch_relay(client: &reqwest::Client, profile: &Profile) -> Result<QuotaResult> {
    let (base, key) = extract_key(profile).context("无法从配置中提取 base_url / api_key")?;
    let base = base.trim_end_matches('/');
    let urls: Vec<String> = if base.ends_with("/v1") {
        vec![format!("{base}/usages"), format!("{base}/usage")]
    } else {
        vec![
            format!("{base}/v1/usages"),
            format!("{base}/v1/usage"),
            format!("{base}/user/balance"),
            format!("{base}/api/usage"),
            format!("{base}/usage"),
        ]
    };
    let mut last_err = anyhow::anyhow!("无可用额度端点");
    for url in urls {
        let res = client
            .get(&url)
            .bearer_auth(&key)
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await;
        match res {
            Ok(r) if r.status().is_success() => {
                let body: Value = r.json().await.context("额度响应不是 JSON")?;
                let summary = summarize_relay(&body)
                    .unwrap_or_else(|| "已连接（未识别额度字段）".to_string());
                return Ok(QuotaResult {
                    summary,
                    detail: body,
                });
            }
            Ok(r) => {
                // 404 说明端点不存在，继续试下一个；非 404 的错误（如 403 权限不足）更有诊断价值，优先保留
                let status = r.status();
                if status != 404
                    || last_err.to_string().contains("404")
                    || last_err.to_string().contains("无可用")
                {
                    last_err = anyhow::anyhow!("{} 返回 {}", url, status);
                }
            }
            Err(e) => last_err = anyhow::anyhow!("{url}: {e}"),
        }
    }
    Err(last_err)
}

fn extract_key(profile: &Profile) -> Option<(String, String)> {
    let p = &profile.payload;
    match profile.tool.as_str() {
        "claude" => {
            let env = p.get("env")?;
            let base = env.get("ANTHROPIC_BASE_URL")?.as_str()?.to_string();
            let key = env
                .get("ANTHROPIC_AUTH_TOKEN")
                .or_else(|| env.get("ANTHROPIC_API_KEY"))?
                .as_str()?
                .to_string();
            Some((base, key))
        }
        "gemini" => {
            let env = p.get("env")?;
            let base = env
                .get("GOOGLE_GEMINI_BASE_URL")
                .or_else(|| env.get("GEMINI_BASE_URL"))?
                .as_str()?
                .to_string();
            let key = env.get("GEMINI_API_KEY")?.as_str()?.to_string();
            Some((base, key))
        }
        "codex" => {
            let key = p.get("auth")?.get("OPENAI_API_KEY")?.as_str()?.to_string();
            let config = p.get("config")?.as_str()?;
            let doc: toml::Value = toml::from_str(config).ok()?;
            let base = doc
                .get("model_providers")?
                .get("custom")?
                .get("base_url")?
                .as_str()?
                .to_string();
            Some((base, key))
        }
        _ => None,
    }
}

/// 从中转站响应里猜余额/额度字段
fn summarize_relay(body: &Value) -> Option<String> {
    // Kimi Coding / 套餐制：{"usage":{"limit":"100","remaining":"90","resetTime":...}}
    // 或 {"limits":[{"detail":{"limit":..,"remaining":..,"resetTime":..}}]}
    let parse_pair = |v: &Value| -> Option<(f64, f64, Option<i64>)> {
        let num = |k: &str| {
            v.get(k).and_then(|x| {
                x.as_str()
                    .and_then(|s| s.parse::<f64>().ok())
                    .or_else(|| x.as_f64())
            })
        };
        let remaining = num("remaining")?;
        let limit = num("limit").unwrap_or(0.0);
        let reset = v
            .get("resetTime")
            .and_then(|t| t.as_str())
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.timestamp());
        Some((remaining, limit, reset))
    };
    let pair = body.get("usage").and_then(&parse_pair).or_else(|| {
        body.get("limits")?
            .as_array()?
            .iter()
            .filter_map(|l| parse_pair(l.get("detail").unwrap_or(l)))
            .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
    });
    if let Some((remaining, limit, reset)) = pair {
        let mut s = if limit > 0.0 {
            format!("剩 {:.0}%", (remaining / limit * 100.0).clamp(0.0, 100.0))
        } else {
            format!("剩余 {remaining:.0}")
        };
        let r = human_reset(reset);
        if !r.is_empty() {
            s.push_str(&format!("（{r}）"));
        }
        return Some(s);
    }

    let candidates: &[&[&str]] = &[
        &["remaining"],
        &["balance"],
        &["quota", "remaining"],
        &["quota", "balance"],
        &["data", "remaining"],
        &["data", "balance"],
        &["total_remaining"],
        &["remaining_usd"],
    ];
    for path in candidates {
        let mut cur = body;
        let mut ok = true;
        for key in *path {
            match cur.get(*key) {
                Some(v) => cur = v,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            let n: Option<f64> = cur
                .as_f64()
                .or_else(|| cur.as_str().and_then(|s| s.parse().ok()));
            if let Some(n) = n {
                let unit = body
                    .get("unit")
                    .or_else(|| body.get("currency"))
                    .and_then(|u| u.as_str())
                    .unwrap_or("");
                return Some(format!("剩余 {n:.2} {unit}").trim_end().to_string());
            }
        }
    }
    // new-api 风格：data.quota / 500000 = USD
    if let Some(q) = body
        .get("data")
        .and_then(|d| d.get("quota"))
        .and_then(|v| v.as_f64())
    {
        return Some(format!("剩余 {:.2} USD", q / 500000.0));
    }
    // 百分比形式
    if let Some(p) = body
        .get("remaining_fraction")
        .or_else(|| body.get("remainingFraction"))
        .and_then(|v| v.as_f64())
    {
        return Some(format!("剩余 {:.0}%", p * 100.0));
    }
    None
}

fn human_reset(reset_at: Option<i64>) -> String {
    match reset_at {
        Some(t) if t > now_ts() => {
            let d = t - now_ts();
            if d >= 86400 {
                format!("{}天后重置", d / 86400)
            } else if d >= 3600 {
                format!("{}小时后重置", d / 3600)
            } else {
                format!("{}分钟后重置", (d / 60).max(1))
            }
        }
        _ => String::new(),
    }
}

/// Claude 官方订阅额度：Claude Code `/usage` 同源的 oauth/usage 接口
pub mod claude {
    use super::*;

    const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
    const TOKEN_URL: &str = "https://console.anthropic.com/v1/oauth/token";
    const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";

    fn expired(oauth: &Value) -> bool {
        oauth
            .get("expiresAt")
            .and_then(|v| v.as_i64())
            .is_some_and(|e| e < (now_ts() + 60) * 1000)
    }

    pub async fn fetch(
        client: &reqwest::Client,
        profile: &Profile,
    ) -> Result<(QuotaResult, Option<Value>)> {
        let mut oauth = profile
            .payload
            .get("claudeAiOauth")
            .cloned()
            .context("缺少 claudeAiOauth")?;
        let dead = oauth
            .get("refreshTokenExpiresAt")
            .and_then(|v| v.as_i64())
            .is_some_and(|exp| exp > 0 && exp < now_ts() * 1000);
        if dead {
            bail!("登录态已过期且不可刷新，请在终端 claude /login 后点「更新登录」重新保存");
        }
        let mut new_payload = None;
        if expired(&oauth) {
            refresh(client, &mut oauth).await?;
            let mut p = profile.payload.clone();
            p["claudeAiOauth"] = oauth.clone();
            // 当前账号的 refresh_token 是一次性的：轮换后必须同步写回 Keychain，
            // 否则 Claude Code 手里的旧副本作废
            if profile.is_active {
                crate::switcher::write_claude_oauth_keychain(&p)?;
            }
            new_payload = Some(p);
        }
        Ok((usage(client, &oauth).await?, new_payload))
    }

    async fn refresh(client: &reqwest::Client, oauth: &mut Value) -> Result<()> {
        let rt = oauth
            .get("refreshToken")
            .and_then(|v| v.as_str())
            .context("缺少 refreshToken")?
            .to_string();
        let res = client
            .post(TOKEN_URL)
            .json(&json!({
                "grant_type": "refresh_token",
                "refresh_token": rt,
                "client_id": CLIENT_ID,
            }))
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .context("刷新 token 请求失败")?;
        if !res.status().is_success() {
            bail!("刷新 token 返回 {}，请重新登录并「更新登录」", res.status());
        }
        let body: Value = res.json().await?;
        let access = body["access_token"].as_str().context("刷新响应缺少 access_token")?;
        oauth["accessToken"] = json!(access);
        if let Some(r) = body["refresh_token"].as_str() {
            oauth["refreshToken"] = json!(r);
        }
        if let Some(n) = body["expires_in"].as_i64() {
            oauth["expiresAt"] = json!((now_ts() + n) * 1000);
        }
        Ok(())
    }

    pub async fn usage(client: &reqwest::Client, oauth: &Value) -> Result<QuotaResult> {
        let access = oauth
            .get("accessToken")
            .and_then(|v| v.as_str())
            .context("缺少 accessToken")?;
        let res = client
            .get(USAGE_URL)
            .bearer_auth(access)
            .header("anthropic-beta", "oauth-2025-04-20")
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .context("额度请求失败")?;
        if !res.status().is_success() {
            bail!("oauth/usage 返回 {}", res.status());
        }
        let body: Value = res.json().await.context("额度响应不是 JSON")?;
        Ok(QuotaResult {
            summary: summarize(&body),
            detail: body,
        })
    }

    fn reset_ts(w: &Value) -> Option<i64> {
        chrono::DateTime::parse_from_rfc3339(w.get("resets_at")?.as_str()?)
            .ok()
            .map(|d| d.timestamp())
    }

    fn summarize(body: &Value) -> String {
        let mut parts = Vec::new();
        for (key, label, weekly) in [("five_hour", "5h", false), ("seven_day", "周", true)] {
            let w = &body[key];
            if let Some(u) = w.get("utilization").and_then(|v| v.as_f64()) {
                parts.push(format!(
                    "{label}-{:.0}%{}",
                    (100.0 - u).clamp(0.0, 100.0),
                    super::codex::compact_reset(reset_ts(w), weekly)
                ));
            }
        }
        if parts.is_empty() {
            "已连接（未识别额度字段）".to_string()
        } else {
            parts.join(" ")
        }
    }
}

// sync from: Codex-Manager crates/core/src/usage + crates/service/src/usage
pub mod codex {
    use super::*;

    const ISSUER: &str = "https://auth.openai.com";
    const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
    const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";

    /// 若 token 临近过期则用 refresh_token 换新，返回需要写回 DB 的 payload。
    /// include_id_token=false 时只检查 access_token（约 10 天有效期）——
    /// 额度查询等后台场景用 false，避免因 id_token（仅 1 小时）过期而每小时轮换
    /// refresh_token，与桌面端互相顶号（refresh_token 是一次性的，轮换即作废旧副本）。
    /// 切换账号时用 true：桌面端会校验 id_token，需要新鲜的三件套。
    pub async fn ensure_fresh_tokens(
        client: &reqwest::Client,
        profile: &Profile,
        include_id_token: bool,
    ) -> Result<Option<Value>> {
        let tokens = tokens_of(&profile.payload)
            .cloned()
            .context("缺少 tokens")?;
        let needs_refresh =
            |t: &Value| stale(t, "access_token") || (include_id_token && stale(t, "id_token"));
        if !needs_refresh(&tokens) {
            return Ok(None);
        }
        match refresh_and_merge(client, profile.payload.clone(), &tokens).await {
            Ok(p) => Ok(Some(p)),
            // refresh_token 被桌面端/CLI 轮换作废（refresh_token_reused）时自愈：
            // 收养磁盘 auth.json 上同账号的新 tokens 重试一次
            Err(e) => {
                let Some(payload) = adopt_disk_tokens(profile) else {
                    return Err(e);
                };
                log::warn!(
                    "{}: 本地 refresh_token 失效（{e:#}），收养磁盘 tokens 重试",
                    profile.name
                );
                let disk_tokens = tokens_of(&payload)
                    .cloned()
                    .context("磁盘 tokens 结构异常")?;
                if !needs_refresh(&disk_tokens) {
                    return Ok(Some(payload));
                }
                refresh_and_merge(client, payload, &disk_tokens)
                    .await
                    .map(Some)
                    .context("收养磁盘 tokens 后刷新仍失败，请重新登录该账号")
            }
        }
    }

    fn tokens_of(payload: &Value) -> Option<&Value> {
        payload
            .get("tokens")
            .or_else(|| payload.get("auth").and_then(|a| a.get("tokens")))
    }

    fn stale(tokens: &Value, name: &str) -> bool {
        tokens
            .get(name)
            .and_then(|v| v.as_str())
            .and_then(jwt_exp)
            .map(|exp| exp - now_ts() < 300)
            .unwrap_or(true)
    }

    async fn refresh_and_merge(
        client: &reqwest::Client,
        mut payload: Value,
        tokens: &Value,
    ) -> Result<Value> {
        let refreshed = refresh(client, tokens).await?;
        let target = if payload.get("tokens").is_some() {
            payload.get_mut("tokens")
        } else {
            payload.get_mut("auth").and_then(|a| a.get_mut("tokens"))
        };
        if let Some(t) = target.and_then(|t| t.as_object_mut()) {
            for k in ["access_token", "refresh_token", "id_token"] {
                if let Some(v) = refreshed.get(k) {
                    t.insert(k.to_string(), v.clone());
                }
            }
        }
        Ok(payload)
    }

    pub async fn fetch(
        client: &reqwest::Client,
        profile: &Profile,
    ) -> Result<(QuotaResult, Option<Value>)> {
        // 后台额度查询只看 access_token，不为 id_token 触发轮换
        //（refresh 失败的磁盘自愈在 ensure_fresh_tokens 内部）
        let mut profile = profile.clone();
        let new_payload = ensure_fresh_tokens(client, &profile, false).await?;
        if let Some(p) = &new_payload {
            profile.payload = p.clone();
        }
        let tokens = profile
            .payload
            .get("tokens")
            .or_else(|| profile.payload.get("auth").and_then(|a| a.get("tokens")))
            .cloned()
            .context("缺少 tokens")?;
        let access = tokens
            .get("access_token")
            .and_then(|v| v.as_str())
            .context("缺少 access_token")?
            .to_string();

        let account_id = profile
            .payload
            .get("meta")
            .and_then(|m| m.get("chatgptAccountId"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                tokens
                    .get("account_id")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.split("cgpt=").nth(1))
                    .and_then(|s| s.split('|').next())
                    .map(|s| s.to_string())
            });

        let mut req = client
            .get(USAGE_URL)
            .bearer_auth(&access)
            .header("originator", "codex_cli_rs")
            .timeout(std::time::Duration::from_secs(15));
        if let Some(aid) = &account_id {
            req = req.header("ChatGPT-Account-ID", aid);
        }
        let res = req.send().await.context("额度请求失败")?;
        if !res.status().is_success() {
            bail!("wham/usage 返回 {}", res.status());
        }
        let body: Value = res.json().await?;
        let rl = &body["rate_limit"];
        let primary = &rl["primary_window"];
        let secondary = &rl["secondary_window"];
        let used = primary["used_percent"].as_f64();
        let reset = primary["reset_at"].as_i64().or_else(|| {
            primary["reset_after_seconds"]
                .as_i64()
                .map(|d| now_ts() + d)
        });
        let weekly_reset = secondary["reset_at"].as_i64().or_else(|| {
            secondary["reset_after_seconds"]
                .as_i64()
                .map(|d| now_ts() + d)
        });
        let mut parts = Vec::new();
        if let Some(u) = used {
            parts.push(format!(
                "5h-{:.0}%{}",
                (100.0 - u).max(0.0),
                compact_reset(reset, false)
            ));
        }
        if let Some(u) = secondary["used_percent"].as_f64() {
            parts.push(format!(
                "周-{:.0}%{}",
                (100.0 - u).max(0.0),
                compact_reset(weekly_reset, true)
            ));
        }
        let summary = if parts.is_empty() {
            "已连接（未识别额度字段）".to_string()
        } else {
            parts.join(" ")
        };
        Ok((
            QuotaResult {
                summary,
                detail: body,
            },
            new_payload,
        ))
    }

    /// 紧凑重置文案：5h 窗「4h重置 / 30分钟重置」，周窗「27号重置」（本地时区）
    pub(super) fn compact_reset(reset: Option<i64>, weekly: bool) -> String {
        let Some(reset) = reset else {
            return String::new();
        };
        let d = reset - now_ts();
        if d <= 0 {
            return String::new();
        }
        if weekly {
            return chrono::DateTime::from_timestamp(reset, 0)
                .map(|t| {
                    format!(
                        "【{}号重置】",
                        t.with_timezone(&chrono::Local).format("%-d")
                    )
                })
                .unwrap_or_default();
        }
        if d >= 3600 {
            format!("【{}h重置】", d / 3600)
        } else {
            format!("【{}分钟重置】", (d / 60).max(1))
        }
    }

    /// refresh 失败自愈：若 ~/.codex/auth.json 属于同一账号且持有不同的（更新的）
    /// refresh_token，用磁盘 tokens 覆盖 payload 返回；否则 None（磁盘同样是死 token，无救）
    fn adopt_disk_tokens(profile: &Profile) -> Option<Value> {
        let home = dirs::home_dir()?;
        let text = std::fs::read_to_string(home.join(".codex/auth.json")).ok()?;
        let auth: Value = serde_json::from_str(&text).ok()?;
        let disk_tokens = auth.get("tokens")?.clone();
        let disk_rt = disk_tokens.get("refresh_token")?.as_str()?;
        let disk_account = disk_tokens
            .get("access_token")
            .and_then(|t| t.as_str())
            .and_then(crate::models::jwt_claim_account_id)?;
        if crate::models::chatgpt_account_id(&profile.payload).as_deref()
            != Some(disk_account.as_str())
        {
            return None;
        }
        let stored_rt = profile
            .payload
            .get("tokens")
            .or_else(|| profile.payload.pointer("/auth/tokens"))
            .and_then(|t| t.get("refresh_token"))
            .and_then(|r| r.as_str());
        if stored_rt == Some(disk_rt) {
            return None;
        }
        let mut payload = profile.payload.clone();
        let target = if payload.get("tokens").is_some() {
            payload.get_mut("tokens")
        } else {
            payload.get_mut("auth").and_then(|a| a.get_mut("tokens"))
        };
        let t = target?.as_object_mut()?;
        for k in ["access_token", "refresh_token", "id_token", "account_id"] {
            if let Some(v) = disk_tokens.get(k) {
                t.insert(k.to_string(), v.clone());
            }
        }
        Some(payload)
    }

    async fn refresh(client: &reqwest::Client, tokens: &Value) -> Result<Value> {
        let refresh_token = tokens
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .context("缺少 refresh_token")?;
        let res = client
            .post(format!("{ISSUER}/oauth/token"))
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", CLIENT_ID),
                ("refresh_token", refresh_token),
            ])
            .send()
            .await
            .context("token 刷新请求失败")?;
        if !res.status().is_success() {
            let status = res.status();
            let body = res.text().await.unwrap_or_default();
            bail!("token 刷新失败 {status}: {}", &body[..body.len().min(200)]);
        }
        Ok(res.json().await?)
    }
}

// sync from: Antigravity-Manager src-tauri/src/modules/{oauth,quota}.rs + constants.rs
pub mod google {
    use super::*;

    const CLIENT_ID: &str =
        "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
    const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

    /// Google Installed App 公开客户端凭据（与 Antigravity / Gemini CLI 共用）
    pub fn client_secret() -> String {
        ["GOCSPX", "-", "K58FWR486LdLJ1mLB8sXC4z6qDAf"].concat()
    }
    // Prod (cloudcode-pa) 返回的 Gemini 额度与 Daily 不一致，统一走 Daily → Sandbox
    const QUOTA_ENDPOINTS: [&str; 2] = [
        "https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary",
        "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:retrieveUserQuotaSummary",
    ];
    // Google 对旧版 IDE UA 会隐藏 Gemini 4 配额组，须使用成对校准的 Antigravity Hub 指纹
    // （sync from: Antigravity-Manager constants.rs OFFICIAL_HUB_VERSION / OFFICIAL_HUB_CL）
    const QUOTA_UA: &str =
        "antigravity/hub/2.34.0 (aidev_client; os_type=windows; arch=amd64; cl=1026637980)";

    pub struct GoogleToken {
        pub access_token: String,
        pub expires_in: i64,
        pub id_token: Option<String>,
    }

    pub async fn refresh_access_token(
        client: &reqwest::Client,
        refresh_token: &str,
    ) -> Result<GoogleToken> {
        let client_secret = client_secret();
        let res = client
            .post(TOKEN_URL)
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", CLIENT_ID),
                ("client_secret", client_secret.as_str()),
                ("refresh_token", refresh_token),
            ])
            .send()
            .await
            .context("Google token 刷新请求失败")?;
        if !res.status().is_success() {
            let status = res.status();
            let body = res.text().await.unwrap_or_default();
            bail!(
                "Google token 刷新失败 {status}: {}",
                &body[..body.len().min(200)]
            );
        }
        let v: Value = res.json().await?;
        Ok(GoogleToken {
            access_token: v["access_token"]
                .as_str()
                .context("刷新响应缺少 access_token")?
                .to_string(),
            expires_in: v["expires_in"].as_i64().unwrap_or(3600),
            id_token: v.get("id_token").and_then(|t| t.as_str()).map(String::from),
        })
    }

    pub async fn fetch(
        client: &reqwest::Client,
        profile: &Profile,
    ) -> Result<(QuotaResult, Option<Value>)> {
        let refresh_token = profile
            .payload
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .context("缺少 refresh_token")?;
        let token = refresh_access_token(client, refresh_token).await?;

        let mut last_err = anyhow::anyhow!("无可用额度端点");
        for ep in QUOTA_ENDPOINTS {
            let res = client
                .post(ep)
                .bearer_auth(&token.access_token)
                .header(reqwest::header::USER_AGENT, QUOTA_UA)
                .json(&json!({}))
                .timeout(std::time::Duration::from_secs(15))
                .send()
                .await;
            match res {
                Ok(r) if r.status().is_success() => {
                    let body: Value = r.json().await?;
                    let summary = summarize_groups(&body)
                        .unwrap_or_else(|| "已连接（无额度分组）".to_string());
                    // 套餐（Pro / Ultra）只在 loadCodeAssist 里；尽力而为，失败不影响额度
                    let plan = plan_name(client, &token.access_token).await;
                    let new_payload = plan
                        .filter(|n| profile.payload.get("plan").and_then(|v| v.as_str()) != Some(n))
                        .map(|n| {
                            let mut p = profile.payload.clone();
                            p["plan"] = json!(n);
                            p
                        });
                    return Ok((
                        QuotaResult {
                            summary,
                            detail: body,
                        },
                        new_payload,
                    ));
                }
                Ok(r) => last_err = anyhow::anyhow!("{ep} 返回 {}", r.status()),
                Err(e) => last_err = anyhow::anyhow!("{ep}: {e}"),
            }
        }
        Err(last_err)
    }

    async fn plan_name(client: &reqwest::Client, access_token: &str) -> Option<String> {
        let res = client
            .post("https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist")
            .bearer_auth(access_token)
            .header(reqwest::header::USER_AGENT, QUOTA_UA)
            .json(&json!({"metadata": {"ideType": "ANTIGRAVITY"}}))
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .ok()?;
        let v: Value = res.json().await.ok()?;
        v.pointer("/paidTier/name")
            .and_then(|n| n.as_str())
            .map(String::from)
    }

    pub(crate) fn gemini_buckets(body: &Value) -> Option<&Vec<Value>> {
        let groups = body.get("groups")?.as_array()?;
        let group = groups.iter().find(|g| {
            let n = g
                .get("displayName")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_lowercase();
            n.contains("gemini")
                || (!n.contains("claude") && !n.contains("gpt") && !n.contains("3p"))
        })?;
        group.get("buckets")?.as_array()
    }

    /// 只展示 Gemini 组的 5h / 每周额度（Claude/GPT 组不看）。
    /// 格式："5h 剩 67%（3小时后重置） · 周 剩 79%（4天后重置）"
    pub(crate) fn summarize_groups(body: &Value) -> Option<String> {
        let buckets = gemini_buckets(body)?;
        let find = |win: &str| {
            buckets.iter().find(|b| {
                b.get("window").and_then(|v| v.as_str()) == Some(win)
                    || b.get("bucketId")
                        .and_then(|v| v.as_str())
                        .map(|i| i.ends_with(win))
                        .unwrap_or(false)
            })
        };
        let fmt = |b: &Value, label: &str| {
            let pct = b
                .get("remainingFraction")
                .and_then(|f| f.as_f64())
                .unwrap_or(0.0)
                * 100.0;
            let mut s = format!("{label} 剩 {pct:.0}%");
            let reset = b
                .get("resetTime")
                .and_then(|t| t.as_str())
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.timestamp());
            let r = human_reset(reset);
            if !r.is_empty() {
                s.push_str(&format!("（{r}）"));
            }
            s
        };
        let mut parts = Vec::new();
        if let Some(b) = find("5h") {
            parts.push(fmt(b, "5h"));
        }
        if let Some(b) = find("weekly") {
            parts.push(fmt(b, "周"));
        }
        if parts.is_empty() {
            // 兜底：无窗口字段时取最紧的桶
            let min = buckets
                .iter()
                .filter_map(|b| b.get("remainingFraction").and_then(|f| f.as_f64()))
                .reduce(f64::min)?;
            parts.push(format!("Gemini {:.0}%", min * 100.0));
        }
        Some(parts.join(" · "))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn google_summary_shows_5h_and_weekly_of_gemini_group() {
        // 真实接口响应结构（2026-10-13 抓取）
        let body = serde_json::json!({
            "groups": [
                {"displayName": "Gemini Models", "buckets": [
                    {"bucketId": "gemini-weekly", "window": "weekly", "remainingFraction": 0.79, "resetTime": "2026-10-17T06:57:14Z"},
                    {"bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.666, "resetTime": "2026-10-13T06:33:27Z"}
                ]},
                {"displayName": "Claude and GPT models", "buckets": [
                    {"bucketId": "3p-weekly", "window": "weekly", "remainingFraction": 1.0},
                    {"bucketId": "3p-5h", "window": "5h", "remainingFraction": 1.0}
                ]}
            ]
        });
        let s = super::google::summarize_groups(&body).unwrap();
        assert!(s.contains("5h 剩 67%"), "{s}");
        assert!(s.contains("周 剩 79%"), "{s}");
        assert!(!s.contains("Claude"), "{s}");
    }
}
