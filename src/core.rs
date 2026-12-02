//! Rustify's own Spotify core.
//!
//! Replaces librespot-core for everything Rustify needs (playback is done by Spotify Soloist):
//! * OAuth 2.0 authorization-code login with PKCE (browser + local redirect listener),
//! * access-token refresh,
//! * an HTTP client for Spotify's internal API ("spclient") with a global concurrency limit,
//!   retries with back-off on 429/5xx, and token renewal on 401.
//!
//! There is no long-lived connection to Spotify's access points: every call is plain HTTPS,
//! which keeps the process small. Protocol knowledge (endpoints, client id, protobuf schemas)
//! comes from the librespot project (MIT).

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use reqwest::Method;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde::Deserialize;
use sha2::Digest;
use tokio::sync::{Mutex, Semaphore};

/// Spotify desktop ("keymaster") client id – the same one librespot uses.
pub const CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";
pub const REDIRECT_URI: &str = "http://127.0.0.1:8898/login";
const SPCLIENT: &str = "https://spclient.wg.spotify.com";
const ACCOUNTS: &str = "https://accounts.spotify.com";
const USER_AGENT: &str = "Spotify/127700358 Win32_x86_64/0 (PC desktop)";
/// Max parallel requests to Spotify; more than this triggers "resource exhausted".
const MAX_PARALLEL: usize = 6;

pub const SCOPES: &[&str] = &[
    "streaming",
    "user-read-private",
    "user-read-email",
    "playlist-read-private",
    "playlist-read-collaborative",
    "playlist-modify-private",
    "playlist-modify-public",
    "user-library-read",
    "user-library-modify",
    "user-follow-read",
    "user-follow-modify",
    "user-top-read",
    "user-read-recently-played",
    "user-read-playback-state",
    "user-modify-playback-state",
    "user-read-currently-playing",
];

const LOGIN_DONE_HTML: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Rustify</title></head>
<body style="background:#121212;color:#fff;font-family:Segoe UI,sans-serif;display:flex;align-items:center;justify-content:center;height:100vh">
<div style="text-align:center"><h1>Zalogowano ✔</h1><p>Możesz zamknąć tę kartę i wrócić do Rustify.</p></div></body></html>"#;

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
}

struct TokenState {
    access: String,
    expires_at: Instant,
    refresh: String,
}

pub type RefreshCallback = Arc<dyn Fn(&str) + Send + Sync>;

pub struct Core {
    http: reqwest::Client,
    token: Mutex<TokenState>,
    on_refresh: Option<RefreshCallback>,
    limiter: Semaphore,
    username: String,
    display_name: String,
    country: String,
}

impl Core {
    /// Logs in with a stored refresh token (no browser). `on_refresh` persists rotated tokens.
    /// `known_username`: the canonical Spotify username if we already know it (cached).
    pub async fn connect(
        refresh_token: &str,
        known_username: Option<String>,
        on_refresh: Option<RefreshCallback>,
    ) -> Result<Arc<Core>> {
        let http = http_client()?;
        let t = refresh(&http, refresh_token).await?;
        let refresh_tok = t.refresh_token.clone().unwrap_or_else(|| refresh_token.to_string());
        if let Some(cb) = &on_refresh {
            cb(&refresh_tok);
        }
        let mut core = Core {
            http,
            token: Mutex::new(TokenState {
                access: t.access_token,
                expires_at: Instant::now() + Duration::from_secs(t.expires_in),
                refresh: refresh_tok,
            }),
            on_refresh,
            limiter: Semaphore::new(MAX_PARALLEL),
            username: String::new(),
            display_name: String::new(),
            country: local_country(),
        };
        core.username = match known_username.filter(|u| !u.is_empty()) {
            Some(u) => u,
            None => core.username_from_web_api().await?,
        };
        core.display_name = core.display_name_of(&core.username).await.unwrap_or_else(|_| core.username.clone());
        Ok(Arc::new(core))
    }

