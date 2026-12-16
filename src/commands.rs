//! Wrapper subcommands: setup, config, doctor, models, rotate-key.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::config::{self, Config};
use crate::credentials::{self, CredentialStore};
use crate::error::{Error, Result};
use crate::gateway::{self, Client, Reply};
use crate::launch;
use crate::secret::Secret;

const MODELS_TIMEOUT: Duration = Duration::from_secs(15);
const DOCTOR_TIMEOUT: Duration = Duration::from_secs(10);

/// Oldest Claude Code version whose gateway model discovery matches the
/// documented behaviour this wrapper relies on (substring `claude`/`anthropic`
/// filter, gateway-supplied descriptions, discovery with nonessential traffic
/// disabled).
pub const MIN_CLAUDE_VERSION: (u32, u32, u32) = (2, 1, 257);

// ---------------------------------------------------------------- prompts --

fn prompt_line(prompt: &str) -> Result<String> {
    eprint!("{prompt}");
    std::io::stderr().flush().ok();
    let mut line = String::new();
    let n = std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| Error::msg(format!("cannot read input: {e}")))?;
    if n == 0 {
        return Err(Error::msg("input closed"));
    }
    Ok(line.trim().to_string())
}

fn confirm(prompt: &str) -> Result<bool> {
    let answer = prompt_line(&format!("{prompt} [y/N]: "))?;
    Ok(matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes"))
}

fn require_terminal(command: &str) -> Result<()> {
    if std::io::stdin().is_terminal() {
        Ok(())
    } else {
        Err(Error::msg(format!(
            "`{command}` needs an interactive terminal"
        )))
    }
}

/// Read a key without echo from the terminal, or one line from stdin when
/// stdin is piped (e.g. `security find-generic-password ... -w | claude-litellm rotate-key`).
fn read_key() -> Result<Secret> {
    let raw = if std::io::stdin().is_terminal() {
        rpassword::prompt_password("LiteLLM API key (input hidden): ")
            .map_err(|e| Error::msg(format!("cannot read the API key: {e}")))?
    } else {
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|e| Error::msg(format!("cannot read the API key from stdin: {e}")))?;
        line
    };
    credentials::validate_key(&raw)
}

/// Check a key against the gateway. Returns `Ok(true)` when accepted,
/// `Ok(false)` when the gateway explicitly rejected it (401/403).
fn verify_key(base_url: &str, key: &Secret) -> Result<bool> {
    eprint!("Verifying the key against {base_url}/v1/models ... ");
    let reply = Client::new(base_url, key.clone(), DOCTOR_TIMEOUT).get(gateway::MODELS_PATH);
    match reply {
        Ok(r) if r.status == 200 => {
            eprintln!("ok");
            Ok(true)
        }
        Ok(r) if r.status == 401 || r.status == 403 => {
            eprintln!("rejected");
            eprintln!("  {}", gateway::describe_status(&r, "/v1/models"));
            Ok(false)
        }
        Ok(r) => {
            eprintln!("inconclusive");
            eprintln!("  {}", gateway::describe_status(&r, "/v1/models"));
            Ok(true)
        }
        Err(e) => {
            eprintln!("inconclusive");
            eprintln!("  {e}");
            Ok(true)
        }
    }
}

/// Verify, then store. A rejected key is only stored after confirmation.
fn verify_and_store(
    store: &dyn CredentialStore,
    base_url: Option<&str>,
    key: &Secret,
) -> Result<()> {
    if let Some(url) = base_url
        && !verify_key(url, key)?
        && !(std::io::stdin().is_terminal()
            && confirm("The gateway rejected this key. Store it anyway?")?)
    {
        return Err(Error::msg("API key not stored"));
    }
    store.set(key)?;
    eprintln!(
        "API key stored in the {} (service \"{}\", account \"{}\").",
        credentials::backend_name(),
        credentials::SERVICE,
        credentials::ACCOUNT
    );
    Ok(())
}

// ------------------------------------------------------------------ setup --

