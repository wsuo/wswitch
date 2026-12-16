use crate::models::Profile;
use anyhow::{bail, Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};

fn home() -> PathBuf {
    dirs::home_dir().expect("无法定位用户主目录")
}

/// 写入前备份到 ~/.wswitch/backups/，每个文件最多保留 10 份
fn backup_file(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let dir = crate::db::data_dir().join("backups");
    std::fs::create_dir_all(&dir)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let dst = dir.join(format!("{name}.{}", crate::models::now_ts()));
    std::fs::copy(path, dst)?;

    // 剪枝：同名备份只留最新 10 份
    let mut same: Vec<_> = std::fs::read_dir(&dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with(&format!("{name}.")))
                .unwrap_or(false)
        })
        .collect();
    same.sort();
    while same.len() > 10 {
        let _ = std::fs::remove_file(same.remove(0));
    }
    Ok(())
}

/// 临时文件 + rename 原子写入，凭据文件 0600
fn atomic_write(path: &Path, content: &[u8], secret: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("wswitch.tmp");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)?;
    if secret {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
    }
    Ok(())
}

/// 从磁盘配置文件反查各工具当前实际生效的账号，纠正 wswitch 的 active 标记
/// （用户可能在其他工具里切换过，磁盘文件才是共同真相）
pub fn sync_active_from_disk(db: &crate::db::Db) {
    let home = dirs::home_dir().unwrap_or_default();

    // Google: 系统凭据（Antigravity app 的实际凭据来源）→ app 登录记录 → ~/.gemini 文件
    let google_email = keychain_antigravity_email()
        .or_else(|| {
            antigravity_app_storage_path(&home)
                .and_then(|p| std::fs::read_to_string(p).ok())
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| {
                    v.get("jetski.onboarding.lastLoginUsername")?
                        .as_str()
                        .map(String::from)
                })
        })
        .or_else(|| {
            std::fs::read_to_string(home.join(".gemini/google_accounts.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| v.get("active")?.as_str().map(String::from))
        });
    // 在 Antigravity 里单独登录的账号：库里没有就收养（refresh_token 不轮换，拷贝即可用）
    if let Some((email, payload)) = snapshot_antigravity_login() {
        let known = db
            .list_profiles(Some("google"))
            .unwrap_or_default()
            .iter()
            .any(|p| p.payload.get("email").and_then(|e| e.as_str()) == Some(email.as_str()));
        if !known {
            log::info!("收养 Antigravity 当前登录 → {email}");
            let _ = db.upsert_profile(&Profile {
                id: String::new(),
                tool: "google".to_string(),
                name: email,
                kind: "oauth_google".to_string(),
                payload,
                base_url: None,
                is_active: false,
                sort_index: 0,
            });
        }
    }
    if let Some(email) = google_email {
        sync_active(db, "google", |p| {
            p.payload.get("email").and_then(|e| e.as_str()) == Some(email.as_str())
        });
    }

    // Codex: ~/.codex/auth.json —— oauth 账号比 chatgpt_account_id，api_key 比 OPENAI_API_KEY
    if let Ok(text) = std::fs::read_to_string(home.join(".codex/auth.json")) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            let disk_key = v.get("OPENAI_API_KEY").and_then(|k| k.as_str());
            let disk_account = v
                .pointer("/tokens/access_token")
                .and_then(|t| t.as_str())
                .and_then(crate::models::jwt_claim_account_id);
            sync_active(db, "codex", |p| {
                if let Some(aid) = &disk_account {
                    return profile_chatgpt_account_id(p).as_deref() == Some(aid.as_str());
                }
                match disk_key {
                    Some(k) if !k.is_empty() => {
                        p.payload
                            .pointer("/auth/OPENAI_API_KEY")
                            .and_then(|x| x.as_str())
                            == Some(k)
                    }
                    _ => false,
                }
            });
            // ChatGPT 桌面端 / codex CLI 刷新 token 后会轮换 refresh_token 并写回 auth.json，
            // DB 里的旧副本会因此永久失效（refresh_token_reused）。
            // 收养磁盘上的新 tokens，保持 DB 与磁盘同步
            if let Some(aid) = &disk_account {
                harvest_rotated_tokens(db, &v, aid);
            }
        }
    }

    // Claude: settings.json 带 ANTHROPIC_AUTH_TOKEN → 第三方 key 生效；
    // 否则走官方订阅，当前账号以 ~/.claude.json 的 oauthAccount 邮箱为准
    let claude_token = std::fs::read_to_string(home.join(".claude/settings.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| {
            v.pointer("/env/ANTHROPIC_AUTH_TOKEN")
                .and_then(|t| t.as_str())
                .filter(|t| !t.is_empty())
                .map(String::from)
        });
    match claude_token {
        Some(token) => sync_active(db, "claude", |p| {
            p.payload
                .pointer("/env/ANTHROPIC_AUTH_TOKEN")
                .and_then(|t| t.as_str())
                == Some(token.as_str())
        }),
        None => {
            if let Some(email) = claude_current_email() {
                sync_active(db, "claude", |p| {
                    p.kind == "oauth_claude"
                        && p.payload.get("email").and_then(|e| e.as_str()) == Some(email.as_str())
                });
                harvest_claude_tokens(db, &email);
            }
        }
    }

    // Gemini: ~/.gemini/.env 的 GEMINI_API_KEY
    if let Ok(text) = std::fs::read_to_string(home.join(".gemini/.env")) {
        let key = text
            .lines()
            .find_map(|l| l.strip_prefix("GEMINI_API_KEY="))
            .filter(|k| !k.is_empty());
        if let Some(key) = key {
            sync_active(db, "gemini", |p| {
                p.payload
                    .pointer("/env/GEMINI_API_KEY")
                    .and_then(|k| k.as_str())
                    == Some(key)
            });
        }
    }
}

