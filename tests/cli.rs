//! End-to-end tests of the compiled (debug) binary with a mock Claude Code
//! executable, a mock gateway and a mock credential. No real credentials,
//! Keychain entries or network services are used.

#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::thread;

const BIN: &str = env!("CARGO_BIN_EXE_claude-litellm");
const MOCK_KEY: &str = "sk-mock-0123456789abcdef";

// ------------------------------------------------------------- fixtures --

struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("claude-litellm-it-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("out")).unwrap();
        fs::create_dir_all(dir.join("claude-config")).unwrap();
        fs::create_dir_all(dir.join("work dir")).unwrap();
        let mock = dir.join("mock-claude");
        fs::write(
            &mock,
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "2.1.348 (Claude Code)"; exit 0; fi
for a in "$@"; do printf '%s\n' "$a"; done > "$MOCK_OUT/args"
env > "$MOCK_OUT/env"
pwd > "$MOCK_OUT/cwd"
echo $$ > "$MOCK_OUT/pid"
exit 42
"#,
        )
        .unwrap();
        fs::set_permissions(&mock, fs::Permissions::from_mode(0o755)).unwrap();
        Sandbox { dir }
    }

    fn config_path(&self) -> PathBuf {
        self.dir.join("config/config.json")
    }

    fn write_config(&self, base_url: &str) {
        fs::create_dir_all(self.dir.join("config")).unwrap();
        fs::write(
            self.config_path(),
            format!("{{\"base_url\": \"{base_url}\"}}\n"),
        )
        .unwrap();
    }

    /// A command with a fully controlled environment.
    fn cmd(&self, key: Option<&str>) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.dir)
            .env("CLAUDE_CONFIG_DIR", self.dir.join("claude-config"))
            .env("CLAUDE_LITELLM_CONFIG", self.config_path())
            .env("CLAUDE_LITELLM_CLAUDE_BIN", self.dir.join("mock-claude"))
            .env("MOCK_OUT", self.dir.join("out"))
            .env("CLAUDE_LITELLM_DEBUG_TEST_KEY", key.unwrap_or(""))
            .current_dir(self.dir.join("work dir"));
        cmd
    }

    fn read_out(&self, name: &str) -> String {
        fs::read_to_string(self.dir.join("out").join(name)).unwrap_or_default()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn assert_no_key(out: &Output) {
    let all = text(out);
    assert!(!all.contains(MOCK_KEY), "output leaked the key:\n{all}");
    assert!(
        !all.contains("0123456789abcdef"),
        "output leaked part of the key:\n{all}"
    );
}

// ---------------------------------------------------------- mock gateway --

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    path: String,
    authorization: Option<String>,
    anthropic_version: Option<String>,
    body: String,
}

/// Minimal HTTP/1.1 server on 127.0.0.1. `handler` maps (method, path,
/// authorization) to (status, body).
struct MockGateway {
    url: String,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl MockGateway {
    fn start(handler: fn(&str, &str, Option<&str>) -> (u16, String)) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&requests);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if let Some(rec) = serve(stream, handler) {
                    log.lock().unwrap().push(rec);
                }
            }
        });
        MockGateway { url, requests }
    }

    fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
}