pub fn setup(config_path: &Path, store: &dyn CredentialStore) -> Result<()> {
    require_terminal("setup")?;
    eprintln!("claude-litellm setup");
    eprintln!("Config file: {}\n", config_path.display());

    let existing = match Config::load(config_path) {
        Ok(c) => Some(c),
        Err(Error::NotConfigured(_)) => None,
        Err(e) => {
            eprintln!("warning: ignoring existing config: {e}");
            None
        }
    };

    let config = loop {
        let prompt = match &existing {
            Some(c) => format!("Gateway base URL [{}]: ", c.base_url),
            None => "Gateway base URL (e.g. https://llm-gateway.example.com): ".to_string(),
        };
        let input = prompt_line(&prompt)?;
        if input.is_empty()
            && let Some(c) = &existing
        {
            break c.clone();
        }
        match Config::new(&input) {
            Ok(c) => break c,
            Err(e) => eprintln!("  {e}"),
        }
    };
    if existing.as_ref() != Some(&config) {
        config.save(config_path)?;
        eprintln!(
            "Saved gateway URL {} to {}",
            config.base_url,
            config_path.display()
        );
    } else {
        eprintln!("Keeping gateway URL {}", config.base_url);
    }

    match store.get()? {
        Some(current) => {
            if confirm("An API key is already stored. Replace it?")? {
                let key = read_key()?;
                verify_and_store(store, Some(&config.base_url), &key)?;
            } else {
                eprintln!("Keeping the stored API key.");
                verify_key(&config.base_url, &current)?;
            }
        }
        None => {
            let key = read_key()?;
            verify_and_store(store, Some(&config.base_url), &key)?;
        }
    }

    eprintln!("\nDone. Start Claude Code through the gateway with: claude-litellm");
    Ok(())
}

// ------------------------------------------------------------- rotate-key --

pub fn rotate_key(config_path: &Path, store: &dyn CredentialStore) -> Result<()> {
    let base_url = match Config::load(config_path) {
        Ok(c) => Some(c.base_url),
        Err(Error::NotConfigured(_)) => {
            eprintln!(
                "note: no gateway configured yet; the key will be stored without verification"
            );
            None
        }
        Err(e) => return Err(e),
    };
    let previous = store.get()?;
    let key = read_key()?;
    if previous.as_ref() == Some(&key) {
        return Err(Error::msg(
            "the new key is identical to the stored key; nothing changed",
        ));
    }
    verify_and_store(store, base_url.as_deref(), &key)?;
    if previous.is_some() {
        eprintln!("The previous key was replaced. Revoke it in LiteLLM if it is no longer needed.");
    }
    Ok(())
}

// ----------------------------------------------------------------- config --

pub fn show_config(config_path: &Path, store: &dyn CredentialStore) -> Result<()> {
    println!(
        "Config file:   {}{}",
        config_path.display(),
        file_mode_note(config_path)
    );
    match Config::load(config_path) {
        Ok(c) => println!("Gateway URL:   {}", c.base_url),
        Err(Error::NotConfigured(_)) => {
            println!("Gateway URL:   (not configured; run `claude-litellm setup`)")
        }
        Err(e) => println!("Gateway URL:   error: {e}"),
    }
    let key_state = match store.get() {
        Ok(Some(_)) => "stored".to_string(),
        Ok(None) => "not stored (run `claude-litellm setup`)".to_string(),
        Err(e) => format!("error: {e}"),
    };
    println!(
        "API key:       {key_state} [{} service \"{}\", account \"{}\"]",
        credentials::backend_name(),
        credentials::SERVICE,
        credentials::ACCOUNT
    );
    match launch::find_claude_from_env() {
        Ok(p) => println!("Claude Code:   {}", p.display()),
        Err(e) => println!("Claude Code:   error: {e}"),
    }
    println!("Default model: none (choose with /model or --model)");
    println!();
    println!("Claude Code is started with:");
    println!("  ANTHROPIC_BASE_URL=<gateway URL>");
    println!("  ANTHROPIC_AUTH_TOKEN=<API key from the Keychain>");
    println!("  CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1");
    println!("  unset: {}", launch::REMOVED_VARS.join(", "));
    Ok(())
}

#[cfg(unix)]
fn file_mode_note(path: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(m) => format!(" (mode {:o})", m.permissions().mode() & 0o777),
        Err(_) => String::new(),
    }
}

#[cfg(not(unix))]
fn file_mode_note(_path: &Path) -> String {
    String::new()
}

// ----------------------------------------------------------------- models --

pub fn models(config_path: &Path, store: &dyn CredentialStore) -> Result<()> {
    let config = Config::load(config_path)?;
    let key = store.get()?.ok_or(Error::MissingCredential)?;
    let models = Client::new(&config.base_url, key, MODELS_TIMEOUT).list_models()?;
    print!("{}", format_models(&models));
    Ok(())
}