fn sync_active(db: &crate::db::Db, tool: &str, matches: impl Fn(&crate::models::Profile) -> bool) {
    let profiles = db.list_profiles(Some(tool)).unwrap_or_default();
    let hit = profiles.iter().find(|p| matches(p));
    match hit {
        Some(p) if !p.is_active => {
            log::info!("磁盘反查：{} 当前账号为 {}", tool, p.name);
            let _ = db.set_active(tool, &p.id);
        }
        _ => {}
    }
}

fn profile_chatgpt_account_id(p: &crate::models::Profile) -> Option<String> {
    crate::models::chatgpt_account_id(&p.payload)
}

/// 若磁盘 auth.json 的 tokens 与 DB 中同账号 profile 存的不一致（被桌面端/CLI 轮换过），
/// 用磁盘的覆盖 DB（磁盘更新——它是刚刚被写回的）
fn harvest_rotated_tokens(db: &crate::db::Db, auth: &serde_json::Value, account_id: &str) {
    let disk_tokens = match auth.get("tokens") {
        Some(t) if t.get("refresh_token").and_then(|r| r.as_str()).is_some() => t,
        _ => return,
    };
    let profiles = db.list_profiles(Some("codex")).unwrap_or_default();
    let Some(p) = profiles
        .iter()
        .find(|p| profile_chatgpt_account_id(p).as_deref() == Some(account_id))
    else {
        return;
    };
    let stored_rt = p
        .payload
        .get("tokens")
        .or_else(|| p.payload.pointer("/auth/tokens"))
        .and_then(|t| t.get("refresh_token"))
        .and_then(|r| r.as_str());
    if stored_rt == disk_tokens.get("refresh_token").and_then(|r| r.as_str()) {
        return;
    }
    let mut payload = p.payload.clone();
    let target = if payload.get("tokens").is_some() {
        payload.get_mut("tokens")
    } else {
        payload.get_mut("auth").and_then(|a| a.get_mut("tokens"))
    };
    if let Some(t) = target.and_then(|t| t.as_object_mut()) {
        for k in ["access_token", "refresh_token", "id_token", "account_id"] {
            if let Some(val) = disk_tokens.get(k) {
                t.insert(k.to_string(), val.clone());
            }
        }
        log::info!("收养磁盘上被轮换的 ChatGPT tokens → {}", p.name);
        let _ = db.update_payload(&p.id, &payload);
    }
}

