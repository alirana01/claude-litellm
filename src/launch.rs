//! Locating Claude Code, preparing its environment and handing over the
//! process.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::secret::Secret;

pub const CLAUDE_BIN_ENV: &str = "CLAUDE_LITELLM_CLAUDE_BIN";

/// Removed from the child environment: they would override the gateway
/// credential (`ANTHROPIC_API_KEY`), pin a model (`ANTHROPIC_MODEL`) or route
/// Claude Code to a different provider. Any `CLAUDE_CODE_USE_<provider>`
/// variable also disables gateway model discovery.
pub const REMOVED_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_MODEL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_GATEWAY",
];

/// Environment changes for the Claude Code process.
#[derive(Debug)]
pub struct EnvPlan {
    pub set: Vec<(&'static str, String)>,
    pub remove: &'static [&'static str],
}

pub fn env_plan(config: &Config, key: &Secret) -> EnvPlan {
    EnvPlan {
        set: vec![
            ("ANTHROPIC_BASE_URL", config.base_url.clone()),
            ("ANTHROPIC_AUTH_TOKEN", key.expose().to_string()),
            (
                "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY",
                "1".to_string(),
            ),
        ],
        remove: REMOVED_VARS,
    }
}

/// Build the command that runs Claude Code. The working directory, stdio and
/// every other inherited variable are left untouched.
pub fn build_command(claude: &Path, args: &[OsString], plan: &EnvPlan) -> Command {
    let mut cmd = Command::new(claude);
    cmd.args(args);
    for var in plan.remove {
        cmd.env_remove(var);
    }
    for (name, value) in &plan.set {
        cmd.env(name, value);
    }
    cmd
}

/// Replace the current process with Claude Code. Only returns on failure.
/// Process replacement keeps the PID, terminal, process group and signal
/// delivery exactly as if `claude` had been started directly, and the exit
/// status is Claude Code's own.
#[cfg(unix)]
pub fn exec(mut cmd: Command, claude: &Path) -> Error {
    use std::os::unix::process::CommandExt;
    let err = cmd.exec();
    Error::msg(format!("failed to execute {}: {err}", claude.display()))
}

/// Fallback for platforms without `exec`: run as a child and mirror its exit
/// code. (Console Ctrl+C is delivered to the whole console group on Windows.)
#[cfg(not(unix))]
pub fn exec(mut cmd: Command, claude: &Path) -> Error {
    match cmd.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(err) => Error::msg(format!("failed to execute {}: {err}", claude.display())),
    }
}

fn executable_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["claude.exe", "claude.cmd"]
    } else {
        &["claude"]
    }
}

/// Locate the Claude Code executable.
///
/// 1. `$CLAUDE_LITELLM_CLAUDE_BIN` if set (must be an executable file).
/// 2. The first `claude` on `PATH` that is not this wrapper itself.
/// 3. Well-known install locations (native installer, npm local install,
///    Homebrew).
pub fn find_claude(
    override_path: Option<&OsStr>,
    path_var: Option<&OsStr>,
    home: Option<&Path>,
    self_exe: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(p) = override_path.filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        return if is_executable(&p) {
            Ok(p)
        } else {
            Err(Error::msg(format!(
                "${CLAUDE_BIN_ENV} points to {}, which is not an executable file",
                p.display()
            )))
        };
    }

    let self_canonical = self_exe.and_then(|p| p.canonicalize().ok());
    let is_self = |p: &Path| {
        self_canonical
            .as_ref()
            .is_some_and(|s| p.canonicalize().ok().as_ref() == Some(s))
    };

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(path_var).filter(|d| !d.as_os_str().is_empty()) {
            for name in executable_names() {
                candidates.push(dir.join(name));
            }
        }
    }
    if let Some(home) = home {
        candidates.push(home.join(".local/bin/claude"));
        candidates.push(home.join(".claude/local/claude"));
    }
    candidates.push(PathBuf::from("/opt/homebrew/bin/claude"));
    candidates.push(PathBuf::from("/usr/local/bin/claude"));

    candidates
        .into_iter()
        .find(|c| is_executable(c) && !is_self(c))
        .ok_or_else(|| {
            Error::msg(format!(
                "Claude Code (`claude`) was not found on PATH or in the usual install locations. \
                 Install it from https://code.claude.com/docs or set ${CLAUDE_BIN_ENV}."
            ))
        })
}