pub fn format_models(models: &[gateway::Model]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if models.is_empty() {
        out.push_str("The gateway returned no models for this key.\n");
        return out;
    }
    // Only show a name column when the gateway supplies names that differ
    // from the ids (LiteLLM often repeats the id).
    let name_of = |m: &gateway::Model| {
        m.display_name
            .as_deref()
            .filter(|n| *n != m.id)
            .unwrap_or("")
            .to_string()
    };
    let has_names = models.iter().any(|m| !name_of(m).is_empty());
    let width = models.iter().map(|m| m.id.len()).max().unwrap_or(0).max(8);
    let header = if has_names {
        format!("   {:width$}  NAME", "MODEL ID")
    } else {
        "   MODEL ID".to_string()
    };
    let _ = writeln!(out, "{header}");
    for m in models {
        let mark = if m.shown_in_claude_picker() { '*' } else { ' ' };
        let line = format!(" {mark} {:width$}  {}", m.id, name_of(m));
        let _ = writeln!(out, "{}", line.trim_end());
    }
    let visible = models.iter().filter(|m| m.shown_in_claude_picker()).count();
    let _ = writeln!(
        out,
        "\n{} model(s); {visible} marked * appear in Claude Code's /model picker \
         (ids containing \"claude\" or \"anthropic\").\n\
         Any id can be used with: claude-litellm --model <MODEL ID>",
        models.len()
    );
    out
}

// ----------------------------------------------------------------- doctor --

struct Report {
    failures: usize,
    warnings: usize,
}

impl Report {
    fn ok(&self, what: &str, detail: impl AsRef<str>) {
        println!("[ ok ] {what}: {}", detail.as_ref());
    }
    fn warn(&mut self, what: &str, detail: impl AsRef<str>) {
        self.warnings += 1;
        println!("[warn] {what}: {}", detail.as_ref());
    }
    fn fail(&mut self, what: &str, detail: impl AsRef<str>) {
        self.failures += 1;
        println!("[FAIL] {what}: {}", detail.as_ref());
    }
}