    /// Interactive login: opens the browser, waits for the redirect, returns a refresh token.
    pub async fn login_interactive() -> Result<String> {
        let verifier = random_urlsafe(64);
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()));
        let state = random_urlsafe(16);
        let url = format!(
            "{ACCOUNTS}/authorize?response_type=code&client_id={CLIENT_ID}&redirect_uri={}&scope={}\
             &code_challenge_method=S256&code_challenge={challenge}&state={state}",
            urlencode(REDIRECT_URI),
            urlencode(&SCOPES.join(" ")),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:8898")
            .await
            .context(crate::i18n::tr("port 8898 zajęty – zamknij inne programy logujące do Spotify"))?;
        open_browser(&url);

        let code = tokio::time::timeout(Duration::from_secs(300), wait_for_code(&listener, &state))
            .await
            .map_err(|_| anyhow!("{}", crate::i18n::tr("Przekroczono czas logowania (5 min)").to_string()))??;

        let http = http_client()?;
        let resp = http
            .post(format!("{ACCOUNTS}/api/token"))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", REDIRECT_URI),
                ("client_id", CLIENT_ID),
                ("code_verifier", verifier.as_str()),
            ])
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("wymiana kodu nieudana: HTTP {}", resp.status());
        }
        let t: TokenResponse = resp.json().await?;
        t.refresh_token.ok_or_else(|| anyhow!("{}", crate::i18n::tr("Spotify nie zwrócił refresh tokenu").to_string()))
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// Two-letter market used to pick an artist's top tracks.
    pub fn country(&self) -> &str {
        &self.country
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// A valid access token (refreshed when it is about to expire).
    pub async fn token(&self) -> Result<String> {
        let mut t = self.token.lock().await;
        if Instant::now() + Duration::from_secs(60) >= t.expires_at {
            let r = refresh(&self.http, &t.refresh).await?;
            t.access = r.access_token;
            t.expires_at = Instant::now() + Duration::from_secs(r.expires_in);
            if let Some(new) = r.refresh_token {
                if new != t.refresh {
                    t.refresh = new;
                    if let Some(cb) = &self.on_refresh {
                        cb(&t.refresh);
                    }
                }
            }
        }
        Ok(t.access.clone())
    }

    async fn force_refresh(&self) {
        self.token.lock().await.expires_at = Instant::now();
    }

    /// Request to the internal API. `path` is relative to spclient (or a full URL).
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        content_type: Option<&str>,
        accept: Option<&str>,
        body: Option<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        self.request_with_headers(method, path, content_type, accept, body, &[]).await
    }

    /// Like `request`, with extra headers (e.g. the Connect connection id).
    pub async fn request_with_headers(
        &self,
        method: Method,
        path: &str,
        content_type: Option<&str>,
        accept: Option<&str>,
        body: Option<Vec<u8>>,
        headers: &[(&str, String)],
    ) -> Result<Vec<u8>> {
        let url = if path.starts_with("http") { path.to_string() } else { format!("{SPCLIENT}{path}") };
        let _permit = self.limiter.acquire().await?;
        let mut delay = Duration::from_millis(400);
        for attempt in 0..6 {
            let token = self.token().await?;
            let mut rb = self
                .http
                .request(method.clone(), &url)
                .bearer_auth(&token)
                .header("App-Platform", "Win32_x86_64")
                .header("Spotify-App-Version", "127700358");
            if let Some(ct) = content_type {
                rb = rb.header(CONTENT_TYPE, ct);
            }
            if let Some(a) = accept {
                rb = rb.header(ACCEPT, a);
            }
            if let Some(b) = &body {
                rb = rb.body(b.clone());
            }
            for (k, v) in headers {
                rb = rb.header(*k, v);
            }
            let resp = match rb.send().await {
                Ok(r) => r,
                Err(e) if attempt < 2 => {
                    log::debug!("spclient network error ({e}), retrying");
                    tokio::time::sleep(delay).await;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let status = resp.status().as_u16();
            match status {
                200..=299 => return Ok(resp.bytes().await?.to_vec()),
                401 if attempt == 0 => self.force_refresh().await,
                429 | 500 | 502 | 503 | 504 => {
                    let wait = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse::<u64>().ok())
                        .map(Duration::from_secs)
                        .unwrap_or(delay)
                        .min(Duration::from_secs(10));
                    log::debug!("spclient {status} on {path}, retry in {wait:?}");
                    tokio::time::sleep(wait).await;
                    delay = (delay * 2).min(Duration::from_secs(8));
                }
                404 => bail!("Nie znaleziono ({path})"),
                _ => bail!("HTTP {status} ({path})"),
            }
        }
        bail!("{}", crate::i18n::trf("Spotify jest przeciążony – spróbuj za chwilę ({})", &[&path]))
    }

    pub async fn get_json(&self, path: &str) -> Result<serde_json::Value> {
        let b = self.request(Method::GET, path, None, Some("application/json"), None).await?;
        Ok(serde_json::from_slice(&b)?)
    }

    pub async fn get_protobuf(&self, path: &str) -> Result<Vec<u8>> {
        self.request(Method::GET, path, None, Some("application/x-protobuf"), None).await
    }

    pub async fn post_protobuf(&self, path: &str, body: Vec<u8>) -> Result<Vec<u8>> {
        self.request(Method::POST, path, Some("application/x-protobuf"), Some("application/x-protobuf"), Some(body))
            .await
    }

    async fn display_name_of(&self, user: &str) -> Result<String> {
        let v = self
            .get_json(&format!("/user-profile-view/v3/profile/{}?playlist_limit=0&artist_limit=0", urlencode(user)))
            .await?;
        Ok(v.get("name").and_then(|n| n.as_str()).filter(|n| !n.is_empty()).unwrap_or(user).to_string())
    }

    /// The internal profile endpoint only answers "me", so the canonical username comes from the
    /// public Web API once (it is rate-limited, hence the patient retries) and is cached afterwards.
    async fn username_from_web_api(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Me {
            id: String,
        }
        for attempt in 0..8 {
            let token = self.token().await?;
            let resp = self.http.get("https://api.spotify.com/v1/me").bearer_auth(&token).send().await?;
            match resp.status().as_u16() {
                200 => return Ok(resp.json::<Me>().await?.id),
                429 | 500 | 502 | 503 => {
                    let wait = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(5)
                        .clamp(2, 30);
                    log::info!("waiting {wait}s for the Web API to read the username (attempt {attempt})");
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
                s => bail!("{}", crate::i18n::trf("nie udało się odczytać nazwy użytkownika (HTTP {})", &[&s])),
            }
        }
        bail!("{}", crate::i18n::tr("Spotify jest przeciążony – nie udało się odczytać nazwy użytkownika, spróbuj ponownie").to_string())
    }
}

// ------------------------------------------------------------- helpers

fn http_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(20))
        .pool_max_idle_per_host(4)
        .build()?)
}