/// `find_claude` using the real process environment.
pub fn find_claude_from_env() -> Result<PathBuf> {
    let home = crate::config::home_dir().ok();
    let self_exe = std::env::current_exe().ok();
    find_claude(
        std::env::var_os(CLAUDE_BIN_ENV).as_deref(),
        std::env::var_os("PATH").as_deref(),
        home.as_deref(),
        self_exe.as_deref(),
    )
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> EnvPlan {
        env_plan(
            &Config::new("https://gw.example.com").unwrap(),
            &Secret::new("sk-mock-test-key"),
        )
    }

    #[test]
    fn env_plan_sets_required_variables() {
        let p = plan();
        let get = |n: &str| p.set.iter().find(|(k, _)| *k == n).map(|(_, v)| v.as_str());
        assert_eq!(get("ANTHROPIC_BASE_URL"), Some("https://gw.example.com"));
        assert_eq!(get("ANTHROPIC_AUTH_TOKEN"), Some("sk-mock-test-key"));
        assert_eq!(get("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY"), Some("1"));
        assert_eq!(
            p.set.len(),
            3,
            "no default model or other variables are set"
        );
        assert!(p.remove.contains(&"ANTHROPIC_API_KEY"));
        assert!(p.remove.contains(&"ANTHROPIC_MODEL"));
    }

    #[test]
    fn env_plan_debug_does_not_leak_key_through_config() {
        // The plan holds the raw key for the child process; make sure the
        // Secret type itself never prints it.
        let key = Secret::new("sk-mock-test-key");
        assert!(!format!("{key:?}").contains("mock-test"));
    }

    #[test]
    fn build_command_applies_plan_and_args() {
        let args: Vec<OsString> = vec!["--model".into(), "MODEL_ID".into()];
        let cmd = build_command(Path::new("/bin/echo"), &args, &plan());
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["--model", "MODEL_ID"]);
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("ANTHROPIC_API_KEY"), None)));
        assert!(envs.contains(&(OsStr::new("ANTHROPIC_MODEL"), None)));
        assert!(envs.contains(&(
            OsStr::new("ANTHROPIC_BASE_URL"),
            Some(OsStr::new("https://gw.example.com"))
        )));
        assert!(
            cmd.get_current_dir().is_none(),
            "working directory is inherited"
        );
    }

    #[cfg(unix)]
    mod discovery {
        use super::super::*;
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        struct TempDir(PathBuf);
        impl TempDir {
            fn new(tag: &str) -> Self {
                let p = std::env::temp_dir().join(format!(
                    "claude-litellm-{tag}-{}-{:?}",
                    std::process::id(),
                    std::thread::current().id()
                ));
                let _ = fs::remove_dir_all(&p);
                fs::create_dir_all(&p).unwrap();
                TempDir(p)
            }
        }
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        fn make_file(path: &Path, mode: u32) {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "#!/bin/sh\n").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }

        #[test]
        fn finds_first_executable_on_path() {
            let t = TempDir::new("path");
            let a = t.0.join("a");
            let b = t.0.join("b");
            make_file(&a.join("claude"), 0o644); // not executable: skipped
            make_file(&b.join("claude"), 0o755);
            let path_var = std::env::join_paths([&a, &b]).unwrap();
            let found = find_claude(None, Some(&path_var), None, None).unwrap();
            assert_eq!(found, b.join("claude"));
        }

        #[test]
        fn skips_the_wrapper_itself() {
            let t = TempDir::new("self");
            let a = t.0.join("a");
            let b = t.0.join("b");
            make_file(&a.join("claude"), 0o755);
            make_file(&b.join("claude"), 0o755);
            let path_var = std::env::join_paths([&a, &b]).unwrap();
            let found = find_claude(None, Some(&path_var), None, Some(&a.join("claude"))).unwrap();
            assert_eq!(found, b.join("claude"));
        }

        #[test]
        fn falls_back_to_home_install_location() {
            let t = TempDir::new("home");
            make_file(&t.0.join(".local/bin/claude"), 0o755);
            let found = find_claude(None, Some(OsStr::new("")), Some(&t.0), None).unwrap();
            assert_eq!(found, t.0.join(".local/bin/claude"));
        }

        #[test]
        fn override_must_be_executable() {
            let t = TempDir::new("override");
            let exe = t.0.join("mock-claude");
            make_file(&exe, 0o755);
            assert_eq!(
                find_claude(Some(exe.as_os_str()), None, None, None).unwrap(),
                exe
            );
            let missing = t.0.join("missing");
            let err = find_claude(Some(missing.as_os_str()), None, None, None).unwrap_err();
            assert!(err.to_string().contains(CLAUDE_BIN_ENV));
        }

        #[test]
        fn not_found_error_is_helpful() {
            let t = TempDir::new("none");
            let path_var = t.0.as_os_str();
            match find_claude(None, Some(path_var), Some(&t.0), None) {
                // A system-wide Homebrew/usr-local install may exist on the
                // machine running the tests; that's a valid result.
                Ok(p) => assert!(p.starts_with("/opt/homebrew") || p.starts_with("/usr/local")),
                Err(e) => assert!(e.to_string().contains("not found")),
            }
        }
    }
}
