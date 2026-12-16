//! Minimal HTTP client for the LiteLLM gateway. Only metadata endpoints are
//! called; nothing here can trigger model inference.
//!
//! The request mirrors what Claude Code sends when `ANTHROPIC_AUTH_TOKEN` is
//! set: `Authorization: Bearer <key>` plus `anthropic-version`. Redirects are
//! never followed (Claude Code treats them as failures too, and following one
//! could leak the credential to another host). TLS certificates are verified
//! against the operating system trust store.

use std::time::Duration;

use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::error::{Error, Result};
use crate::secret::{Secret, redact};

pub const ANTHROPIC_VERSION: &str = "2023-06-01";
/// Same query Claude Code uses for model discovery.
pub const MODELS_PATH: &str = "/v1/models?limit=1000";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub display_name: Option<String>,
    pub description: Option<String>,
}

impl Model {
    /// Claude Code's `/model` picker only keeps gateway models whose id
    /// contains `claude` or `anthropic` (case-insensitive).
    pub fn shown_in_claude_picker(&self) -> bool {
        let id = self.id.to_ascii_lowercase();
        id.contains("claude") || id.contains("anthropic")
    }
}

/// Result of a raw request. `body` is already redacted.
#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub body: String,
    pub location: Option<String>,
}

pub struct Client {
    agent: Agent,
    base_url: String,
    key: Secret,
}