/// ~/.claude.json 顶层 oauthAccount（当前官方订阅账号信息）
fn claude_json_oauth_account() -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(dirs::home_dir()?.join(".claude.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("oauthAccount").cloned()
}

fn claude_current_email() -> Option<String> {
    claude_json_oauth_account()?
        .get("emailAddress")?
        .as_str()
        .map(String::from)
}

/// Claude Code 刷新 token 后会写回 Keychain；把新凭据收养回 DB 中同邮箱的 profile，
/// 否则切换覆写时该账号最新一轮 refresh_token 会永久丢失
fn harvest_claude_tokens(db: &crate::db::Db, email: &str) {
    let Some((acct, kc)) = read_keychain_claude() else {
        return;
    };
    let Some(oauth) = kc.get("claudeAiOauth") else {
        return;
    };
    let profiles = db.list_profiles(Some("claude")).unwrap_or_default();
    let Some(p) = profiles.iter().find(|p| {
        p.kind == "oauth_claude" && p.payload.get("email").and_then(|e| e.as_str()) == Some(email)
    }) else {
        return;
    };
    if p.payload.get("claudeAiOauth") == Some(oauth) {
        return;
    }
    let mut payload = p.payload.clone();
    payload["claudeAiOauth"] = oauth.clone();
    payload["keychain_account"] = serde_json::Value::String(acct);
    if let Some(oa) = claude_json_oauth_account() {
        payload["oauthAccount"] = oa;
    }
    log::info!("收养 Keychain 中被轮换的 Claude tokens → {}", p.name);
    let _ = db.update_payload(&p.id, &payload);
}

// sync from: cc-switch src-tauri/src (claude/codex/gemini config writers)
// sync from: Antigravity-Manager src-tauri/src/modules/integration.rs (write_to_file_credentials)
pub async fn apply(client: &reqwest::Client, profile: &Profile) -> Result<()> {
    match profile.tool.as_str() {
        "claude" => match profile.kind.as_str() {
            "oauth_claude" => apply_claude_oauth(profile),
            _ => apply_claude(profile),
        },
        "codex" => apply_codex(profile),
        "gemini" => apply_gemini(profile),
        "google" => apply_google(client, profile).await,
        t => bail!("未知工具类型: {t}"),
    }
}

/// Claude 第三方 key / 中转站: ~/.claude/settings.json 整体替换
fn apply_claude(profile: &Profile) -> Result<()> {
    if !profile.payload.is_object() {
        bail!("claude payload 必须是 settings.json 对象");
    }
    let path = home().join(".claude").join("settings.json");
    backup_file(&path)?;
    let body = serde_json::to_string_pretty(&profile.payload)?;
    atomic_write(&path, body.as_bytes(), true)
}

#[cfg(target_os = "macos")]
const CLAUDE_KEYCHAIN_SERVICE: &str = "Claude Code-credentials";

/// Claude 官方订阅账号: Keychain 写入凭据 + ~/.claude.json 同步账号信息 +
/// 清掉 settings.json 里上次切第三方 key 留下的 ANTHROPIC_* env（不清会把官方请求改道去中转站）
fn apply_claude_oauth(profile: &Profile) -> Result<()> {
    let oauth = profile
        .payload
        .get("claudeAiOauth")
        .context("oauth_claude profile 缺少 claudeAiOauth")?;
    // refresh_token 也死了的凭据写进去必挂，直接拒绝并给出恢复路径
    let dead = oauth
        .get("refreshTokenExpiresAt")
        .and_then(|v| v.as_i64())
        .map(|exp| exp > 0 && exp < crate::models::now_ts() * 1000)
        .unwrap_or(false);
    if dead {
        bail!("该账号登录态已过期且不可刷新：请在终端运行 claude 并 /login，然后点「更新登录」重新保存");
    }

    let acct = profile
        .payload
        .get("keychain_account")
        .and_then(|a| a.as_str())
        .filter(|a| !a.is_empty())
        .map(String::from)
        .unwrap_or_else(keychain_default_account);
    let body = serde_json::to_string(&json!({ "claudeAiOauth": oauth }))?;
    write_keychain_claude(&acct, &body)?;

    if let Some(oa) = profile.payload.get("oauthAccount") {
        set_claude_json_oauth_account(oa)?;
    }
    strip_anthropic_env_from_settings()?;
    Ok(())
}

/// 把 profile payload 里的 claudeAiOauth 写回 Keychain（当前账号 token 被轮换后同步）
pub fn write_claude_oauth_keychain(payload: &serde_json::Value) -> Result<()> {
    let oauth = payload
        .get("claudeAiOauth")
        .context("缺少 claudeAiOauth")?;
    let acct = payload
        .get("keychain_account")
        .and_then(|a| a.as_str())
        .filter(|a| !a.is_empty())
        .map(String::from)
        .unwrap_or_else(keychain_default_account);
    write_keychain_claude(&acct, &serde_json::to_string(&json!({ "claudeAiOauth": oauth }))?)
}

/// 快照当前 Claude Code 官方登录态（Keychain 凭据 + ~/.claude.json 账号信息），
/// 返回 (email, oauth_claude payload)
pub fn snapshot_claude_login() -> Result<(String, serde_json::Value)> {
    let (acct, kc) = read_keychain_claude()
        .context("未检测到 Claude Code 登录态：请先在终端运行 claude 并完成 /login")?;
    let oauth = kc
        .get("claudeAiOauth")
        .cloned()
        .context("Keychain 凭据格式异常：缺少 claudeAiOauth")?;
    let oa = claude_json_oauth_account();
    let email = oa
        .as_ref()
        .and_then(|o| o.get("emailAddress"))
        .and_then(|e| e.as_str())
        .map(String::from)
        .context("无法从 ~/.claude.json 读取当前账号邮箱")?;
    Ok((
        email.clone(),
        json!({
            "email": email,
            "claudeAiOauth": oauth,
            "oauthAccount": oa,
            "keychain_account": acct,
        }),
    ))
}

/// 读 Claude Code 当前官方凭据，返回 (acct 属性, 完整 JSON)。
/// macOS 走系统 Keychain；Windows 走 `~/.claude/.credentials.json`。
pub fn read_keychain_claude() -> Option<(String, serde_json::Value)> {
    #[cfg(target_os = "macos")]
    {
        let meta = crate::platform::cmd("security")
            .args(["find-generic-password", "-s", CLAUDE_KEYCHAIN_SERVICE])
            .output()
            .ok()?;
        if !meta.status.success() {
            return None;
        }
        let acct = String::from_utf8_lossy(&meta.stdout)
            .lines()
            .find_map(|l| {
                l.trim()
                    .strip_prefix("\"acct\"<blob>=\"")?
                    .strip_suffix('"')
                    .map(String::from)
            })
            .unwrap_or_else(keychain_default_account);
        let out = crate::platform::cmd("security")
            .args(["find-generic-password", "-s", CLAUDE_KEYCHAIN_SERVICE, "-w"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let v = serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).ok()?;
        Some((acct, v))
    }

    #[cfg(not(target_os = "macos"))]
    {
        let path = home().join(".claude").join(".credentials.json");
        let text = std::fs::read_to_string(path).ok()?;
        let v = serde_json::from_str(text.trim()).ok()?;
        Some((keychain_default_account(), v))
    }
}

fn keychain_default_account() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".to_string())
}

fn write_keychain_claude(acct: &str, json_body: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let _ = crate::platform::cmd("security")
            .args(["delete-generic-password", "-s", CLAUDE_KEYCHAIN_SERVICE])
            .output();
        let out = crate::platform::cmd("security")
            .args([
                "add-generic-password",
                "-s",
                CLAUDE_KEYCHAIN_SERVICE,
                "-a",
                acct,
                "-w",
                json_body,
                "-A",
            ])
            .output()
            .context("执行 security 命令失败")?;
        if !out.status.success() {
            bail!(
                "写入 Keychain 失败: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = acct;
        let path = home().join(".claude").join(".credentials.json");
        backup_file(&path)?;
        atomic_write(&path, json_body.as_bytes(), true)
    }
}

/// 更新 ~/.claude.json 顶层 oauthAccount，保留其余内容和原有排版
fn set_claude_json_oauth_account(oauth_account: &serde_json::Value) -> Result<()> {
    let path = home().join(".claude.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let Some(body) = set_oauth_account(&text, oauth_account) else {
        return Ok(());
    };
    backup_file(&path)?;
    atomic_write(&path, body.as_bytes(), false)
}

/// 纯函数：替换顶层 oauthAccount；无变化或不是合法 JSON 时返回 None。
/// 原文件是单行紧凑 JSON 就保持紧凑，避免把几 MB 的配置文件重排成多行
fn set_oauth_account(text: &str, oauth_account: &serde_json::Value) -> Option<String> {
    let mut v: serde_json::Value = serde_json::from_str(text).ok()?;
    if v.get("oauthAccount") == Some(oauth_account) {
        return None;
    }
    v.as_object_mut()?
        .insert("oauthAccount".to_string(), oauth_account.clone());
    if text.contains('\n') {
        serde_json::to_string_pretty(&v).ok()
    } else {
        serde_json::to_string(&v).ok()
    }
}

/// 清掉 settings.json 里的 ANTHROPIC_* env（上次切第三方 key 时写入的），无相关配置则不动
fn strip_anthropic_env_from_settings() -> Result<()> {
    let path = home().join(".claude").join("settings.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let Some(body) = strip_anthropic_env(&text) else {
        return Ok(());
    };
    backup_file(&path)?;
    atomic_write(&path, body.as_bytes(), true)
}

/// 纯函数：移除 env 中的 ANTHROPIC_AUTH_TOKEN / ANTHROPIC_API_KEY / ANTHROPIC_BASE_URL；
/// env 清空后连 env 键一起删；无变化返回 None
fn strip_anthropic_env(text: &str) -> Option<String> {
    let mut v: serde_json::Value = serde_json::from_str(text).ok()?;
    let env = v.get_mut("env")?.as_object_mut()?;
    let before = env.len();
    env.retain(|k, _| {
        !matches!(
            k.as_str(),
            "ANTHROPIC_AUTH_TOKEN" | "ANTHROPIC_API_KEY" | "ANTHROPIC_BASE_URL"
        )
    });
    if env.len() == before {
        return None;
    }
    if env.is_empty() {
        v.as_object_mut()?.remove("env");
    }
    serde_json::to_string_pretty(&v).ok()
}

/// Codex: ~/.codex/auth.json + 可选 config.toml
fn apply_codex(profile: &Profile) -> Result<()> {
    let dir = home().join(".codex");
    let auth = build_codex_auth(&profile.payload)?;

    let auth_path = dir.join("auth.json");
    backup_file(&auth_path)?;
    atomic_write(
        &auth_path,
        serde_json::to_string_pretty(&auth)?.as_bytes(),
        true,
    )?;

    // 只有 cc-switch 来源才带完整 config.toml；Codex-Manager 账号不动现有 config，
    // 但要清掉可能残留的 openai_base_url（上次切换到第三方时写入的），否则 oauth 账号被改道
    if let Some(config) = profile.payload.get("config").and_then(|c| c.as_str()) {
        let config = normalize_codex_config(config, &auth);
        let config_path = dir.join("config.toml");
        backup_file(&config_path)?;
        atomic_write(&config_path, config.as_bytes(), false)?;
    } else {
        let config_path = dir.join("config.toml");
        if let Ok(existing) = std::fs::read_to_string(&config_path) {
            // oauth 账号只认官方后端：除了清 openai_base_url，还要移除顶层 model_provider
            //（上次切第三方 key 时留下的 model_provider="custom" 会让 oauth token 被发去中转站）
            let is_oauth = auth.get("auth_mode").and_then(|m| m.as_str()) == Some("chatgpt");
            let stripped = if is_oauth {
                strip_top_level_keys(&existing, &["openai_base_url", "model_provider"])
            } else {
                strip_top_level_keys(&existing, &["openai_base_url"])
            };
            if stripped != existing {
                backup_file(&config_path)?;
                atomic_write(&config_path, stripped.as_bytes(), false)?;
            }
        }
    }
    Ok(())
}

/// 删除顶层指定键的行（只处理第一个 section 之前的顶层区域，保留其余格式）
fn strip_top_level_keys(config: &str, keys: &[&str]) -> String {
    let mut in_section = false;
    let kept: Vec<&str> = config
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            if t.starts_with('[') {
                in_section = true;
            }
            in_section || !keys.iter().any(|k| t.starts_with(k))
        })
        .collect();
    let mut out = kept.join("\n");
    if config.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// 删除顶层 openai_base_url 行
fn strip_openai_base_url(config: &str) -> String {
    strip_top_level_keys(config, &["openai_base_url"])
}

/// 当前 config 选中的 provider 若是第三方（base_url 非 api.openai.com），返回其 base_url
fn codex_third_party_base(config: &str) -> Option<String> {
    let doc: toml::Value = config.parse().ok()?;
    let id = doc.get("model_provider")?.as_str()?;
    let url = doc
        .get("model_providers")?
        .get(id)?
        .get("base_url")?
        .as_str()?;
    if url.contains("api.openai.com") {
        return None;
    }
    Some(url.to_string())
}

/// codex CLI ≥0.153：custom provider 若 requires_openai_auth=false 且无 env_key，
/// 请求完全不带 Authorization 头。当 auth.json 里存在 API key 时强制修正为 true。
///
/// ChatGPT 桌面端 / IDE 的 codex app-server 会强制 model_provider=openai，
/// 忽略 config 里的自定义 provider；openai 是保留 id 不能重定义，
/// 官方支持的改道方式是顶层 openai_base_url —— 第三方 key 切换时写入它，
/// 让桌面端也能走到第三方；其余情况移除。
fn normalize_codex_config(config: &str, auth: &serde_json::Value) -> String {
    let has_key = auth
        .get("OPENAI_API_KEY")
        .and_then(|k| k.as_str())
        .map(|k| !k.is_empty())
        .unwrap_or(false);
    let fixed = if has_key
        && !config.contains("env_key")
        && config.contains("requires_openai_auth = false")
    {
        config.replace(
            "requires_openai_auth = false",
            "requires_openai_auth = true",
        )
    } else {
        config.to_string()
    };

    let stripped = strip_openai_base_url(&fixed);
    let reroute = if has_key {
        codex_third_party_base(&fixed)
    } else {
        None
    };
    let Some(url) = reroute else {
        return stripped;
    };
    // 插到 model_provider 行之后；找不到就放到文件开头
    let line = format!("openai_base_url = \"{url}\"");
    let mut lines: Vec<String> = stripped.lines().map(String::from).collect();
    let pos = lines
        .iter()
        .position(|l| l.trim_start().starts_with("model_provider"))
        .map(|i| i + 1)
        .unwrap_or(0);
    lines.insert(pos, line);
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// 由 payload 构造 Codex CLI 的 auth.json 内容
pub(crate) fn build_codex_auth(payload: &serde_json::Value) -> Result<serde_json::Value> {
    if let Some(a) = payload.get("auth") {
        return Ok(a.clone());
    }
    if let Some(tokens) = payload.get("tokens") {
        // Codex-Manager 导入格式 → Codex CLI auth.json 结构
        let meta = &payload["meta"];
        let account_id = meta
            .get("chatgptAccountId")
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
        let mut t = serde_json::Map::new();
        for k in ["id_token", "access_token", "refresh_token"] {
            if let Some(v) = tokens.get(k) {
                t.insert(k.to_string(), v.clone());
            }
        }
        if let Some(aid) = account_id {
            t.insert("account_id".to_string(), json!(aid));
        }
        return Ok(json!({
            "OPENAI_API_KEY": serde_json::Value::Null,
            "auth_mode": "chatgpt",
            "tokens": serde_json::Value::Object(t),
        }));
    }
    bail!("codex profile 缺少 auth/tokens 数据");
}

/// Gemini API key 供应商: ~/.gemini/.env + 可选 settings.json
fn apply_gemini(profile: &Profile) -> Result<()> {
    let dir = home().join(".gemini");
    if let Some(env) = profile.payload.get("env").and_then(|e| e.as_object()) {
        let path = dir.join(".env");
        backup_file(&path)?;
        let body: String = env
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| format!("{k}={s}")))
            .collect::<Vec<_>>()
            .join("\n");
        atomic_write(&path, format!("{body}\n").as_bytes(), true)?;
    }
    if let Some(config) = profile.payload.get("config") {
        let path = dir.join("settings.json");
        backup_file(&path)?;
        atomic_write(
            &path,
            serde_json::to_string_pretty(config)?.as_bytes(),
            false,
        )?;
    }
    Ok(())
}

