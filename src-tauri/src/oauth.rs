use crate::models::Profile;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const LOGIN_CANCELLED: &str = "已取消登录";

/// 管理进行中的浏览器 OAuth 登录：支持手动取消，也允许新登录直接顶掉旧的未完成等待。
pub struct LoginCoordinator {
    op_lock: tauri::async_runtime::Mutex<()>,
    active: Mutex<Option<ActiveLogin>>,
    next_id: AtomicU64,
}

struct ActiveLogin {
    id: u64,
    cancel: Arc<AtomicBool>,
    listener_done: Arc<(Mutex<bool>, Condvar)>,
}

struct LoginSession<'a> {
    coord: &'a LoginCoordinator,
    id: u64,
    cancel: Arc<AtomicBool>,
    listener_done: Option<Arc<(Mutex<bool>, Condvar)>>,
}

struct DoneFlag(Arc<(Mutex<bool>, Condvar)>);

impl Drop for DoneFlag {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
}

impl LoginCoordinator {
    pub fn new() -> Self {
        Self {
            op_lock: tauri::async_runtime::Mutex::new(()),
            active: Mutex::new(None),
            next_id: AtomicU64::new(0),
        }
    }

    pub async fn cancel_active(&self) -> bool {
        let _op = self.op_lock.lock().await;
        self.cancel_current_locked().await
    }

    async fn cancel_current_locked(&self) -> bool {
        let prev = self.active.lock().unwrap().take();
        let Some(prev) = prev else {
            return false;
        };
        prev.cancel.store(true, Ordering::SeqCst);
        let done = prev.listener_done;
        let _ = tauri::async_runtime::spawn_blocking(move || {
            let (lock, cvar) = &*done;
            let mut finished = lock.lock().unwrap();
            while !*finished {
                finished = cvar.wait(finished).unwrap();
            }
        })
        .await;
        true
    }

    async fn begin(&self) -> LoginSession<'_> {
        let _op = self.op_lock.lock().await;
        self.cancel_current_locked().await;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let cancel = Arc::new(AtomicBool::new(false));
        let listener_done = Arc::new((Mutex::new(false), Condvar::new()));
        *self.active.lock().unwrap() = Some(ActiveLogin {
            id,
            cancel: cancel.clone(),
            listener_done: listener_done.clone(),
        });
        LoginSession {
            coord: self,
            id,
            cancel,
            listener_done: Some(listener_done),
        }
    }
}

impl LoginSession<'_> {
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn take_done_flag(&mut self) -> Option<DoneFlag> {
        self.listener_done.take().map(DoneFlag)
    }
}

impl Drop for LoginSession<'_> {
    fn drop(&mut self) {
        if let Some(done) = self.listener_done.take() {
            drop(DoneFlag(done));
        }
        let mut guard = self.coord.active.lock().unwrap();
        if guard.as_ref().is_some_and(|a| a.id == self.id) {
            *guard = None;
        }
    }
}

// sync from: Antigravity-Manager src-tauri/src/modules/oauth.rs + oauth_server.rs
mod google {
    pub const CLIENT_ID: &str =
        "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
    pub const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
    pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
    pub const USERINFO_URL: &str = "https://www.googleapis.com/oauth2/v2/userinfo";
    pub const SCOPES: &str = "openid https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile https://www.googleapis.com/auth/cclog https://www.googleapis.com/auth/experimentsandconfigs";
    pub const CALLBACK_PATH: &str = "/oauth-callback";
}

// sync from: Codex-Manager crates/core/src/auth/mod.rs
mod chatgpt {
    pub const ISSUER: &str = "https://auth.openai.com";
    pub const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
    pub const ORIGINATOR: &str = "codex_cli_rs";
    pub const SCOPE: &str =
        "openid profile email offline_access api.connectors.read api.connectors.invoke";
    pub const CALLBACK_PATH: &str = "/auth/callback";
    pub const PREFERRED_PORT: u16 = 1455;
}

struct Loopback {
    listener: TcpListener,
    redirect_uri: String,
}

/// 起一次性 loopback 回调服务（随机端口，仅适用于允许任意 loopback 端口的授权方，如 Google）
fn bind_loopback(path: &str) -> Result<Loopback> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).context("无法绑定本地回调端口")?;
    finish_loopback(listener, path)
}