async fn refresh(http: &reqwest::Client, refresh_token: &str) -> Result<TokenResponse> {
    let resp = http
        .post(format!("{ACCOUNTS}/api/token"))
        .form(&[("grant_type", "refresh_token"), ("refresh_token", refresh_token), ("client_id", CLIENT_ID)])
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("{}", crate::i18n::trf("odświeżenie tokenu nieudane (HTTP {}) – zaloguj się ponownie", &[&resp.status()]));
    }
    Ok(resp.json().await?)
}

async fn wait_for_code(listener: &tokio::net::TcpListener, state: &str) -> Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    loop {
        let (mut sock, _) = listener.accept().await?;
        let mut buf = vec![0u8; 8192];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        // "GET /login?code=...&state=... HTTP/1.1"
        let target = req.split_whitespace().nth(1).unwrap_or("");
        if !target.starts_with("/login") {
            let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
            continue;
        }
        let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
        let param = |k: &str| {
            query.split('&').find_map(|kv| kv.split_once('=').filter(|(key, _)| *key == k).map(|(_, v)| urldecode(v)))
        };
        let body = LOGIN_DONE_HTML;
        let _ = sock
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await;
        if let Some(err) = param("error") {
            bail!("{}", crate::i18n::trf("Spotify odrzucił logowanie: {}", &[&err]));
        }
        if param("state").as_deref() != Some(state) {
            bail!("{}", crate::i18n::tr("nieprawidłowy parametr state w przekierowaniu").to_string());
        }
        return param("code").ok_or_else(|| anyhow!("brak kodu w przekierowaniu"));
    }
}

fn open_browser(url: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // rundll32 avoids cmd.exe parsing the '&' characters in the URL.
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(0x0800_0000)
            .spawn();
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

fn random_urlsafe(n: usize) -> String {
    use rand::Rng;
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    let mut rng = rand::rng();
    (0..n).map(|_| CHARS[rng.random_range(0..CHARS.len())] as char).collect()
}

pub fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn urldecode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Country from the Windows user locale (e.g. "pl-PL" -> "PL"); used for market-specific data.
fn local_country() -> String {
    crate::platform::region().unwrap_or_else(|| "US".into())
}

// ------------------------------------------------------------- Spotify ids

const B62: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// 16-byte gid -> 22-char base62 id.
pub fn gid_to_b62(gid: &[u8]) -> Option<String> {
    if gid.len() != 16 {
        return None;
    }
    let mut n = u128::from_be_bytes(gid.try_into().ok()?);
    let mut out = [b'0'; 22];
    for i in (0..22).rev() {
        out[i] = B62[(n % 62) as usize];
        n /= 62;
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// 22-char base62 id -> 16-byte gid.
pub fn b62_to_gid(id: &str) -> Option<[u8; 16]> {
    if id.len() != 22 {
        return None;
    }
    let mut n: u128 = 0;
    for c in id.bytes() {
        let d = B62.iter().position(|&x| x == c)? as u128;
        n = n.checked_mul(62)?.checked_add(d)?;
    }
    Some(n.to_be_bytes())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// "spotify:track:ID" -> ("track", "ID")
pub fn split_uri(uri: &str) -> Option<(&str, &str)> {
    let rest = uri.strip_prefix("spotify:")?;
    // spotify:user:<name>:playlist:<id> → playlist
    if let Some((_, id)) = rest.rsplit_once(":playlist:") {
        return Some(("playlist", id));
    }
    rest.split_once(':')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base62_roundtrip() {
        let id = "2AT8iROs4FQueDv2c8q2KE";
        let gid = b62_to_gid(id).unwrap();
        assert_eq!(gid_to_b62(&gid).unwrap(), id);
    }

    #[test]
    fn urldecode_works() {
        assert_eq!(urldecode("a%20b+c"), "a b c");
    }
}
