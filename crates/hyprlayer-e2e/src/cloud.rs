//! Stub Cognito (hosted UI, token and revoke endpoints) and the Cloud API's `/v1/session` on one
//! loopback port, recording every request, plus a browser that follows the sign-in's redirects.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const CLIENT_ID: &str = "e2e-client";
pub const CODE: &str = "e2e-code-1";
/// `/v1/session` for the signed-in user, Octo Cat.
pub const SESSION: &str = r#"{"author":{"id":"octo@hyprlayer.invalid","name":"Octo Cat","email":"octo@hyprlayer.invalid","kind":"user"},"teamName":null,"capabilities":{}}"#;

/// The browser's walk from `start`, on the current tokio runtime.
pub fn spawn_browse(start: &str, loopback: &str) -> tokio::task::JoinHandle<Walk> {
    // Here, not only in `get`: a panic inside the task surfaces only when it's joined.
    for url in [start, loopback] {
        assert!(
            loopback_url(url).is_some(),
            "the test browser only starts on loopback HTTP(S) URLs, not {url}"
        );
    }
    let browser = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .resolve_to_addrs(
            "localhost",
            &[
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                SocketAddr::from((Ipv6Addr::LOCALHOST, 0)),
            ],
        )
        .build()
        .expect("build the browser");
    let (start, loopback) = (start.to_string(), loopback.to_string());
    tokio::spawn(async move { browse(&browser, &start, &loopback).await })
}

/// Decoded, so a percent-encoded port never reaches the evidence unscrubbed.
pub fn query(url: &str) -> BTreeMap<String, String> {
    reqwest::Url::parse(url)
        .map(|url| url.query_pairs().into_owned().collect())
        .unwrap_or_default()
}

/// Origin and path: the part of a hop that `$CLOUD` and `$LOOPBACK` scrub.
pub fn location(url: &str) -> String {
    reqwest::Url::parse(url)
        .map(|url| format!("{}{}", url.origin().ascii_serialization(), url.path()))
        .unwrap_or_default()
}

pub const SUCCESS_PAGE: &str = "https://hyprlayer.dev/signin/success";

pub struct Walk {
    pub hops: Vec<String>,
    pub forged: u16,
    pub favicon: u16,
    pub status: u16,
    pub page: String,
}

/// Follows one redirect at a time, as a browser does; before the real callback it tries
/// a forged one and a stray probe on the same listener.
async fn browse(browser: &reqwest::Client, start: &str, loopback: &str) -> Walk {
    let mut walk = Walk {
        hops: Vec::new(),
        forged: 0,
        favicon: 0,
        status: 0,
        page: String::new(),
    };
    let mut url = start.to_string();
    for _ in 0..7 {
        walk.hops.push(location(&url));
        // The browser leaves for the website here; the test never goes online.
        if location(&url) == SUCCESS_PAGE {
            break;
        }
        if location(&url) == format!("{loopback}/auth/callback") {
            let forged = format!("{loopback}/auth/callback?code=forged&state=wrong");
            walk.forged = get(browser, &forged).await.0;
            walk.favicon = get(browser, &format!("{loopback}/favicon.ico")).await.0;
        }
        let (status, next, body) = get(browser, &url).await;
        walk.status = status;
        walk.page = body;
        match next {
            Some(next) => url = next,
            None => break,
        }
    }
    walk
}

async fn get(browser: &reqwest::Client, url: &str) -> (u16, Option<String>, String) {
    let url = loopback_url(url).expect("the test browser only fetches loopback HTTP(S) URLs");
    let Ok(response) = browser.get(url).send().await else {
        return (0, None, String::new());
    };
    let status = response.status().as_u16();
    let next = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    (status, next, response.text().await.unwrap_or_default())
}

fn loopback_url(input: &str) -> Option<reqwest::Url> {
    reqwest::Url::parse(input).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some_and(|host| {
                host == "localhost"
                    || host
                        .trim_matches(['[', ']'])
                        .parse::<IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            })
    })
}