pub fn parse_claude_version(output: &str) -> Option<(u32, u32, u32)> {
    let token = output.split_whitespace().next()?;
    let mut parts = token.split(['.', '-']).map(|p| p.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// Names of settings that would override what the wrapper passes to Claude
/// Code. Claude Code applies a settings file's `env` block on top of the
/// process environment, so these silently win. Values are never returned.
pub fn settings_conflicts(json: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    if let Some(env) = value.get("env").and_then(|e| e.as_object()) {
        for name in env.keys() {
            if matches!(
                name.as_str(),
                "ANTHROPIC_BASE_URL"
                    | "ANTHROPIC_AUTH_TOKEN"
                    | "ANTHROPIC_API_KEY"
                    | "ANTHROPIC_MODEL"
            ) || launch::REMOVED_VARS.contains(&name.as_str())
                || (name == "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY"
                    && env.get(name).and_then(|v| v.as_str()) != Some("1"))
            {
                found.push(format!("env.{name}"));
            }
        }
    }
    if value.get("apiKeyHelper").is_some() {
        found.push("apiKeyHelper".to_string());
    }
    found.sort();
    found.dedup();
    found
}

fn settings_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| config::home_dir().ok().map(|h| h.join(".claude")));
    if let Some(dir) = claude_dir {
        files.push(dir.join("settings.json"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        files.push(cwd.join(".claude/settings.json"));
        files.push(cwd.join(".claude/settings.local.json"));
    }
    if cfg!(target_os = "macos") {
        files.push(PathBuf::from(
            "/Library/Application Support/ClaudeCode/managed-settings.json",
        ));
    }
    files
}

/// Interpret a POST probe of an inference endpoint with an empty body. The
/// gateway authenticates first, then rejects the body, so 400/422 means the
/// endpoint exists and the key is accepted. No inference happens.
fn probe_verdict(reply: &Reply) -> std::result::Result<String, (bool, String)> {
    match reply.status {
        400 | 422 => Ok(format!(
            "reachable (HTTP {} for an empty probe body, as expected)",
            reply.status
        )),
        401 | 403 => Err((true, gateway::describe_status(reply, "this endpoint"))),
        404 | 405 => Err((true, format!("not available (HTTP {})", reply.status))),
        s => Err((false, format!("inconclusive (HTTP {s})"))),
    }
}

pub fn doctor(config_path: &Path, store: &dyn CredentialStore) -> Result<bool> {
    let mut r = Report {
        failures: 0,
        warnings: 0,
    };
    println!("claude-litellm {} doctor\n", env!("CARGO_PKG_VERSION"));

    // Claude Code installation
    match launch::find_claude_from_env() {
        Ok(path) => {
            r.ok("Claude Code executable", path.display().to_string());
            match Command::new(&path).arg("--version").output() {
                Ok(out) if out.status.success() => {
                    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    match parse_claude_version(&text) {
                        Some(v) if v >= MIN_CLAUDE_VERSION => r.ok("Claude Code version", &text),
                        Some(_) => r.warn(
                            "Claude Code version",
                            format!(
                                "{text}; {}.{}.{} or newer is recommended for gateway model discovery (run `claude update`)",
                                MIN_CLAUDE_VERSION.0, MIN_CLAUDE_VERSION.1, MIN_CLAUDE_VERSION.2
                            ),
                        ),
                        None => r.warn("Claude Code version", format!("could not parse {text:?}")),
                    }
                }
                Ok(out) => r.fail(
                    "Claude Code version",
                    format!("`claude --version` exited with {}", out.status),
                ),
                Err(e) => r.fail("Claude Code version", format!("cannot run claude: {e}")),
            }
        }
        Err(e) => r.fail("Claude Code executable", e.to_string()),
    }

    // Configuration
    let config = match Config::load(config_path) {
        Ok(c) => {
            r.ok(
                "Configuration",
                format!("{} -> {}", config_path.display(), c.base_url),
            );
            if c.base_url.contains("api.anthropic.com") {
                r.warn("Configuration", "the base URL points at api.anthropic.com; model discovery only runs for gateways");
            }
            check_config_permissions(&mut r, config_path);
            Some(c)
        }
        Err(e) => {
            r.fail("Configuration", e.to_string());
            None
        }
    };

    // Keychain
    let key = match store.get() {
        Ok(Some(k)) => {
            r.ok(
                "API key",
                format!("present in the {}", credentials::backend_name()),
            );
            Some(k)
        }
        Ok(None) => {
            r.fail("API key", Error::MissingCredential.to_string());
            None
        }
        Err(e) => {
            r.fail("API key", e.to_string());
            None
        }
    };

    // Conflicting settings / environment
    for file in settings_files() {
        if let Ok(text) = std::fs::read_to_string(&file) {
            let conflicts = settings_conflicts(&text);
            if !conflicts.is_empty() {
                r.warn(
                    "Claude Code settings",
                    format!(
                        "{} sets {} which override the wrapper's environment",
                        file.display(),
                        conflicts.join(", ")
                    ),
                );
            }
        }
    }
    let inherited: Vec<&str> = launch::REMOVED_VARS
        .iter()
        .copied()
        .filter(|v| std::env::var_os(v).is_some())
        .collect();
    if inherited.is_empty() {
        r.ok("Shell environment", "no conflicting variables");
    } else {
        r.ok(
            "Shell environment",
            format!(
                "{} set in this shell; removed for Claude Code",
                inherited.join(", ")
            ),
        );
    }

    // Gateway
    if let (Some(config), Some(key)) = (&config, key) {
        let client = Client::new(&config.base_url, key, DOCTOR_TIMEOUT);
        match client.get(gateway::MODELS_PATH) {
            Ok(reply) if reply.status == 200 => {
                r.ok("Gateway connectivity (TLS verified)", &config.base_url);
                r.ok("Gateway authentication", "API key accepted");
                match gateway::parse_models(&reply.body) {
                    Ok(models) => {
                        let visible = models.iter().filter(|m| m.shown_in_claude_picker()).count();
                        let detail =
                            format!("{} model(s), {visible} shown in /model", models.len());
                        if visible == 0 {
                            r.warn(
                                "GET /v1/models",
                                format!("{detail}; no ids contain \"claude\" or \"anthropic\""),
                            );
                        } else {
                            r.ok("GET /v1/models", detail);
                        }
                    }
                    Err(e) => r.fail("GET /v1/models", e.to_string()),
                }
            }
            Ok(reply) => {
                r.ok("Gateway connectivity (TLS verified)", &config.base_url);
                r.fail(
                    "GET /v1/models",
                    gateway::describe_status(&reply, "/v1/models"),
                );
            }
            Err(e) => r.fail("Gateway connectivity", e.to_string()),
        }

        if r.failures == 0 {
            for (path, required) in [("/v1/messages", true), ("/v1/messages/count_tokens", false)] {
                let label = format!("POST {path}");
                match client.probe_post(path) {
                    Ok(reply) => match probe_verdict(&reply) {
                        Ok(detail) => r.ok(&label, detail),
                        Err((true, detail)) if required => r.fail(&label, detail),
                        Err((_, detail)) if !required => r.warn(
                            &label,
                            format!("{detail}; optional, Claude Code falls back to estimated token counts"),
                        ),
                        Err((_, detail)) => r.warn(&label, detail),
                    },
                    Err(e) => r.warn(&label, e.to_string()),
                }
            }
        }
    } else {
        r.warn("Gateway", "skipped (configuration or API key missing)");
    }

    println!(
        "\n{} failure(s), {} warning(s). No model inference requests were made.",
        r.failures, r.warnings
    );
    Ok(r.failures == 0)
}

#[cfg(unix)]
fn check_config_permissions(r: &mut Report, path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(m) = std::fs::metadata(path)
        && m.permissions().mode() & 0o077 != 0
    {
        r.warn(
            "Configuration",
            format!(
                "{} is readable by other users (chmod 600 recommended)",
                path.display()
            ),
        );
    }
}

#[cfg(not(unix))]
fn check_config_permissions(_r: &mut Report, _path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_versions() {
        assert_eq!(
            parse_claude_version("2.1.348 (Claude Code)"),
            Some((2, 1, 348))
        );
        assert_eq!(parse_claude_version("3.0.0-beta.1"), Some((3, 0, 0)));
        assert_eq!(parse_claude_version("garbage"), None);
        assert_eq!(parse_claude_version(""), None);
        assert!(parse_claude_version("2.1.348").unwrap() >= MIN_CLAUDE_VERSION);
        assert!(parse_claude_version("2.1.200").unwrap() < MIN_CLAUDE_VERSION);
    }

    #[test]
    fn finds_conflicting_settings_without_values() {
        let json = r#"{
            "model": "whatever",
            "apiKeyHelper": "~/bin/key.sh",
            "env": {
                "ANTHROPIC_BASE_URL": "https://other.example.com",
                "ANTHROPIC_API_KEY": "sk-mock-should-not-appear",
                "CLAUDE_CODE_USE_BEDROCK": "1",
                "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY": "0",
                "CLAUDE_CODE_ENABLE_TELEMETRY": "1"
            }
        }"#;
        let found = settings_conflicts(json);
        assert_eq!(
            found,
            [
                "apiKeyHelper",
                "env.ANTHROPIC_API_KEY",
                "env.ANTHROPIC_BASE_URL",
                "env.CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY",
                "env.CLAUDE_CODE_USE_BEDROCK",
            ]
        );
        assert!(!found.join(" ").contains("sk-mock"));
        assert!(
            settings_conflicts(r#"{"env":{"CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY":"1"}}"#)
                .is_empty()
        );
        assert!(settings_conflicts("not json").is_empty());
    }

    #[test]
    fn probe_verdicts() {
        let r = |status| Reply {
            status,
            body: String::new(),
            location: None,
        };
        assert!(probe_verdict(&r(400)).is_ok());
        assert!(probe_verdict(&r(422)).is_ok());
        assert!(matches!(probe_verdict(&r(401)), Err((true, _))));
        assert!(matches!(probe_verdict(&r(404)), Err((true, _))));
        assert!(matches!(probe_verdict(&r(500)), Err((false, _))));
    }

    #[test]
    fn formats_model_table() {
        let models = vec![
            gateway::Model {
                id: "claude-x".into(),
                display_name: Some("Claude X".into()),
                description: None,
            },
            gateway::Model {
                id: "gpt-y".into(),
                display_name: None,
                description: None,
            },
        ];
        let out = format_models(&models);
        assert!(out.contains(" * claude-x"));
        assert!(out.contains("   gpt-y"));
        assert!(out.contains("2 model(s); 1 marked *"));
        assert!(format_models(&[]).contains("no models"));
    }
}
