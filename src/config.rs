//! Non-secret configuration: the gateway base URL, stored as JSON outside the
//! repository (default `~/.config/claude-litellm/config.json`). The API key is
//! never written here; it lives in the OS credential store.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

pub const CONFIG_ENV: &str = "CLAUDE_LITELLM_CONFIG";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Normalised gateway base URL, e.g. `https://llm-gateway.example.com`.
    pub base_url: String,
}

/// Config file location: `$CLAUDE_LITELLM_CONFIG`, else
/// `$XDG_CONFIG_HOME/claude-litellm/config.json`, else
/// `~/.config/claude-litellm/config.json`.
pub fn default_path() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os(CONFIG_ENV).filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|p| !p.is_empty()) {
        Some(xdg) => PathBuf::from(xdg),
        None => home_dir()?.join(".config"),
    };
    Ok(base.join("claude-litellm").join("config.json"))
}

pub fn home_dir() -> Result<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            Error::msg(format!(
                "cannot determine home directory (${var} is not set)"
            ))
        })
}

impl Config {
    pub fn new(base_url: &str) -> Result<Self> {
        Ok(Config {
            base_url: normalize_base_url(base_url)?,
        })
    }

    /// Load and validate. A missing file yields `Error::NotConfigured`.
    pub fn load(path: &Path) -> Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::NotConfigured(path.to_path_buf()));
            }
            Err(e) => return Err(Error::msg(format!("cannot read {}: {e}", path.display()))),
        };
        Self::parse(&text)
            .map_err(|e| Error::msg(format!("invalid config {}: {e}", path.display())))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|e| Error::msg(format!("not valid JSON ({e})")))?;
        let obj = value
            .as_object()
            .ok_or_else(|| Error::msg("expected a JSON object"))?;
        for forbidden in ["api_key", "apiKey", "key", "token", "auth_token"] {
            if obj.contains_key(forbidden) {
                return Err(Error::msg(format!(
                    "field \"{forbidden}\" is not allowed; the API key belongs in the Keychain"
                )));
            }
        }
        let base_url = obj
            .get("base_url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::msg("missing string field \"base_url\""))?;
        Config::new(base_url)
    }

    pub fn to_json(&self) -> String {
        let mut s = serde_json::to_string_pretty(&serde_json::json!({ "base_url": self.base_url }))
            .expect("serialising a string map cannot fail");
        s.push('\n');
        s
    }

    /// Write atomically with owner-only permissions (0600; directory 0700).
    pub fn save(&self, path: &Path) -> Result<()> {
        let io_err =
            |e: std::io::Error| Error::msg(format!("cannot write {}: {e}", path.display()));
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            create_private_dir(dir).map_err(io_err)?;
        }
        let tmp = path.with_extension("json.tmp");
        {
            let mut file = open_private(&tmp).map_err(io_err)?;
            file.write_all(self.to_json().as_bytes()).map_err(io_err)?;
            file.sync_all().map_err(io_err)?;
        }
        fs::rename(&tmp, path).map_err(io_err)
    }
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)
}

#[cfg(unix)]
fn open_private(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

#[cfg(not(unix))]
fn open_private(path: &Path) -> std::io::Result<fs::File> {
    fs::File::create(path)
}

/// Validate and normalise a gateway base URL.
///
/// * `https://` is required; plain `http://` is only accepted for loopback
///   hosts (a LiteLLM proxy running on this machine).
/// * No embedded credentials, query string or fragment.
/// * Trailing slashes and a trailing `/v1` are removed, because Claude Code
///   appends `/v1/messages` itself.
pub fn normalize_base_url(input: &str) -> Result<String> {
    let invalid = |why: &str| Error::msg(format!("invalid gateway URL: {why}"));
    let url = input.trim();
    if url.is_empty() {
        return Err(invalid("it is empty"));
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid("it contains whitespace or control characters"));
    }

    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| invalid("expected https://host[:port][/path]"))?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err(invalid("only https:// URLs are supported"));
    }
    if rest.contains(['?', '#']) {
        return Err(invalid("query strings and fragments are not allowed"));
    }

    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if authority.contains('@') {
        return Err(invalid(
            "credentials must not be embedded in the URL; the API key is stored in the Keychain",
        ));
    }

    let (host, port) =
        split_host_port(authority).ok_or_else(|| invalid("malformed host or port"))?;
    if !valid_host(host) {
        return Err(invalid("malformed host name"));
    }
    if let Some(port) = port
        && (port.is_empty() || port.parse::<u16>().map_or(true, |p| p == 0))
    {
        return Err(invalid("port must be a number between 1 and 65535"));
    }
    if scheme == "http" && !is_loopback(host) {
        return Err(invalid(
            "plain http:// is only allowed for localhost; use https:// for remote gateways",
        ));
    }

    let mut path = path.trim_end_matches('/');
    if path.len() >= 3 && path[path.len() - 3..].eq_ignore_ascii_case("/v1") {
        path = path[..path.len() - 3].trim_end_matches('/');
    }

    let host = host.to_ascii_lowercase();
    Ok(match port {
        Some(p) => format!("{scheme}://{host}:{p}{path}"),
        None => format!("{scheme}://{host}{path}"),
    })
}

