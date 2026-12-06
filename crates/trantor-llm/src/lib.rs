//! Optional OpenAI-compatible chat adapter for Trantor (opt-in,
//! consent-bound; `SPEC.md` §11, ADR-0008).
//!
//! The app does all retrieval itself and hands this crate only bounded
//! text (or a small picture) per request. Nothing here walks the disk,
//! touches the index or runs anything the model says: model output is
//! untrusted text. Ordinary search never depends on this crate.
//!
//! - [`Endpoint`] / [`Client`]: Chat Completions over HTTPS (or plain HTTP
//!   for a local server), with timeouts and plain-language errors.
//! - [`prompt`]: the summary and question-answering prompts, plus
//!   citation checking for answers.
//! - [`secret`]: where the API key is kept (Windows Credential Manager).

pub mod prompt;
pub mod secret;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;
use trantor_domain::ports::CrateStatus;

/// Implementation status reported by `trantor doctor`.
pub const STATUS: CrateStatus = CrateStatus {
    name: env!("CARGO_PKG_NAME"),
    phase: 7,
    implemented: true,
};

/// Where the configured service runs, shown next to every AI feature so
/// the user always knows who can see the text that is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointKind {
    /// This computer (localhost).
    Local,
    /// A private network address (on-prem server, LAN).
    OnPrem,
    /// Anything else: an internet service.
    External,
}

impl EndpointKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Local => "on this computer",
            Self::OnPrem => "on your private network",
            Self::External => "an internet service",
        }
    }
}

/// The user's endpoint settings (the key is kept separately, see [`secret`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    /// Base URL, e.g. `https://api.openai.com/v1` or
    /// `http://localhost:11434/v1`.
    pub base_url: String,
    pub model: String,
}

impl Endpoint {
    /// Trimmed copy with the URL normalised: no trailing slash and no
    /// `/chat/completions` suffix (people paste the full URL).
    #[must_use]
    pub fn normalized(&self) -> Self {
        let mut url = self.base_url.trim().trim_end_matches('/').to_owned();
        for suffix in ["/chat/completions", "/completions"] {
            if let Some(s) = url.strip_suffix(suffix) {
                url = s.to_owned();
            }
        }
        Self {
            base_url: url,
            model: self.model.trim().to_owned(),
        }
    }

    /// Check the settings before any network use.
    pub fn validate(&self) -> Result<(), LlmError> {
        let n = self.normalized();
        if n.base_url.is_empty() {
            return Err(LlmError::config("Enter the service URL"));
        }
        if n.model.is_empty() {
            return Err(LlmError::config("Enter the model name"));
        }
        let lower = n.base_url.to_ascii_lowercase();
        if lower.starts_with("https://") {
            return Ok(());
        }
        if lower.starts_with("http://") {
            // Plain HTTP only where nobody else is on the wire.
            if self.kind() == EndpointKind::External {
                return Err(LlmError::config(
                    "Internet services must use https:// (plain http:// is only allowed for \
                     this computer or a private network)",
                ));
            }
            return Ok(());
        }
        Err(LlmError::config(
            "The URL must start with https:// (or http:// for a local server)",
        ))
    }

    /// Host name (or address) of the service, for display.
    #[must_use]
    pub fn host(&self) -> String {
        let url = self.base_url.trim();
        let rest = url.split_once("://").map_or(url, |(_, r)| r);
        let host_port = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        let host_port = host_port.rsplit_once('@').map_or(host_port, |(_, h)| h);
        if let Some(v6) = host_port.strip_prefix('[') {
            return v6.split(']').next().unwrap_or(v6).to_ascii_lowercase();
        }
        host_port
            .split(':')
            .next()
            .unwrap_or(host_port)
            .to_ascii_lowercase()
    }

    #[must_use]
    pub fn kind(&self) -> EndpointKind {
        classify_host(&self.host())
    }
}

/// Local, private-network or internet, from the host name alone.
#[must_use]
pub fn classify_host(host: &str) -> EndpointKind {
    use std::net::IpAddr;
    let h = host.trim().to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") {
        return EndpointKind::Local;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        if ip.is_loopback() {
            return EndpointKind::Local;
        }
        let private = match ip {
            IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                let s = v6.segments()[0];
                (s & 0xfe00) == 0xfc00 || (s & 0xffc0) == 0xfe80
            }
        };
        return if private {
            EndpointKind::OnPrem
        } else {
            EndpointKind::External
        };
    }
    if !h.contains('.') || h.ends_with(".local") || h.ends_with(".lan") || h.ends_with(".internal")
    {
        return EndpointKind::OnPrem;
    }
    EndpointKind::External
}

/// Why a request failed. [`LlmErrorKind::Rejected`] is about this one
/// request (bad input for this model); the others are about the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmErrorKind {
    Config,
    /// 401/403: key missing or refused.
    Auth,
    /// 404: wrong URL or unknown model.
    NotFound,
    /// Network problem, DNS, TLS, timeout.
    Unreachable,
    /// 429: too many requests or out of quota.
    RateLimited,
    /// 5xx.
    Server,
    /// 400/413/422: the service would not accept this particular input.
    Rejected,
    /// The reply was not a chat completion.
    BadReply,
}