#[cfg(test)]
mod tests {
    use super::loopback_url;

    #[test]
    fn test_browser_accepts_only_loopback_http() {
        for url in ["http://localhost:1234", "http://127.0.0.1", "https://[::1]"] {
            assert!(loopback_url(url).is_some(), "{url}");
        }
        for url in [
            "https://example.invalid",
            "http://localhost@example.invalid",
            "http://0.0.0.0",
            "file://localhost/fixture",
        ] {
            assert!(loopback_url(url).is_none(), "{url}");
        }
    }
}

#[derive(Clone)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub form: BTreeMap<String, String>,
    pub authorization: Option<String>,
}

#[derive(Default)]
pub struct StubState {
    pub seen: Vec<Seen>,
    challenge: Option<String>,
    redirect_uri: Option<String>,
    pub issued: u32,
    access: Option<String>,
    refresh: Option<String>,
    pub expires_in: u64,
    pub refresh_unavailable: bool,
    pub refresh_invalid: bool,
    pub revoke_unavailable: bool,
    /// The user declines on GitHub: authorize redirects back with `error=access_denied`.
    pub deny: bool,
}

/// Cognito's hosted UI and token endpoint plus the Cloud API's `/v1/session`, on one
/// loopback port, recording every request.
pub struct Stub {
    pub base: String,
    state: Arc<Mutex<StubState>>,
}

impl Stub {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the stub");
        let base = format!("http://{}", listener.local_addr().expect("stub address"));
        let state = Arc::new(Mutex::new(StubState {
            expires_in: 3600,
            ..StubState::default()
        }));
        let shared = state.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, shared.clone()));
            }
        });
        Self { base, state }
    }

    pub fn state(&self) -> std::sync::MutexGuard<'_, StubState> {
        self.state.lock().expect("stub state")
    }

    /// Where the request log stands now, for `since` and `trail`.
    pub fn mark(&self) -> usize {
        self.state().seen.len()
    }

    pub fn since(&self, mark: usize, method: &str, path: &str) -> Vec<Seen> {
        self.state()
            .seen
            .iter()
            .skip(mark)
            .filter(|seen| seen.method == method && seen.path == path)
            .cloned()
            .collect()
    }

    /// The session and token requests after `mark`, in order.
    pub fn trail(&self, mark: usize) -> Vec<String> {
        self.state()
            .seen
            .iter()
            .skip(mark)
            .filter(|seen| matches!(seen.path.as_str(), "/v1/session" | "/oauth2/token"))
            .map(|seen| format!("{} {}", seen.method, seen.path))
            .collect()
    }

    pub fn seen(&self, method: &str, path: &str) -> Vec<Seen> {
        self.state()
            .seen
            .iter()
            .filter(|seen| seen.method == method && seen.path == path)
            .cloned()
            .collect()
    }
}

async fn serve(mut stream: TcpStream, state: Arc<Mutex<StubState>>) {
    let Some(seen) = read_request(&mut stream).await else {
        return;
    };
    let response = route(&seen, &state);
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn read_request(stream: &mut TcpStream) -> Option<Seen> {
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    let head_end = loop {
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
        let n = stream.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        bytes.extend_from_slice(&buf[..n]);
    };
    let head = String::from_utf8_lossy(&bytes[..head_end]).into_owned();
    let mut lines = head.lines();
    let mut request_line = lines.next()?.split(' ');
    let method = request_line.next()?.to_string();
    let target = request_line.next()?.to_string();
    let mut content_length = 0;
    let mut authorization = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => content_length = value.trim().parse().unwrap_or(0),
            "authorization" => authorization = Some(value.trim().to_string()),
            _ => {}
        }
    }
    while bytes.len() < head_end + content_length {
        let n = stream.read(&mut buf).await.ok()?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
    }
    let body = String::from_utf8_lossy(&bytes[head_end..]).into_owned();
    let url = reqwest::Url::parse(&format!("http://stub{target}")).ok()?;
    Some(Seen {
        method,
        path: url.path().to_string(),
        query: url.query_pairs().into_owned().collect(),
        form: query(&format!("http://stub/?{body}")),
        authorization,
    })
}

