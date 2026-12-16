//! `claude-litellm`: launch Claude Code through a LiteLLM gateway.
//!
//! Flow for a normal launch: load the gateway URL from the config file, read
//! the API key from the macOS Keychain, locate the real `claude` executable,
//! adjust the environment and `exec()` Claude Code with the original
//! arguments. Nothing is written to the parent shell or to Claude Code's own
//! settings.

pub mod cli;
pub mod commands;
pub mod config;
pub mod credentials;
pub mod error;
pub mod gateway;
pub mod launch;
pub mod secret;

use std::ffi::OsString;
use std::path::Path;

use cli::Action;
use credentials::CredentialStore;
use error::{Error, Result};

/// Debug builds only: lets the integration tests supply a mock key instead of
/// touching the real Keychain. Compiled out of release builds.
#[cfg(debug_assertions)]
pub const TEST_KEY_ENV: &str = "CLAUDE_LITELLM_DEBUG_TEST_KEY";

fn credential_store() -> Box<dyn CredentialStore> {
    #[cfg(debug_assertions)]
    if let Ok(key) = std::env::var(TEST_KEY_ENV) {
        // An empty value simulates "no key stored".
        return Box::new(if key.is_empty() {
            credentials::MemoryStore::default()
        } else {
            credentials::MemoryStore::with_key(&key)
        });
    }
    credentials::system_store()
}

/// Entry point used by `main`. Returns the process exit code for wrapper
/// commands; a successful launch never returns.
pub fn run(args: Vec<OsString>) -> Result<i32> {
    let action = cli::parse(&args).map_err(Error::Msg)?;

    match action {
        Action::Version => {
            println!("claude-litellm {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Action::Help => {
            print!("{}", cli::HELP);
            Ok(0)
        }
        other => {
            let path = config::default_path()?;
            let store = credential_store();
            dispatch(other, &path, store.as_ref())
        }
    }
}

fn dispatch(action: Action, config_path: &Path, store: &dyn CredentialStore) -> Result<i32> {
    match action {
        Action::Setup => commands::setup(config_path, store).map(|_| 0),
        Action::RotateKey => commands::rotate_key(config_path, store).map(|_| 0),
        Action::ShowConfig => commands::show_config(config_path, store).map(|_| 0),
        Action::Models => commands::models(config_path, store).map(|_| 0),
        Action::Doctor => commands::doctor(config_path, store).map(|ok| if ok { 0 } else { 1 }),
        Action::Forward(args) => {
            let (cmd, claude) = prepare_launch(config_path, store, &args)?;
            Err(launch::exec(cmd, &claude))
        }
        Action::Version | Action::Help => unreachable!("handled in run()"),
    }
}

/// Everything needed to start Claude Code, without starting it. Fails before
/// launching if the configuration, key or executable is missing.
pub fn prepare_launch(
    config_path: &Path,
    store: &dyn CredentialStore,
    args: &[OsString],
) -> Result<(std::process::Command, std::path::PathBuf)> {
    let config = config::Config::load(config_path)?;
    let key = store.get()?.ok_or(Error::MissingCredential)?;
    let claude = launch::find_claude_from_env()?;
    let plan = launch::env_plan(&config, &key);
    Ok((launch::build_command(&claude, args, &plan), claude))
}