/// A failed request, with a message fit for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmError {
    pub kind: LlmErrorKind,
    pub message: String,
}

impl LlmError {
    fn new(kind: LlmErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    fn config(message: impl Into<String>) -> Self {
        Self::new(LlmErrorKind::Config, message)
    }

    /// True when the failure is about the service (retry later), not the
    /// input that was sent.
    #[must_use]
    pub const fn is_service_problem(&self) -> bool {
        !matches!(self.kind, LlmErrorKind::Rejected | LlmErrorKind::BadReply)
    }
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LlmError {}

impl From<LlmError> for trantor_domain::TrantorError {
    fn from(e: LlmError) -> Self {
        use trantor_domain::ErrorKind as K;
        let kind = match e.kind {
            LlmErrorKind::Config => K::Config,
            LlmErrorKind::Rejected => K::InvalidInput,
            LlmErrorKind::RateLimited => K::LimitExceeded,
            _ => K::External,
        };
        Self::new(kind, e.message)
    }
}

/// One part of a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Text(String),
    /// A JPEG picture, sent inline as a data URL.
    Jpeg(Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    System,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<Part>,
}

impl Message {
    #[must_use]
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            parts: vec![Part::Text(text.into())],
        }
    }

    #[must_use]
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            parts: vec![Part::Text(text.into())],
        }
    }

    fn to_json(&self) -> Value {
        let role = match self.role {
            Role::System => "system",
            Role::User => "user",
        };
        // Plain string content is the most widely supported form; parts
        // are used only when a picture is attached.
        if let [Part::Text(t)] = self.parts.as_slice() {
            return json!({ "role": role, "content": t });
        }
        let parts: Vec<Value> = self
            .parts
            .iter()
            .map(|p| match p {
                Part::Text(t) => json!({ "type": "text", "text": t }),
                Part::Jpeg(bytes) => json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:image/jpeg;base64,{}", base64(bytes)) }
                }),
            })
            .collect();
        json!({ "role": role, "content": parts })
    }
}

/// Chat Completions client for one endpoint.
pub struct Client {
    endpoint: Endpoint,
    key: Option<String>,
    agent: ureq::Agent,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the key.
        f.debug_struct("Client")
            .field("endpoint", &self.endpoint)
            .field("has_key", &self.key.is_some())
            .finish_non_exhaustive()
    }
}

/// Seconds to wait for a reply. Generous: local models can be slow.
const TIMEOUT: Duration = Duration::from_secs(180);

impl Client {
    pub fn new(endpoint: &Endpoint, key: Option<&str>) -> Result<Self, LlmError> {
        endpoint.validate()?;
        let agent = ureq::Agent::config_builder()
            .user_agent(concat!("trantor/", env!("CARGO_PKG_VERSION")))
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(TIMEOUT))
            .build()
            .new_agent();
        Ok(Self {
            endpoint: endpoint.normalized(),
            key: key
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(str::to_owned),
            agent,
        })
    }

    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Send a chat and return the reply text.
    pub fn chat(&self, messages: &[Message], max_tokens: u32) -> Result<String, LlmError> {
        let body = json!({
            "model": self.endpoint.model,
            "messages": messages.iter().map(Message::to_json).collect::<Vec<_>>(),
            "max_tokens": max_tokens,
            "temperature": 0.2,
            "stream": false,
        });
        let url = format!("{}/chat/completions", self.endpoint.base_url);
        let host = self.endpoint.host();
        let mut req = self.agent.post(&url).content_type("application/json");
        if let Some(k) = &self.key {
            req = req.header("Authorization", format!("Bearer {k}"));
        }
        let mut resp = req.send(body.to_string()).map_err(|e| {
            LlmError::new(
                LlmErrorKind::Unreachable,
                format!("Could not reach {host}: {}", short_net_error(&e)),
            )
        })?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(status_error(status, &text, &host, &self.endpoint.model));
        }
        parse_reply(&text)
    }

    /// Connection test: a tiny chat that proves the URL, key and model all
    /// work. Sends no file content. Returns the model's reply.
    pub fn test(&self) -> Result<String, LlmError> {
        let reply = self.chat(
            &[
                Message::system("You are a connectivity check. Answer with one word."),
                Message::user("Reply with the word OK."),
            ],
            16,
        )?;
        Ok(reply.trim().chars().take(80).collect())
    }
}

fn short_net_error(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Timeout(_) => "it did not answer in time".into(),
        ureq::Error::HostNotFound => "that server name was not found".into(),
        ureq::Error::ConnectionFailed => "the connection was refused".into(),
        ureq::Error::Io(io) => io.to_string(),
        other => other.to_string(),
    }
}