/// 绑定固定端口（OpenAI 只注册了 localhost:1455，换端口会被拒绝）。
/// 被占用时自动结束占用进程（如常驻的 Codex-Manager）后重试一次，排除本进程
fn bind_loopback_strict(port: u16, path: &str) -> Result<Loopback> {
    match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => finish_loopback(l, path),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            log::info!("端口 {port} 被占用，尝试结束占用进程");
            free_port(port);
            let listener = TcpListener::bind(("127.0.0.1", port)).with_context(|| {
                format!("端口 {port} 仍被占用，请手动退出占用它的应用后重试（OpenAI 登录回调固定用 localhost:{port}）")
            })?;
            finish_loopback(listener, path)
        }
        Err(e) => Err(e).context("无法绑定本地回调端口"),
    }
}

/// 结束监听指定端口的其他进程（排除自己）
fn free_port(port: u16) {
    crate::platform::free_port(port);
}

fn finish_loopback(listener: TcpListener, path: &str) -> Result<Loopback> {
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    Ok(Loopback {
        listener,
        redirect_uri: format!("http://localhost:{port}{path}"),
    })
}

/// 非阻塞轮询等待浏览器回调，最多 180 秒；支持通过 cancel 立即退出并释放监听端口
fn wait_for_code(listener: &TcpListener, expect_state: &str, cancel: &AtomicBool) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("{LOGIN_CANCELLED}");
        }
        if Instant::now() > deadline {
            bail!("等待授权超时（180 秒）");
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf)?;
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");
                let (code, state) = parse_callback_query(path);
                let ok = code.is_some() && state.as_deref() == Some(expect_state);
                let body = if ok {
                    "授权成功，可以关闭此页面并返回 wswitch"
                } else {
                    "授权失败：state 校验不匹配或缺少 code"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n<html><body style=\"font-family:sans-serif;text-align:center;padding-top:80px\"><h2>{}</h2></body></html>",
                    body.len() + 100,
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                if ok {
                    return Ok(code.unwrap());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn parse_callback_query(path: &str) -> (Option<String>, Option<String>) {
    let query = match path.split('?').nth(1) {
        Some(q) => q,
        None => return (None, None),
    };
    let mut code = None;
    let mut state = None;
    for pair in query.split('&') {
        let mut kv = pair.splitn(2, '=');
        match (kv.next(), kv.next()) {
            (Some("code"), Some(v)) => code = Some(urlencoding_decode(v)),
            (Some("state"), Some(v)) => state = Some(urlencoding_decode(v)),
            _ => {}
        }
    }
    (code, state)
}

fn urlencoding_decode(s: &str) -> String {
    urlencoding::decode(s)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| s.to_string())
}

fn open_browser(url: &str) -> Result<()> {
    crate::platform::open_url(url)
}

fn random_string(len: usize) -> String {
    // PKCE 合法字符集内的随机串（uuid 是 hex + '-'，均属 unreserved）
    let mut s = String::new();
    while s.len() < len {
        s.push_str(&uuid::Uuid::new_v4().simple().to_string());
    }
    s.truncate(len);
    s
}

fn pkce_challenge(verifier: &str) -> String {
    use base64::Engine;
    use sha2::Digest;
    let digest = sha2::Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

// ---- Google 登录 ----

pub async fn google_login(client: &reqwest::Client, coord: &LoginCoordinator) -> Result<Profile> {
    let mut session = coord.begin().await;
    if session.is_cancelled() {
        bail!("{LOGIN_CANCELLED}");
    }
    let lb = bind_loopback(google::CALLBACK_PATH)?;
    if session.is_cancelled() {
        bail!("{LOGIN_CANCELLED}");
    }
    let state = uuid::Uuid::new_v4().to_string();
    let url = format!(
        "{}?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&include_granted_scopes=true&state={}",
        google::AUTH_URL,
        google::CLIENT_ID,
        urlencoding::encode(&lb.redirect_uri),
        urlencoding::encode(google::SCOPES),
        state,
    );
    open_browser(&url)?;

    let redirect_uri = lb.redirect_uri.clone();
    // 阻塞等待放进专用线程，收到 code 或被取消后 lb 随闭包销毁、端口立即释放
    let code = {
        let st = state.clone();
        let cancel = session.cancel.clone();
        let done_flag = session.take_done_flag();
        tauri::async_runtime::spawn_blocking(move || {
            let _flag = done_flag;
            let lb = lb;
            wait_for_code(&lb.listener, &st, &cancel)
        })
        .await
        .context("登录等待任务失败")??
    };
    if session.is_cancelled() {
        bail!("{LOGIN_CANCELLED}");
    }

    let client_secret = crate::quota::google::client_secret();
    let res = client
        .post(google::TOKEN_URL)
        .form(&[
            ("code", code.as_str()),
            ("client_id", google::CLIENT_ID),
            ("client_secret", client_secret.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .await
        .context("token 交换请求失败")?;
    if !res.status().is_success() {
        let status = res.status();
        let body = res.text().await.unwrap_or_default();
        bail!(
            "Google token 交换失败 {status}: {}",
            &body[..body.len().min(200)]
        );
    }
    let tokens: Value = res.json().await?;
    if session.is_cancelled() {
        bail!("{LOGIN_CANCELLED}");
    }
    let refresh_token = tokens
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .context("响应缺少 refresh_token（请确认授权时勾选了离线访问）")?
        .to_string();
    let access_token = tokens["access_token"]
        .as_str()
        .context("响应缺少 access_token")?;

    let info: Value = client
        .get(google::USERINFO_URL)
        .bearer_auth(access_token)
        .send()
        .await?
        .json()
        .await?;
    let email = info["email"]
        .as_str()
        .context("无法获取账号邮箱")?
        .to_string();

    Ok(Profile {
        id: String::new(),
        tool: "google".to_string(),
        name: email.clone(),
        kind: "oauth_google".to_string(),
        payload: json!({
            "email": email,
            "refresh_token": refresh_token,
        }),
        base_url: None,
        is_active: false,
        sort_index: 0,
    })
}

// ---- ChatGPT 登录 ----

pub async fn chatgpt_login(
    client: &reqwest::Client,
    coord: &LoginCoordinator,
) -> Result<Profile> {
    use chatgpt as c;
    let mut session = coord.begin().await;
    if session.is_cancelled() {
        bail!("{LOGIN_CANCELLED}");
    }
    let lb = bind_loopback_strict(c::PREFERRED_PORT, c::CALLBACK_PATH)?;
    if session.is_cancelled() {
        bail!("{LOGIN_CANCELLED}");
    }
    let state = uuid::Uuid::new_v4().to_string();
    let verifier = random_string(64);
    let challenge = pkce_challenge(&verifier);

    let url = format!(
        "{}/oauth/authorize?response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&id_token_add_organizations=true&codex_cli_simplified_flow=true&state={}&originator={}",
        c::ISSUER,
        c::CLIENT_ID,
        urlencoding::encode(&lb.redirect_uri),
        urlencoding::encode(c::SCOPE),
        challenge,
        state,
        c::ORIGINATOR,
    );
    open_browser(&url)?;

    let redirect_uri = lb.redirect_uri.clone();
    let code = {
        let st = state.clone();
        let cancel = session.cancel.clone();
        let done_flag = session.take_done_flag();
        tauri::async_runtime::spawn_blocking(move || {
            let _flag = done_flag;
            let lb = lb;
            wait_for_code(&lb.listener, &st, &cancel)
        })
        .await
        .context("登录等待任务失败")??
    };
    if session.is_cancelled() {
        bail!("{LOGIN_CANCELLED}");
    }

    let res = client
        .post(format!("{}/oauth/token", c::ISSUER))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("client_id", c::CLIENT_ID),
            ("code_verifier", verifier.as_str()),
        ])
        .send()
        .await
        .context("token 交换请求失败")?;
    if !res.status().is_success() {
        let status = res.status();
        let body = res.text().await.unwrap_or_default();
        bail!(
            "ChatGPT token 交换失败 {status}: {}",
            &body[..body.len().min(200)]
        );
    }
    let tokens: Value = res.json().await?;
    if session.is_cancelled() {
        bail!("{LOGIN_CANCELLED}");
    }
    let id_token = tokens["id_token"].as_str().context("响应缺少 id_token")?;
    let access_token = tokens["access_token"]
        .as_str()
        .context("响应缺少 access_token")?;
    let refresh_token = tokens["refresh_token"]
        .as_str()
        .context("响应缺少 refresh_token")?;

    // 从 id_token 里取邮箱和 chatgpt_account_id
    let claims = id_token
        .split('.')
        .nth(1)
        .and_then(|p| {
            use base64::Engine;
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(p)
                .ok()
        })
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .context("解析 id_token 失败")?;
    let email = claims["email"]
        .as_str()
        .or_else(|| claims["https://api.openai.com/profile"]["email"].as_str())
        .context("id_token 中无邮箱")?
        .to_string();
    let account_id = claims["https://api.openai.com/auth"]["chatgpt_account_id"]
        .as_str()
        .map(String::from);

    Ok(Profile {
        id: String::new(),
        tool: "codex".to_string(),
        name: email.clone(),
        kind: "oauth_chatgpt".to_string(),
        payload: json!({
            "tokens": {
                "id_token": id_token,
                "access_token": access_token,
                "refresh_token": refresh_token,
                "account_id": account_id,
            },
            "meta": {
                "label": email,
                "chatgptAccountId": account_id,
                "source": "wswitch-login",
            },
        }),
        base_url: None,
        is_active: false,
        sort_index: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_s256_base64url() {
        // RFC 7636 官方测试向量
        let v = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            pkce_challenge(v),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn parse_callback_extracts_code_and_state() {
        let (code, state) = parse_callback_query("/oauth-callback?code=abc%2F123&state=xyz");
        assert_eq!(code.as_deref(), Some("abc/123"));
        assert_eq!(state.as_deref(), Some("xyz"));
        let (code, _) = parse_callback_query("/oauth-callback?error=access_denied");
        assert!(code.is_none());
    }

    #[test]
    fn cancelling_wait_frees_listener_port_immediately() {
        let lb = bind_loopback("/cb").unwrap();
        let addr = lb.listener.local_addr().unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let cancel_bg = cancel.clone();
        let done_bg = done.clone();
        let handle = std::thread::spawn(move || {
            let _flag = DoneFlag(done_bg);
            let lb = lb;
            wait_for_code(&lb.listener, "state", &cancel_bg)
        });
        cancel.store(true, Ordering::SeqCst);
        let (lock, cvar) = &*done;
        let mut g = lock.lock().unwrap();
        while !*g {
            g = cvar.wait(g).unwrap();
        }
        let err = handle.join().unwrap().unwrap_err();
        assert_eq!(err.to_string(), LOGIN_CANCELLED);
        let rebound = TcpListener::bind(addr).unwrap();
        drop(rebound);
    }

    #[test]
    fn coordinator_cancels_previous_and_supersedes() {
        tauri::async_runtime::block_on(async {
            let coord = LoginCoordinator::new();
            assert!(!coord.cancel_active().await);

            let mut first = coord.begin().await;
            let lb = bind_loopback("/cb").unwrap();
            let addr = lb.listener.local_addr().unwrap();
            let cancel = first.cancel.clone();
            let flag = first.take_done_flag();
            let h = tauri::async_runtime::spawn_blocking(move || {
                let _flag = flag;
                let lb = lb;
                wait_for_code(&lb.listener, "s", &cancel)
            });

            let mut second = coord.begin().await;
            assert!(first.is_cancelled());
            assert!(!second.is_cancelled());
            assert_eq!(h.await.unwrap().unwrap_err().to_string(), LOGIN_CANCELLED);
            let rebound = TcpListener::bind(addr).unwrap();
            drop(rebound);

            let cancel2 = second.cancel.clone();
            let flag2 = second.take_done_flag();
            let lb2 = bind_loopback("/cb").unwrap();
            let h2 = tauri::async_runtime::spawn_blocking(move || {
                let _flag = flag2;
                let lb2 = lb2;
                wait_for_code(&lb2.listener, "s2", &cancel2)
            });

            assert!(coord.cancel_active().await);
            assert!(second.is_cancelled());
            assert_eq!(h2.await.unwrap().unwrap_err().to_string(), LOGIN_CANCELLED);
            drop(second);
            drop(first);
            assert!(!coord.cancel_active().await);
        });
    }
}