/// Google 账号: 刷新 token 后写 Gemini CLI / Antigravity CLI 凭据文件
async fn apply_google(client: &reqwest::Client, profile: &Profile) -> Result<()> {
    let refresh_token = profile
        .payload
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .context("google profile 缺少 refresh_token")?;
    let email = profile
        .payload
        .get("email")
        .and_then(|v| v.as_str())
        .unwrap_or(&profile.name)
        .to_string();

    let token = crate::quota::google::refresh_access_token(client, refresh_token).await?;
    let expiry_ms = (crate::models::now_ts() + token.expires_in) * 1000;

    let gemini_dir = home().join(".gemini");

    // 1. Gemini CLI: ~/.gemini/oauth_creds.json
    let creds = json!({
        "access_token": token.access_token,
        "refresh_token": refresh_token,
        "token_type": "Bearer",
        "expiry_date": expiry_ms,
        "id_token": token.id_token,
        "scope": "https://www.googleapis.com/auth/userinfo.email openid https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.profile",
    });
    let creds_path = gemini_dir.join("oauth_creds.json");
    backup_file(&creds_path)?;
    atomic_write(
        &creds_path,
        serde_json::to_string_pretty(&creds)?.as_bytes(),
        true,
    )?;

    // 2. Gemini CLI: ~/.gemini/google_accounts.json
    let accounts_path = gemini_dir.join("google_accounts.json");
    backup_file(&accounts_path)?;
    atomic_write(
        &accounts_path,
        serde_json::to_string_pretty(&json!({ "active": email, "old": [] }))?.as_bytes(),
        true,
    )?;

    // 3. Antigravity CLI: ~/.gemini/antigravity-cli/antigravity-oauth-token
    let expiry = chrono::DateTime::from_timestamp(crate::models::now_ts() + token.expires_in, 0)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let agy = json!({
        "token": {
            "access_token": token.access_token,
            "token_type": "Bearer",
            "refresh_token": refresh_token,
            "expiry": expiry,
        },
        "auth_method": "consumer",
        "id_token": token.id_token,
    });
    let agy_path = gemini_dir
        .join("antigravity-cli")
        .join("antigravity-oauth-token");
    backup_file(&agy_path)?;
    let agy_json = serde_json::to_string(&agy)?;
    atomic_write(
        &agy_path,
        serde_json::to_string_pretty(&agy)?.as_bytes(),
        true,
    )?;

    // 4. macOS Keychain（service=gemini, account=antigravity）：
    // Antigravity app 的实际凭据来源，上面的文件只是 headless/SSH 场景的兜底
    write_keychain_antigravity(&agy_json)?;

    Ok(())
}