/// Map an HTTP error status to a plain-language error. The provider's own
/// message is included (shortened) because it is usually the most useful
/// hint; it never contains our key.
fn status_error(status: u16, body: &str, host: &str, model: &str) -> LlmError {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.get("error"))
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let detail: String = detail.chars().take(200).collect();
    let with = |s: String| {
        if detail.is_empty() {
            s
        } else {
            format!("{s} ({detail})")
        }
    };
    match status {
        401 | 403 => LlmError::new(
            LlmErrorKind::Auth,
            with(format!("{host} refused the API key")),
        ),
        404 => LlmError::new(
            LlmErrorKind::NotFound,
            with(format!(
                "{host} has no chat service at that URL or no model named \"{model}\". \
                 The URL usually ends in /v1"
            )),
        ),
        429 => LlmError::new(
            LlmErrorKind::RateLimited,
            with(format!(
                "{host} says too many requests or the quota is used up"
            )),
        ),
        400 | 413 | 415 | 422 => LlmError::new(
            LlmErrorKind::Rejected,
            with(format!("{host} did not accept this request")),
        ),
        s if s >= 500 => LlmError::new(
            LlmErrorKind::Server,
            with(format!("{host} had a problem (error {s})")),
        ),
        s => LlmError::new(
            LlmErrorKind::BadReply,
            with(format!("{host} answered with HTTP {s}")),
        ),
    }
}

fn parse_reply(body: &str) -> Result<String, LlmError> {
    let bad = || {
        LlmError::new(
            LlmErrorKind::BadReply,
            "The service answered, but not like an OpenAI-compatible chat service",
        )
    };
    let v: Value = serde_json::from_str(body).map_err(|_| bad())?;
    let content = v.pointer("/choices/0/message/content").ok_or_else(bad)?;
    let text = match content {
        Value::String(s) => s.clone(),
        // Some servers return content parts.
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        Value::Null => String::new(),
        _ => return Err(bad()),
    };
    Ok(strip_thinking(&text).trim().to_owned())
}

/// Remove a leading `<think>…</think>` block that reasoning models emit.
fn strip_thinking(text: &str) -> &str {
    let t = text.trim_start();
    if t.starts_with("<think>")
        && let Some(end) = t.find("</think>")
    {
        return &t[end + "</think>".len()..];
    }
    text
}

/// Standard base64 (for inline pictures).
#[must_use]
pub fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(url: &str) -> Endpoint {
        Endpoint {
            base_url: url.into(),
            model: "m".into(),
        }
    }

    #[test]
    fn classifies_hosts() {
        assert_eq!(ep("http://localhost:11434/v1").kind(), EndpointKind::Local);
        assert_eq!(ep("http://127.0.0.1:8000/v1").kind(), EndpointKind::Local);
        assert_eq!(ep("http://[::1]:8000/v1").kind(), EndpointKind::Local);
        assert_eq!(ep("http://192.168.1.20/v1").kind(), EndpointKind::OnPrem);
        assert_eq!(ep("http://10.0.0.5:8000").kind(), EndpointKind::OnPrem);
        assert_eq!(ep("https://gpu-box/v1").kind(), EndpointKind::OnPrem);
        assert_eq!(
            ep("https://api.openai.com/v1").kind(),
            EndpointKind::External
        );
        assert_eq!(ep("https://8.8.8.8/v1").kind(), EndpointKind::External);
        assert_eq!(
            ep("https://user@API.Example.com:443/v1").host(),
            "api.example.com"
        );
    }

    #[test]
    fn normalizes_and_validates_urls() {
        let n = ep(" https://api.example.com/v1/chat/completions/ ").normalized();
        assert_eq!(n.base_url, "https://api.example.com/v1");
        assert!(ep("http://api.example.com/v1").validate().is_err());
        assert!(ep("http://localhost:1234/v1").validate().is_ok());
        assert!(ep("ftp://x").validate().is_err());
        assert!(
            Endpoint {
                base_url: "https://x.example/v1".into(),
                model: " ".into()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn parses_replies_and_errors() {
        let ok =
            r#"{"choices":[{"message":{"role":"assistant","content":"<think>x</think> Hi"}}]}"#;
        assert_eq!(parse_reply(ok).expect("reply"), "Hi");
        assert_eq!(
            parse_reply("<html>").expect_err("bad").kind,
            LlmErrorKind::BadReply
        );
        let e = status_error(401, r#"{"error":{"message":"bad key"}}"#, "h", "m");
        assert_eq!(e.kind, LlmErrorKind::Auth);
        assert!(e.message.contains("bad key"));
        assert!(!status_error(400, "", "h", "m").is_service_problem());
        assert!(status_error(503, "", "h", "m").is_service_problem());
    }

    #[test]
    fn debug_never_shows_the_key() {
        let c = Client::new(&ep("https://api.example.com/v1"), Some("sk-secret")).expect("client");
        assert!(!format!("{c:?}").contains("sk-secret"));
    }
}