fn serve(
    stream: TcpStream,
    handler: fn(&str, &str, Option<&str>) -> (u16, String),
) -> Option<Recorded> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let (mut auth, mut version, mut len) = (None, None, 0usize);
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).ok()?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        let (name, value) = h.split_once(':')?;
        let value = value.trim().to_string();
        match name.to_ascii_lowercase().as_str() {
            "authorization" => auth = Some(value),
            "anthropic-version" => version = Some(value),
            "content-length" => len = value.parse().unwrap_or(0),
            _ => {}
        }
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).ok()?;
    let (status, resp) = handler(&method, &path, auth.as_deref());
    let mut stream = stream;
    let extra = if (300..400).contains(&status) {
        "Location: https://elsewhere.example.com/v1/models\r\n"
    } else {
        ""
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{resp}",
        resp.len()
    );
    Some(Recorded {
        method,
        path,
        authorization: auth,
        anthropic_version: version,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn litellm_like(method: &str, path: &str, auth: Option<&str>) -> (u16, String) {
    if auth != Some(&format!("Bearer {MOCK_KEY}")) {
        // LiteLLM echoes part of the received key in some auth errors.
        let got = auth.unwrap_or("").trim_start_matches("Bearer ");
        return (
            401,
            format!(
                r#"{{"error":{{"message":"Authentication Error, Invalid proxy server token passed. Received API Key = {got}","code":"401"}}}}"#
            ),
        );
    }
    match (method, path) {
        ("GET", "/v1/models?limit=1000") => (
            200,
            r#"{"object":"list","data":[{"id":"claude-sonnet-mock","object":"model"},{"id":"gpt-mock","object":"model"},{"id":"bedrock/anthropic.claude-opus-mock"}]}"#.into(),
        ),
        ("POST", "/v1/messages") | ("POST", "/v1/messages/count_tokens") => {
            (400, r#"{"error":{"message":"model is required"}}"#.into())
        }
        _ => (404, r#"{"detail":"Not Found"}"#.into()),
    }
}

// ----------------------------------------------------------------- tests --

#[test]
fn launch_forwards_args_env_cwd_and_exit_code() {
    let sb = Sandbox::new("launch");
    sb.write_config("https://gw.example.com/v1/");
    let mut cmd = sb.cmd(Some(MOCK_KEY));
    cmd.args(["--model", "MODEL_ID", "-p", "two words", "--continue"])
        .env("ANTHROPIC_API_KEY", "sk-inherited-should-be-removed")
        .env("ANTHROPIC_MODEL", "inherited-model")
        .env("CLAUDE_CODE_USE_BEDROCK", "1")
        .env("ANTHROPIC_BASE_URL", "https://inherited.example.com")
        .env("UNRELATED_VAR", "kept");
    let child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let wrapper_pid = child.id();
    let out = child.wait_with_output().unwrap();

    assert_eq!(
        out.status.code(),
        Some(42),
        "exit code must be Claude Code's: {}",
        text(&out)
    );
    assert_no_key(&out);
    assert_eq!(
        sb.read_out("args"),
        "--model\nMODEL_ID\n-p\ntwo words\n--continue\n"
    );

    let env = sb.read_out("env");
    let has = |line: &str| env.lines().any(|l| l == line);
    let has_var = |name: &str| env.lines().any(|l| l.starts_with(&format!("{name}=")));
    assert!(has("ANTHROPIC_BASE_URL=https://gw.example.com"));
    assert!(has(&format!("ANTHROPIC_AUTH_TOKEN={MOCK_KEY}")));
    assert!(has("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1"));
    assert!(has("UNRELATED_VAR=kept"));
    assert!(!has_var("ANTHROPIC_API_KEY"));
    assert!(!has_var("ANTHROPIC_MODEL"));
    assert!(!has_var("CLAUDE_CODE_USE_BEDROCK"));

    let cwd = sb.read_out("cwd");
    assert!(cwd.trim_end().ends_with("work dir"), "cwd: {cwd}");

    // exec() replaces the wrapper: Claude Code runs with the wrapper's PID.
    assert_eq!(sb.read_out("pid").trim(), wrapper_pid.to_string());
}

#[test]
fn no_arguments_launches_claude_with_no_arguments() {
    let sb = Sandbox::new("noargs");
    sb.write_config("https://gw.example.com");
    let out = sb.cmd(Some(MOCK_KEY)).output().unwrap();
    assert_eq!(out.status.code(), Some(42));
    assert_eq!(sb.read_out("args"), "");
}

#[test]
fn claude_flags_and_subcommands_are_forwarded() {
    let sb = Sandbox::new("flags");
    sb.write_config("https://gw.example.com");
    for args in [
        &["--help"][..],
        &["--resume"],
        &["--", "doctor"],
        &["--", "models"],
        &["mcp", "list"],
        &["--print", "--output-format", "json", "hello world"],
    ] {
        let out = sb.cmd(Some(MOCK_KEY)).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{args:?}: {}", text(&out));
        let expected: Vec<&str> = args.iter().copied().filter(|a| *a != "--").collect();
        let got = sb.read_out("args");
        assert_eq!(got.lines().collect::<Vec<_>>(), expected, "{args:?}");
    }
    // The mock answers `--version` itself with exit 0; the wrapper must pass
    // that exit code and output through.
    let out = sb.cmd(Some(MOCK_KEY)).arg("--version").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "2.1.348 (Claude Code)"
    );
}

#[test]
fn missing_configuration_fails_before_launch() {
    let sb = Sandbox::new("nocfg");
    let out = sb.cmd(Some(MOCK_KEY)).arg("--continue").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        text(&out).contains("claude-litellm setup"),
        "{}",
        text(&out)
    );
    assert!(
        sb.read_out("args").is_empty(),
        "Claude Code must not be started"
    );
}

#[test]
fn missing_credentials_fail_before_launch() {
    let sb = Sandbox::new("nokey");
    sb.write_config("https://gw.example.com");
    let out = sb.cmd(None).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("no LiteLLM API key"), "{}", text(&out));
    assert!(
        sb.read_out("env").is_empty(),
        "Claude Code must not be started"
    );
}

#[test]
fn invalid_gateway_url_in_config_is_rejected() {
    let sb = Sandbox::new("badurl");
    sb.write_config("http://gw.example.com");
    let out = sb.cmd(Some(MOCK_KEY)).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("https://"), "{}", text(&out));
    assert!(sb.read_out("env").is_empty());
}