fn antigravity_app_storage_path(home: &std::path::Path) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        Some(home.join("Library/Application Support/Antigravity/app_storage.json"))
    }
    #[cfg(target_os = "windows")]
    {
        let _ = home;
        dirs::data_dir().map(|d| d.join("Antigravity").join("app_storage.json"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = home;
        None
    }
}

/// sync from: Antigravity-Manager modules/integration.rs write_to_system_keyring
fn agy_secret_write(payload_json: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(payload_json);
        let value = format!("go-keyring-base64:{encoded}");
        let _ = crate::platform::cmd("security")
            .args([
                "delete-generic-password",
                "-s",
                "gemini",
                "-a",
                "antigravity",
            ])
            .output();
        let out = crate::platform::cmd("security")
            .args([
                "add-generic-password",
                "-s",
                "gemini",
                "-a",
                "antigravity",
                "-w",
                &value,
                "-A",
            ])
            .output()
            .context("执行 security 命令失败")?;
        if !out.status.success() {
            bail!(
                "写入 Keychain 失败: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        crate::wincred::write_generic(
            "gemini:antigravity",
            "antigravity",
            payload_json.as_bytes(),
        )
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = payload_json;
        Ok(())
    }
}

fn agy_secret_read() -> Option<serde_json::Value> {
    use base64::Engine;

    #[cfg(target_os = "macos")]
    let raw = {
        let out = crate::platform::cmd("security")
            .args([
                "find-generic-password",
                "-s",
                "gemini",
                "-a",
                "antigravity",
                "-w",
            ])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    #[cfg(target_os = "windows")]
    let raw = {
        let bytes = crate::wincred::read_generic("gemini:antigravity")?;
        String::from_utf8_lossy(&bytes).trim().to_string()
    };

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let raw: String = return None;

    if let Some(b64) = raw.strip_prefix("go-keyring-base64:") {
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
        serde_json::from_slice(&bytes).ok()
    } else {
        serde_json::from_str(&raw).ok()
    }
}

fn write_keychain_antigravity(payload_json: &str) -> Result<()> {
    agy_secret_write(payload_json)
}

/// 读系统凭据里 Antigravity 当前凭据的邮箱（id_token_email 或 id_token 的 email 声明）
fn keychain_antigravity_email() -> Option<String> {
    let v = agy_secret_read()?;
    keychain_payload_email(&v)
}

/// Antigravity 新版 Keychain 凭据不再带 id_token，邮箱在 id_token_email；旧版从 id_token 解
fn keychain_payload_email(v: &serde_json::Value) -> Option<String> {
    v.get("id_token_email")
        .and_then(|e| e.as_str())
        .map(String::from)
        .or_else(|| crate::models::jwt_claim_email(v.get("id_token")?.as_str()?))
}

/// Antigravity 当前登录（系统凭据）→ (email, oauth_google payload)；不需要重新登录
pub fn snapshot_antigravity_login() -> Option<(String, serde_json::Value)> {
    let v = agy_secret_read()?;
    let email = keychain_payload_email(&v)?;
    let refresh_token = v.pointer("/token/refresh_token")?.as_str()?.to_string();
    Some((email.clone(), json!({ "email": email, "refresh_token": refresh_token })))
}

/// Claude 官方登录态（系统凭据里的 Claude Code OAuth）是否已过期且不可刷新。
/// 用于切到无 ANTHROPIC_* env 的官方配置时提醒，以及额度列展示真实原因。
pub fn claude_official_session_dead() -> bool {
    let Some((_, v)) = read_keychain_claude() else {
        return false;
    };
    let Some(oa) = v.get("claudeAiOauth") else {
        return false;
    };
    let now_ms = crate::models::now_ts() * 1000;
    // refreshTokenExpiresAt 过期即不可恢复（refresh_token 也死了，只能重新登录）
    match oa.get("refreshTokenExpiresAt").and_then(|v| v.as_i64()) {
        Some(exp) if exp > 0 => exp < now_ms,
        _ => oa
            .get("expiresAt")
            .and_then(|v| v.as_i64())
            .map(|e| e < now_ms)
            .unwrap_or(false),
    }
}

#[cfg(test)]
mod tests {
    use super::{keychain_payload_email, normalize_codex_config};
    use serde_json::json;

    #[test]
    fn keychain_email_prefers_id_token_email_field() {
        let v = json!({"token": {"refresh_token": "r"}, "id_token_email": "a@b.com"});
        assert_eq!(keychain_payload_email(&v).as_deref(), Some("a@b.com"));
        assert_eq!(keychain_payload_email(&json!({"token": {}})), None);
    }

    #[test]
    fn flips_requires_openai_auth_when_key_present() {
        let auth = json!({"OPENAI_API_KEY": "sk-x"});
        let cfg =
            "model_provider = \"custom\"\n[model_providers.custom]\nrequires_openai_auth = false\n";
        assert!(normalize_codex_config(cfg, &auth).contains("requires_openai_auth = true"));
    }

    #[test]
    fn keeps_false_when_no_key_or_env_key_present() {
        let no_key = json!({"OPENAI_API_KEY": null});
        let cfg = "requires_openai_auth = false";
        assert!(normalize_codex_config(cfg, &no_key).contains("false"));

        let with_key = json!({"OPENAI_API_KEY": "sk-x"});
        let cfg_env = "env_key = \"MY_KEY\"\nrequires_openai_auth = false";
        assert!(normalize_codex_config(cfg_env, &with_key).contains("false"));
    }

    #[test]
    fn writes_openai_base_url_for_third_party_key() {
        let auth = json!({"OPENAI_API_KEY": "sk-x"});
        let cfg = "model_provider = \"custom\"\nmodel = \"gpt-5\"\n\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"https://relay.example.com\"\nrequires_openai_auth = true\n";
        let out = normalize_codex_config(cfg, &auth);
        assert!(out.contains("openai_base_url = \"https://relay.example.com\""));
        // 插在 model_provider 之后、section 之前
        let mp = out.find("model_provider =").unwrap();
        let ob = out.find("openai_base_url").unwrap();
        let sec = out.find("[model_providers").unwrap();
        assert!(mp < ob && ob < sec);
    }

    #[test]
    fn strips_openai_base_url_for_oauth_or_official() {
        let oauth = json!({"OPENAI_API_KEY": null});
        let cfg = "model_provider = \"custom\"\nopenai_base_url = \"https://relay.example.com\"\n\n[model_providers.custom]\nbase_url = \"https://relay.example.com\"\n";
        let out = normalize_codex_config(cfg, &oauth);
        assert!(!out.contains("openai_base_url"));
        assert!(out.contains("[model_providers.custom]"));

        // 官方 key（base_url 是 api.openai.com）也不写
        let key = json!({"OPENAI_API_KEY": "sk-x"});
        let official = "model_provider = \"custom\"\n\n[model_providers.custom]\nbase_url = \"https://api.openai.com/v1\"\n";
        assert!(!normalize_codex_config(official, &key).contains("openai_base_url"));
    }

    #[test]
    fn strip_top_level_keys_only_touches_top_level() {
        let cfg = "model_provider = \"custom\"\nopenai_base_url = \"https://r.example\"\nmodel = \"gpt-5\"\n\n[model_providers.custom]\nmodel_provider = \"keep-in-section\"\nbase_url = \"https://r.example\"\n";
        let out = super::strip_top_level_keys(cfg, &["openai_base_url", "model_provider"]);
        assert!(!out.contains("openai_base_url"));
        assert!(!out
            .lines()
            .take_while(|l| !l.starts_with('['))
            .any(|l| l.contains("model_provider")));
        // section 内的同名字段不动
        assert!(out.contains("model_provider = \"keep-in-section\""));
        assert!(out.contains("model = \"gpt-5\""));
    }

    #[test]
    fn strip_anthropic_env_removes_keys_and_empty_env() {
        // 三个 key 全清掉后 env 键也一起删，其余配置保留
        let s = r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"t","ANTHROPIC_BASE_URL":"https://r.example"},"model":"opus"}"#;
        let out = super::strip_anthropic_env(s).unwrap();
        assert!(!out.contains("ANTHROPIC"));
        assert!(!out.contains("\"env\""));
        assert!(out.contains("opus"));

        // env 里还有其他键时保留 env
        let s = r#"{"env":{"ANTHROPIC_API_KEY":"k","OTHER":"x"}}"#;
        let out = super::strip_anthropic_env(s).unwrap();
        assert!(!out.contains("ANTHROPIC"));
        assert!(out.contains("OTHER"));

        // 无相关配置 / 无 env → None（不写文件）
        assert!(super::strip_anthropic_env(r#"{"env":{"OTHER":"x"}}"#).is_none());
        assert!(super::strip_anthropic_env(r#"{"model":"opus"}"#).is_none());
    }

    #[test]
    fn set_oauth_account_preserves_compact_format() {
        let oa = json!({"emailAddress": "a@b.c"});
        let out = super::set_oauth_account(
            r#"{"numProfiles":2,"oauthAccount":{"emailAddress":"old@x.y"}}"#,
            &oa,
        )
        .unwrap();
        assert!(!out.contains('\n'));
        assert!(out.contains(r#""oauthAccount":{"emailAddress":"a@b.c"}"#));
        assert!(out.contains(r#""numProfiles":2"#));

        // 多行文件保持美化输出
        let pretty = "{\n  \"a\": 1\n}";
        let out = super::set_oauth_account(pretty, &oa).unwrap();
        assert!(out.contains('\n'));

        // 相同内容 → None；非法 JSON → None
        let same = r#"{"oauthAccount":{"emailAddress":"a@b.c"}}"#;
        assert!(super::set_oauth_account(same, &oa).is_none());
        assert!(super::set_oauth_account("not json", &oa).is_none());
    }
}
