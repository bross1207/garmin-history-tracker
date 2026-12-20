//! Client for the Garmin Connect Personal API.
//!
//! The flow is Garmin's documented one: the personal API key is exchanged
//! for a short-lived access token, and the token is sent with each data
//! request. Requests are paced, and retried politely when Garmin says to
//! slow down, because Garmin publishes no rate limits.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::Value;

pub const DEFAULT_BASE_URL: &str = "https://personal.connectapi.garmin.com";
const TOKEN_PATH: &str = "/personalapitoken-service/personal-api/personal-api-key/token";
/// Minimum gap between requests.
const PACE: Duration = Duration::from_millis(400);
/// Ask for a new token when the current one has less than this left.
const TOKEN_MARGIN_SECS: i64 = 3600;

#[derive(Debug, Clone, PartialEq)]
pub enum ApiError {
    /// No key could be found; the message says where it was looked for.
    NoKey(String),
    /// Garmin rejected the key (expired, deleted or mistyped).
    KeyRejected(String),
    /// Still rate limited after waiting and retrying.
    RateLimited,
    /// Any other HTTP status.
    Http { status: u16, body: String },
    /// Could not connect, or the connection failed.
    Network(String),
    /// The response was not the JSON expected.
    BadResponse(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::NoKey(message) => write!(f, "{message}"),
            ApiError::KeyRejected(detail) => write!(
                f,
                "Garmin rejected the API key ({detail}). It may have expired or been deleted; \
                 create a new one in Garmin Connect and save it to the key file."
            ),
            ApiError::RateLimited => write!(f, "Garmin is rate limiting requests. Try again later."),
            ApiError::Http { status, body } => {
                let detail: String = body.chars().take(200).collect();
                write!(f, "Garmin returned HTTP {status}: {detail}")
            }
            ApiError::Network(message) => write!(f, "Could not reach Garmin: {message}"),
            ApiError::BadResponse(message) => write!(f, "Unexpected response from Garmin: {message}"),
        }
    }
}

impl ApiError {
    /// Errors that will fail every request, so a sync should stop.
    pub fn is_fatal(&self) -> bool {
        matches!(
            self,
            ApiError::NoKey(_) | ApiError::KeyRejected(_) | ApiError::RateLimited | ApiError::Network(_)
        )
    }
}

/// Where the key file is expected: `~/.garmin-dash/api-key`.
pub fn default_key_file() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(".garmin-dash").join("api-key")
}

/// Finds the API key. Order: the `GARMIN_PERSONAL_API_KEY` variable, then
/// `~/.garmin-dash/api-key`, then the file Garmin's own command-line tool
/// uses (`~/.config/garmin/connect-personal-api-key`).
/// Returns the key and a description of where it came from.
pub fn find_key() -> Result<(String, String), ApiError> {
    if let Ok(key) = std::env::var("GARMIN_PERSONAL_API_KEY")
        && !key.trim().is_empty() {
            return Ok((key.trim().to_string(), "the GARMIN_PERSONAL_API_KEY variable".into()));
        }
    let mut candidates = vec![default_key_file()];
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".config").join("garmin").join("connect-personal-api-key"));
    }
    for path in &candidates {
        if let Ok(contents) = std::fs::read_to_string(path) {
            let key = contents.trim();
            if !key.is_empty() {
                return Ok((key.to_string(), path.display().to_string()));
            }
        }
    }
    Err(ApiError::NoKey(format!(
        "No API key found. Save your Garmin Connect Personal API key in {}",
        default_key_file().display()
    )))
}

/// The base URL to use: `GARMIN_PERSONAL_API_BASE_URL` if set, else
/// Garmin's. Plain http is refused except for this machine, so the key
/// can never travel unencrypted.
pub fn base_url() -> Result<String, ApiError> {
    let raw = std::env::var("GARMIN_PERSONAL_API_BASE_URL").unwrap_or_default();
    check_base_url(if raw.trim().is_empty() { DEFAULT_BASE_URL } else { raw.trim() })
}

fn check_base_url(url: &str) -> Result<String, ApiError> {
    let url = url.trim_end_matches('/');
    let local = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|prefix| url == *prefix || url.starts_with(&format!("{prefix}:")));
    if url.starts_with("https://") || local {
        Ok(url.to_string())
    } else {
        Err(ApiError::NoKey(format!(
            "Refusing to send the API key to {url}: the address must start with https://"
        )))
    }
}

/// Reads the expiry time (Unix seconds) out of a JWT access token.
fn jwt_expiry(token: &str) -> Option<i64> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64url_decode(payload)?;
    serde_json::from_slice::<Value>(&bytes).ok()?["exp"].as_i64()
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