#[test]
fn missing_claude_executable_is_reported() {
    let sb = Sandbox::new("noclaude");
    sb.write_config("https://gw.example.com");
    let out = sb
        .cmd(Some(MOCK_KEY))
        .env("CLAUDE_LITELLM_CLAUDE_BIN", sb.dir.join("does-not-exist"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("CLAUDE_LITELLM_CLAUDE_BIN"));
    assert_no_key(&out);
}

#[test]
fn wrapper_version_and_help() {
    let sb = Sandbox::new("meta");
    let out = sb.cmd(None).arg("--wrapper-version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("claude-litellm {}", env!("CARGO_PKG_VERSION"))
    );
    let out = sb.cmd(None).arg("--wrapper-help").output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("rotate-key"));
}

#[test]
fn config_command_never_shows_the_key() {
    let sb = Sandbox::new("config");
    sb.write_config("https://gw.example.com");
    let out = sb.cmd(Some(MOCK_KEY)).arg("config").output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let s = text(&out);
    assert!(s.contains("https://gw.example.com"));
    assert!(s.contains("API key:       stored"));
    assert_no_key(&out);
}

#[test]
fn models_lists_gateway_models() {
    let gw = MockGateway::start(litellm_like);
    let sb = Sandbox::new("models");
    sb.write_config(&gw.url);
    let out = sb.cmd(Some(MOCK_KEY)).arg("models").output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains(" * claude-sonnet-mock"));
    assert!(s.contains(" * bedrock/anthropic.claude-opus-mock"));
    assert!(s.contains("   gpt-mock"));
    assert!(s.contains("3 model(s); 2 marked *"));
    assert_no_key(&out);

    let reqs = gw.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path, "/v1/models?limit=1000");
    assert_eq!(
        reqs[0].authorization.as_deref(),
        Some(format!("Bearer {MOCK_KEY}").as_str())
    );
    assert_eq!(reqs[0].anthropic_version.as_deref(), Some("2023-06-01"));
}

#[test]
fn models_reports_rejected_key_without_leaking_it() {
    let gw = MockGateway::start(litellm_like);
    let sb = Sandbox::new("models401");
    sb.write_config(&gw.url);
    let wrong = "sk-wrongmock-fedcba9876543210";
    let out = sb.cmd(Some(wrong)).arg("models").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let s = text(&out);
    assert!(
        s.contains("HTTP 401") && s.contains("authentication failed"),
        "{s}"
    );
    assert!(!s.contains("fedcba9876543210"), "error leaked the key: {s}");
}

#[test]
fn models_handles_server_errors_and_redirects() {
    let gw = MockGateway::start(|_, _, _| (500, r#"{"error":"boom"}"#.into()));
    let sb = Sandbox::new("models500");
    sb.write_config(&gw.url);
    let out = sb.cmd(Some(MOCK_KEY)).arg("models").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("HTTP 500"), "{}", text(&out));

    let gw = MockGateway::start(|_, _, _| (307, String::new()));
    sb.write_config(&gw.url);
    let out = sb.cmd(Some(MOCK_KEY)).arg("models").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let s = text(&out);
    assert!(
        s.contains("HTTP 307") && s.contains("elsewhere.example.com"),
        "{s}"
    );
    assert_eq!(gw.requests().len(), 1, "redirects must not be followed");

    let gw = MockGateway::start(|_, _, _| (200, "<html>login</html>".into()));
    sb.write_config(&gw.url);
    let out = sb.cmd(Some(MOCK_KEY)).arg("models").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("not valid JSON"));
}