fn route(seen: &Seen, state: &Mutex<StubState>) -> String {
    let mut stub = state.lock().expect("stub state");
    stub.seen.push(seen.clone());
    let param = |key: &str| seen.query.get(key).cloned().unwrap_or_default();
    let field = |key: &str| seen.form.get(key).cloned().unwrap_or_default();
    match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/logout") if param("client_id") == CLIENT_ID => redirect(&param("logout_uri")),
        ("GET", "/oauth2/authorize") => {
            stub.challenge = Some(param("code_challenge"));
            stub.redirect_uri = Some(param("redirect_uri"));
            let answer = if stub.deny {
                ("error", "access_denied".to_string())
            } else {
                ("code", CODE.to_string())
            };
            let back = reqwest::Url::parse_with_params(
                &param("redirect_uri"),
                [answer, ("state", param("state"))],
            )
            .map(String::from)
            .unwrap_or_default();
            redirect(&back)
        }
        ("POST", "/oauth2/token") if field("grant_type") == "refresh_token" => {
            if stub.refresh_unavailable {
                return respond(503, r#"{"message":"unavailable"}"#);
            }
            let known = stub.refresh.as_deref() == Some(field("refresh_token").as_str());
            if stub.refresh_invalid || field("client_id") != CLIENT_ID || !known {
                return respond(400, r#"{"error":"invalid_grant"}"#);
            }
            stub.issued += 1;
            let n = stub.issued;
            stub.access = Some(format!("e2e-access-{n}"));
            // Cognito answers a refresh without a refresh token.
            let tokens = json!({
                "id_token": format!("e2e-id-{n}"),
                "access_token": format!("e2e-access-{n}"),
                "expires_in": stub.expires_in,
                "token_type": "Bearer",
            });
            respond(200, &tokens.to_string())
        }
        ("POST", "/oauth2/revoke") => {
            if stub.revoke_unavailable {
                respond(503, r#"{"message":"unavailable"}"#)
            } else {
                respond(200, "{}")
            }
        }
        ("POST", "/oauth2/token") => {
            let s256 = URL_SAFE_NO_PAD.encode(Sha256::digest(field("code_verifier").as_bytes()));
            let valid = field("grant_type") == "authorization_code"
                && field("client_id") == CLIENT_ID
                && field("code") == CODE
                && stub.redirect_uri.as_deref() == Some(field("redirect_uri").as_str())
                && stub.challenge.as_deref() == Some(s256.as_str());
            if !valid {
                return respond(400, r#"{"error":"invalid_grant"}"#);
            }
            stub.issued += 1;
            let n = stub.issued;
            stub.access = Some(format!("e2e-access-{n}"));
            stub.refresh = Some(format!("e2e-refresh-{n}"));
            let tokens = json!({
                "id_token": format!("e2e-id-{n}"),
                "access_token": format!("e2e-access-{n}"),
                "refresh_token": format!("e2e-refresh-{n}"),
                "expires_in": stub.expires_in,
                "token_type": "Bearer",
            });
            respond(200, &tokens.to_string())
        }
        ("GET", "/v1/session") => {
            let current = stub
                .access
                .as_ref()
                .map(|access| format!("Bearer {access}"));
            if current.is_some() && seen.authorization == current {
                respond(200, SESSION)
            } else {
                respond(401, r#"{"message":"Unauthorized"}"#)
            }
        }
        _ => respond(404, "{}"),
    }
}

fn respond(status: u16, body: &str) -> String {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        503 => "Service Unavailable",
        _ => "Not Found",
    };
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn redirect(location: &str) -> String {
    format!(
        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}