struct Token {
    value: String,
    expires_unix: i64,
}

pub struct Api {
    base: String,
    key: String,
    agent: ureq::Agent,
    token: Option<Token>,
    last_request: Option<Instant>,
    /// Requests made so far, for the sync summary.
    pub requests: u32,
    /// Shortened in tests so retries don't take minutes.
    wait_scale: f64,
}

/// A response before JSON parsing.
struct Reply {
    status: u16,
    retry_after: Option<u64>,
    body: Vec<u8>,
}

impl Reply {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// The largest response accepted. Activity files for a very long ride with
/// one-second recording are a few megabytes.
const MAX_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;

impl Api {
    pub fn new(base: String, key: String) -> Api {
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(45)))
                .http_status_as_error(false)
                .build(),
        );
        Api { base, key, agent, token: None, last_request: None, requests: 0, wait_scale: 1.0 }
    }

    fn pause(&self, seconds: f64) {
        std::thread::sleep(Duration::from_secs_f64((seconds * self.wait_scale).max(0.0)));
    }

    fn pace(&mut self) {
        if let Some(last) = self.last_request {
            let since = last.elapsed();
            let gap = PACE.mul_f64(self.wait_scale);
            if since < gap {
                std::thread::sleep(gap - since);
            }
        }
        self.last_request = Some(Instant::now());
        self.requests += 1;
    }

    fn send(&mut self, post: bool, url: &str, authorization: &str, accept: &str) -> Result<Reply, ApiError> {
        self.pace();
        let result = if post {
            self.agent
                .post(url)
                .header("Accept", "*/*")
                .header("Authorization", authorization)
                .send_empty()
        } else {
            self.agent
                .get(url)
                .header("Accept", accept)
                .header("Authorization", authorization)
                .call()
        };
        let mut response = result.map_err(|e| ApiError::Network(e.to_string()))?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse().ok());
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_vec()
            .map_err(|e| ApiError::Network(e.to_string()))?;
        Ok(Reply { status, retry_after, body })
    }

    /// Returns a valid access token, exchanging the key for one if needed.
    fn access_token(&mut self) -> Result<String, ApiError> {
        let now = chrono::Utc::now().timestamp();
        if let Some(token) = &self.token
            && token.expires_unix - now > TOKEN_MARGIN_SECS {
                return Ok(token.value.clone());
            }
        let url = format!("{}{TOKEN_PATH}", self.base);
        let authorization = format!("ApiKey {}", self.key);
        let reply = self.send(true, &url, &authorization, "*/*")?;
        match reply.status {
            200..=299 => {}
            401 | 403 => return Err(ApiError::KeyRejected(format!("HTTP {}", reply.status))),
            429 => return Err(ApiError::RateLimited),
            status => return Err(ApiError::Http { status, body: reply.text() }),
        }
        // Garmin answers with the bare token; accept JSON as well.
        let body = reply.text();
        let text = body.trim();
        let value = match serde_json::from_str::<Value>(text) {
            Ok(Value::String(token)) => token,
            Ok(json) => json["access_token"]
                .as_str()
                .or(json["accessToken"].as_str())
                .map(str::to_string)
                .ok_or_else(|| ApiError::BadResponse("no access token in the token response".into()))?,
            Err(_) => text.to_string(),
        };
        if value.is_empty() {
            return Err(ApiError::BadResponse("empty token response".into()));
        }
        // Tokens last 24 hours; if the expiry can't be read, assume less.
        let expires_unix = jwt_expiry(&value).unwrap_or(now + 20 * 3600);
        self.token = Some(Token { value: value.clone(), expires_unix });
        Ok(value)
    }

    /// GETs `path` with `query`, returning the parsed JSON. A 204 or 404
    /// ("nothing for that date") comes back as `Value::Null`.
    pub fn get(&mut self, path: &str, query: &[(&str, String)]) -> Result<Value, ApiError> {
        let mut url = format!("{}{path}", self.base);
        for (index, (name, value)) in query.iter().enumerate() {
            url.push(if index == 0 { '?' } else { '&' });
            url.push_str(&format!("{name}={value}"));
        }
        match self.request(&url, "application/json")? {
            None => Ok(Value::Null),
            Some(body) if body.iter().all(u8::is_ascii_whitespace) => Ok(Value::Null),
            Some(body) => {
                serde_json::from_slice(&body).map_err(|e| ApiError::BadResponse(format!("{path}: {e}")))
            }
        }
    }

    /// GETs `path` and returns the response as it came: used for activity
    /// files, which are not JSON. `None` when Garmin has nothing there.
    pub fn download(&mut self, path: &str) -> Result<Option<Vec<u8>>, ApiError> {
        let url = format!("{}{path}", self.base);
        Ok(self.request(&url, "*/*")?.filter(|body| !body.is_empty()))
    }

    /// One GET with the waiting and retrying every request gets. `None`
    /// for a 204 or 404.
    fn request(&mut self, url: &str, accept: &str) -> Result<Option<Vec<u8>>, ApiError> {
        let mut refreshed_token = false;
        let mut slow_downs = 0;
        let mut server_errors = 0;
        loop {
            let token = self.access_token()?;
            let reply = self.send(false, url, &format!("Bearer {token}"), accept)?;
            match reply.status {
                204 | 404 => return Ok(None),
                200..=299 => return Ok(Some(reply.body)),
                401 if !refreshed_token => {
                    // The token may have been revoked early: get a fresh one once.
                    self.token = None;
                    refreshed_token = true;
                }
                401 => return Err(ApiError::KeyRejected("HTTP 401".into())),
                429 if slow_downs < 2 => {
                    slow_downs += 1;
                    self.pause(reply.retry_after.unwrap_or(30).min(120) as f64);
                }
                429 => return Err(ApiError::RateLimited),
                500..=599 if server_errors < 2 => {
                    server_errors += 1;
                    self.pause(3.0 * server_errors as f64);
                }
                status => return Err(ApiError::Http { status, body: reply.text() }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    #[test]
    fn decodes_jwt_expiry() {
        // header.payload.signature with payload {"sub":"u","exp":1797600000}
        let token = "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJ1IiwiZXhwIjoxNzk3NjAwMDAwfQ.c2ln";
        assert_eq!(jwt_expiry(token), Some(1_797_600_000));
        assert_eq!(jwt_expiry("not-a-jwt"), None);
        assert_eq!(jwt_expiry("a.!!!.c"), None);
        assert_eq!(base64url_decode("aGVsbG8").unwrap(), b"hello");
        assert_eq!(base64url_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64url_decode("_-8").unwrap(), [0xff, 0xef]);
    }

    #[test]
    fn only_sends_the_key_over_https_or_to_this_machine() {
        assert_eq!(check_base_url("https://personal.connectapi.garmin.com/").unwrap(), DEFAULT_BASE_URL);
        assert!(check_base_url("http://127.0.0.1:8765").is_ok());
        assert!(check_base_url("http://localhost:8765/").is_ok());
        assert!(check_base_url("http://personal.connectapi.garmin.com").is_err());
        assert!(check_base_url("http://127.0.0.1.evil.example").is_err());
        assert!(check_base_url("http://localhost.evil.example:80").is_err());
        assert!(check_base_url("ftp://x").is_err());
    }

    /// A scripted server: answers each request with the next canned
    /// response and reports the request head it saw.
    fn scripted_server(responses: Vec<&'static str>) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else { return };
                let mut request = Vec::new();
                let mut buffer = [0u8; 2048];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buffer[..n]),
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&request).into_owned());
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (base, rx)
    }

    fn response(status: &str, extra_headers: &str, body: &str) -> &'static str {
        Box::leak(
            format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        )
    }

    fn api(base: String) -> Api {
        let mut api = Api::new(base, "test-key-123".into());
        api.wait_scale = 0.001;
        api
    }

    const TOKEN: &str = "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJ1IiwiZXhwIjo0MTAyNDQ0ODAwfQ.c2ln"; // exp in 2100

    #[test]
    fn exchanges_the_key_then_reuses_the_token() {
        let (base, requests) = scripted_server(vec![
            response("200 OK", "", TOKEN),
            response("200 OK", "Content-Type: application/json\r\n", r#"{"data":[1]}"#),
            response("200 OK", "", r#"[]"#),
        ]);
        let mut api = api(base);
        let first = api.get("/usersummary-service/v2/dailysummaries", &[("startDate", "2026-12-01".into()), ("endDate", "2026-12-16".into())]).unwrap();
        assert_eq!(first["data"][0], 1);
        assert_eq!(api.get("/x", &[]).unwrap(), serde_json::json!([]));
        assert_eq!(api.requests, 3);

        let token_request = requests.recv().unwrap();
        assert!(token_request.starts_with(&format!("POST {TOKEN_PATH} HTTP/1.1")));
        assert!(token_request.to_lowercase().contains("authorization: apikey test-key-123"));
        let data_request = requests.recv().unwrap();
        assert!(data_request.starts_with("GET /usersummary-service/v2/dailysummaries?startDate=2026-12-01&endDate=2026-12-16 HTTP/1.1"));
        assert!(data_request.to_lowercase().contains(&format!("authorization: bearer {}", TOKEN.to_lowercase())));
        // The key itself is never sent with data requests.
        assert!(!data_request.contains("test-key-123"));
        assert!(requests.recv().unwrap().starts_with("GET /x HTTP/1.1"));
    }

    #[test]
    fn downloads_come_back_as_they_were_sent() {
        let (base, requests) = scripted_server(vec![
            response("200 OK", "", TOKEN),
            response("200 OK", "Content-Type: application/zip\r\n", "PK\u{3}\u{4}not json at all"),
            response("404 Not Found", "", r#"{"message":"none"}"#),
        ]);
        let mut api = api(base);
        let file = api.download("/download-service/files/activity/42").unwrap();
        assert_eq!(file.as_deref(), Some(&b"PK\x03\x04not json at all"[..]));
        assert_eq!(api.download("/download-service/files/activity/43").unwrap(), None);
        let _token = requests.recv().unwrap();
        let request = requests.recv().unwrap();
        assert!(request.starts_with("GET /download-service/files/activity/42 HTTP/1.1"));
        assert!(!request.contains("test-key-123"));
    }

    #[test]
    fn treats_no_content_and_not_found_as_no_data() {
        let (base, _requests) = scripted_server(vec![
            response("200 OK", "", TOKEN),
            response("204 No Content", "", ""),
            response("404 Not Found", "", r#"{"message":"none"}"#),
            response("200 OK", "", ""),
        ]);
        let mut api = api(base);
        assert_eq!(api.get("/a", &[]).unwrap(), Value::Null);
        assert_eq!(api.get("/b", &[]).unwrap(), Value::Null);
        assert_eq!(api.get("/c", &[]).unwrap(), Value::Null);
    }

    #[test]
    fn waits_and_retries_when_rate_limited_or_the_server_errs() {
        let (base, _requests) = scripted_server(vec![
            response("200 OK", "", TOKEN),
            response("429 Too Many Requests", "Retry-After: 2\r\n", ""),
            response("503 Service Unavailable", "", "busy"),
            response("200 OK", "", r#"{"ok":true}"#),
        ]);
        let mut api = api(base);
        assert_eq!(api.get("/a", &[]).unwrap()["ok"], true);
        assert_eq!(api.requests, 4);
    }

    #[test]
    fn gives_up_after_repeated_rate_limits() {
        let limited = response("429 Too Many Requests", "", "");
        let (base, _requests) = scripted_server(vec![response("200 OK", "", TOKEN), limited, limited, limited]);
        let error = api(base).get("/a", &[]).unwrap_err();
        assert_eq!(error, ApiError::RateLimited);
        assert!(error.is_fatal());
    }

    #[test]
    fn refreshes_the_token_once_on_401_then_reports_a_rejected_key() {
        let (base, requests) = scripted_server(vec![
            response("200 OK", "", TOKEN),
            response("401 Unauthorized", "", ""),
            response("200 OK", "", TOKEN),
            response("200 OK", "", "[7]"),
        ]);
        let mut api = api(base);
        assert_eq!(api.get("/a", &[]).unwrap()[0], 7);
        let kinds: Vec<String> = requests.try_iter().map(|r| r[..4].to_string()).collect();
        assert_eq!(kinds, ["POST", "GET ", "POST", "GET "]);

        let (base, _requests) = scripted_server(vec![response("401 Unauthorized", "", "")]);
        let error = api_with(base).get("/a", &[]).unwrap_err();
        assert!(matches!(error, ApiError::KeyRejected(_)));
        assert!(error.to_string().contains("create a new one"));
    }

    fn api_with(base: String) -> Api {
        api(base)
    }

    #[test]
    fn reports_other_failures_without_retrying_forever() {
        let (base, _requests) = scripted_server(vec![
            response("200 OK", "", TOKEN),
            response("403 Forbidden", "", r#"{"error":"not allowed"}"#),
        ]);
        let error = api(base).get("/a", &[]).unwrap_err();
        assert_eq!(error, ApiError::Http { status: 403, body: r#"{"error":"not allowed"}"#.into() });
        assert!(!error.is_fatal());

        let (base, _requests) = scripted_server(vec![response("200 OK", "", TOKEN), response("200 OK", "", "<html>")]);
        assert!(matches!(api(base).get("/a", &[]).unwrap_err(), ApiError::BadResponse(_)));

        // Nothing listening: a network error, which stops a sync.
        let dead = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let error = api(format!("http://{dead}")).get("/a", &[]).unwrap_err();
        assert!(matches!(error, ApiError::Network(_)) && error.is_fatal());
    }
}