#[test]
fn models_reports_unreachable_gateway() {
    // Bind then drop to get a port with nothing listening.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let sb = Sandbox::new("unreach");
    sb.write_config(&format!("http://127.0.0.1:{port}"));
    let out = sb.cmd(Some(MOCK_KEY)).arg("models").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("failed"), "{}", text(&out));
    assert_no_key(&out);
}

#[test]
fn doctor_passes_against_healthy_gateway_without_inference() {
    let gw = MockGateway::start(litellm_like);
    let sb = Sandbox::new("doctor");
    sb.write_config(&gw.url);
    let out = sb.cmd(Some(MOCK_KEY)).arg("doctor").output().unwrap();
    let s = text(&out);
    assert!(out.status.success(), "{s}");
    assert!(s.contains("0 failure(s)"), "{s}");
    assert!(s.contains("[ ok ] Claude Code version: 2.1.348"), "{s}");
    assert!(s.contains("[ ok ] POST /v1/messages:"), "{s}");
    assert_no_key(&out);

    for req in gw.requests() {
        if req.method == "POST" {
            // Probe bodies carry no model or messages, so no inference.
            assert_eq!(req.body, "{}", "{req:?}");
        }
    }
}

#[test]
fn doctor_fails_on_missing_pieces() {
    let sb = Sandbox::new("doctorfail");
    let out = sb.cmd(None).arg("doctor").output().unwrap();
    let s = text(&out);
    assert_eq!(out.status.code(), Some(1), "{s}");
    assert!(s.contains("[FAIL] Configuration"));
    assert!(s.contains("[FAIL] API key"));
}

#[test]
fn doctor_detects_rejected_key() {
    let gw = MockGateway::start(litellm_like);
    let sb = Sandbox::new("doctor401");
    sb.write_config(&gw.url);
    let out = sb
        .cmd(Some("sk-wrongmock-fedcba9876543210"))
        .arg("doctor")
        .output()
        .unwrap();
    let s = text(&out);
    assert_eq!(out.status.code(), Some(1), "{s}");
    assert!(s.contains("[FAIL] GET /v1/models: HTTP 401"), "{s}");
    assert!(!s.contains("fedcba9876543210"), "{s}");
}

#[test]
fn doctor_warns_about_overriding_settings() {
    let gw = MockGateway::start(litellm_like);
    let sb = Sandbox::new("doctorsettings");
    sb.write_config(&gw.url);
    fs::write(
        sb.dir.join("claude-config/settings.json"),
        r#"{"env":{"ANTHROPIC_BASE_URL":"https://other.example.com","ANTHROPIC_AUTH_TOKEN":"sk-mock-in-settings-zzzz"}}"#,
    )
    .unwrap();
    let out = sb.cmd(Some(MOCK_KEY)).arg("doctor").output().unwrap();
    let s = text(&out);
    assert!(
        s.contains("env.ANTHROPIC_AUTH_TOKEN, env.ANTHROPIC_BASE_URL"),
        "{s}"
    );
    assert!(!s.contains("sk-mock-in-settings"), "{s}");
}

#[test]
fn wrapper_command_with_extra_args_is_an_error() {
    let sb = Sandbox::new("extra");
    let out = sb.cmd(None).args(["models", "extra"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("claude-litellm -- models"));
}

#[test]
fn rotate_key_from_stdin_updates_store_only_after_verification() {
    // With the debug in-memory store the result is not persisted, so this
    // checks the verification path: a rejected key is refused when stdin is
    // not a terminal.
    let gw = MockGateway::start(litellm_like);
    let sb = Sandbox::new("rotate");
    sb.write_config(&gw.url);
    let mut child = sb
        .cmd(Some("sk-old-mock-key-aaaaaaaa"))
        .arg("rotate-key")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"sk-wrongmock-fedcba9876543210\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let s = text(&out);
    assert_eq!(out.status.code(), Some(2), "{s}");
    assert!(s.contains("rejected") && s.contains("not stored"), "{s}");
    assert!(!s.contains("fedcba9876543210"), "{s}");

    let mut child = sb
        .cmd(Some("sk-old-mock-key-aaaaaaaa"))
        .arg("rotate-key")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{MOCK_KEY}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("API key stored"));
    assert_no_key(&out);
}

#[test]
fn setup_requires_a_terminal() {
    let sb = Sandbox::new("setup");
    let out = sb
        .cmd(None)
        .arg("setup")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("interactive terminal"));
    assert!(!Path::new(&sb.config_path()).exists());
}