fn split_host_port(authority: &str) -> Option<(&str, Option<&str>)> {
    if let Some(after) = authority.strip_prefix('[') {
        let end = after.find(']')?;
        let host = &authority[..end + 2];
        return match &after[end + 1..] {
            "" => Some((host, None)),
            rest => Some((host, Some(rest.strip_prefix(':')?))),
        };
    }
    match authority.split_once(':') {
        Some((h, p)) => Some((h, Some(p))),
        None => Some((authority, None)),
    }
}

fn valid_host(host: &str) -> bool {
    if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return inner.parse::<std::net::Ipv6Addr>().is_ok();
    }
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn is_loopback(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || host == "[::1]"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises_valid_urls() {
        let cases = [
            ("https://gw.example.com", "https://gw.example.com"),
            ("https://gw.example.com/", "https://gw.example.com"),
            ("  https://GW.Example.com//  ", "https://gw.example.com"),
            ("https://gw.example.com/v1", "https://gw.example.com"),
            ("https://gw.example.com/v1/", "https://gw.example.com"),
            (
                "https://gw.example.com/litellm",
                "https://gw.example.com/litellm",
            ),
            (
                "https://gw.example.com/litellm/v1",
                "https://gw.example.com/litellm",
            ),
            (
                "HTTPS://gw.example.com:8443/api",
                "https://gw.example.com:8443/api",
            ),
            ("http://localhost:4000", "http://localhost:4000"),
            ("http://127.0.0.1:4000/v1", "http://127.0.0.1:4000"),
            ("http://[::1]:4000", "http://[::1]:4000"),
            ("https://[2001:db8::1]", "https://[2001:db8::1]"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                normalize_base_url(input).unwrap(),
                expected,
                "input: {input}"
            );
        }
    }

    #[test]
    fn rejects_invalid_urls() {
        let cases = [
            "",
            "   ",
            "gw.example.com",
            "ftp://gw.example.com",
            "http://gw.example.com",
            "https://user:pass@gw.example.com",
            "https://gw.example.com?key=x",
            "https://gw.example.com/#frag",
            "https://gw example.com",
            "https://",
            "https://:443",
            "https://gw.example.com:",
            "https://gw.example.com:0",
            "https://gw.example.com:99999",
            "https://gw.example.com:abc",
            "https://-bad-.example.com",
            "https://gw..example.com",
            "https://[not-ipv6]",
            "https://gw.example.com/\npath",
        ];
        for input in cases {
            assert!(
                normalize_base_url(input).is_err(),
                "should reject: {input:?}"
            );
        }
    }

    #[test]
    fn parses_and_round_trips() {
        let cfg = Config::parse(r#"{"base_url": "https://gw.example.com/v1/"}"#).unwrap();
        assert_eq!(cfg.base_url, "https://gw.example.com");
        assert_eq!(Config::parse(&cfg.to_json()).unwrap(), cfg);
    }

    #[test]
    fn rejects_bad_config_files() {
        assert!(Config::parse("not json").is_err());
        assert!(Config::parse("[]").is_err());
        assert!(Config::parse("{}").is_err());
        assert!(Config::parse(r#"{"base_url": 5}"#).is_err());
        assert!(Config::parse(r#"{"base_url": "http://gw.example.com"}"#).is_err());
        let err = Config::parse(r#"{"base_url": "https://gw.example.com", "api_key": "sk-x"}"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Keychain") && !err.contains("sk-x"));
    }

    #[test]
    fn missing_file_is_not_configured() {
        let path = std::env::temp_dir().join("claude-litellm-test-does-not-exist/config.json");
        assert!(matches!(Config::load(&path), Err(Error::NotConfigured(_))));
    }

    #[cfg(unix)]
    #[test]
    fn save_uses_private_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("claude-litellm-cfg-{}", std::process::id()));
        let path = dir.join("nested").join("config.json");
        let cfg = Config::new("https://gw.example.com").unwrap();
        cfg.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), cfg);
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        fs::remove_dir_all(&dir).unwrap();
    }
}