impl Client {
    pub fn new(base_url: &str, key: Secret, timeout: Duration) -> Self {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::NativeTls)
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let agent: Agent = Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(timeout))
            .user_agent(concat!("claude-litellm/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Client {
            agent,
            base_url: base_url.trim_end_matches('/').to_string(),
            key,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn finish(
        &self,
        result: std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<Reply> {
        let mut resp = result.map_err(|e| self.transport_error(e))?;
        let status = resp.status().as_u16();
        let location = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(|v| redact(v, Some(&self.key)));
        let body = resp
            .body_mut()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_to_string()
            .unwrap_or_default();
        Ok(Reply {
            status,
            body: redact(&body, Some(&self.key)),
            location,
        })
    }

    fn transport_error(&self, e: ureq::Error) -> Error {
        let text = redact(&e.to_string(), Some(&self.key));
        let hint = match &e {
            ureq::Error::Timeout(_) => " (timed out; check VPN/proxy)",
            ureq::Error::HostNotFound => " (DNS lookup failed; check the URL and VPN)",
            ureq::Error::ConnectionFailed => {
                " (connection refused or unreachable; check VPN/firewall)"
            }
            ureq::Error::Tls(_) | ureq::Error::NativeTls(_) => {
                " (TLS certificate verification failed; a corporate CA must be trusted in the macOS Keychain)"
            }
            _ => "",
        };
        Error::msg(format!("request to {} failed: {text}{hint}", self.base_url))
    }

    pub fn get(&self, path: &str) -> Result<Reply> {
        let req = self
            .agent
            .get(&self.url(path))
            .header("authorization", &format!("Bearer {}", self.key.expose()))
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("accept", "application/json");
        self.finish(req.call())
    }

    /// POST an intentionally invalid (empty) JSON body. Used by `doctor` to
    /// confirm that an endpoint exists without performing inference.
    pub fn probe_post(&self, path: &str) -> Result<Reply> {
        let req = self
            .agent
            .post(&self.url(path))
            .header("authorization", &format!("Bearer {}", self.key.expose()))
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("content-type", "application/json");
        self.finish(req.send("{}"))
    }

    pub fn list_models(&self) -> Result<Vec<Model>> {
        let reply = self.get(MODELS_PATH)?;
        if reply.status != 200 {
            return Err(Error::msg(describe_status(&reply, "/v1/models")));
        }
        parse_models(&reply.body)
    }
}

/// Human explanation of a non-success reply.
pub fn describe_status(reply: &Reply, endpoint: &str) -> String {
    let detail = short_body(&reply.body);
    let why = match reply.status {
        300..=399 => format!(
            "redirected{}; use the final gateway URL as the base URL (redirects are not followed)",
            reply
                .location
                .as_deref()
                .map(|l| format!(" to {l}"))
                .unwrap_or_default()
        ),
        401 => "authentication failed; the API key was rejected (try `claude-litellm rotate-key`)"
            .into(),
        403 => "access denied; the key is valid but not allowed to use this endpoint".into(),
        404 => format!("{endpoint} not found; check the base URL path"),
        429 => "rate limited by the gateway".into(),
        500..=599 => "gateway server error".into(),
        _ => "unexpected response".into(),
    };
    if detail.is_empty() {
        format!("HTTP {} from {endpoint}: {why}", reply.status)
    } else {
        format!(
            "HTTP {} from {endpoint}: {why}. Response: {detail}",
            reply.status
        )
    }
}

fn short_body(body: &str) -> String {
    let one_line: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() > 300 {
        format!("{}…", one_line.chars().take(300).collect::<String>())
    } else {
        one_line
    }
}

/// Parse an OpenAI/Anthropic style `{"data": [{"id": ...}, ...]}` list.
pub fn parse_models(body: &str) -> Result<Vec<Model>> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|_| Error::msg("the gateway's /v1/models response is not valid JSON"))?;
    let data = value
        .get("data")
        .and_then(|d| d.as_array())
        .ok_or_else(|| Error::msg("the gateway's /v1/models response has no \"data\" array"))?;
    let text = |m: &serde_json::Value, k: &str| {
        m.get(k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    let mut models: Vec<Model> = data
        .iter()
        .filter_map(|m| {
            Some(Model {
                id: text(m, "id")?,
                display_name: text(m, "display_name"),
                description: text(m, "description"),
            })
        })
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_litellm_model_list() {
        let body = r#"{"object":"list","data":[
            {"id":"gpt-4o","object":"model","owned_by":"openai"},
            {"id":"anthropic/claude-sonnet-4-6","object":"model"},
            {"id":"claude-opus-4-8","display_name":"Claude Opus 4.8","description":" Big "},
            {"id":"claude-opus-4-8"},
            {"object":"model"},
            {"id":""}
        ]}"#;
        let models = parse_models(body).unwrap();
        let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            ["anthropic/claude-sonnet-4-6", "claude-opus-4-8", "gpt-4o"]
        );
        assert_eq!(models[1].display_name.as_deref(), Some("Claude Opus 4.8"));
        assert_eq!(models[1].description.as_deref(), Some("Big"));
    }

    #[test]
    fn picker_filter_matches_claude_code() {
        let m = |id: &str| Model {
            id: id.into(),
            display_name: None,
            description: None,
        };
        assert!(m("claude-sonnet-4-6").shown_in_claude_picker());
        assert!(m("bedrock/anthropic.claude-x").shown_in_claude_picker());
        assert!(m("vertex_ai/CLAUDE-opus").shown_in_claude_picker());
        assert!(m("Anthropic-Custom").shown_in_claude_picker());
        assert!(!m("gpt-4o").shown_in_claude_picker());
    }

    #[test]
    fn rejects_malformed_model_lists() {
        assert!(parse_models("<html>login</html>").is_err());
        assert!(parse_models(r#"{"models": []}"#).is_err());
        assert!(parse_models(r#"{"data": []}"#).unwrap().is_empty());
    }

    #[test]
    fn status_descriptions() {
        let r = |status, body: &str| Reply {
            status,
            body: body.into(),
            location: None,
        };
        assert!(describe_status(&r(401, ""), "/v1/models").contains("authentication failed"));
        assert!(describe_status(&r(404, ""), "/v1/models").contains("not found"));
        let long = "x".repeat(1000);
        assert!(describe_status(&r(500, &long), "/v1/models").len() < 600);
        let redirect = Reply {
            status: 307,
            body: String::new(),
            location: Some("https://other.example.com/v1/models".into()),
        };
        assert!(describe_status(&redirect, "/v1/models").contains("other.example.com"));
    }
}
