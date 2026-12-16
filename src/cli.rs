//! Splits the command line into wrapper commands and arguments forwarded to
//! Claude Code. Wrapper commands are only recognised as the *first* argument,
//! so anything else (including Claude Code's own subcommands and prompts)
//! passes through untouched. A leading `--` forces forwarding, which is how
//! Claude Code's own `doctor` (or a prompt such as "models") is reached.

use std::ffi::OsString;

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Setup,
    ShowConfig,
    Doctor,
    Models,
    RotateKey,
    Version,
    Help,
    Forward(Vec<OsString>),
}

pub fn parse(args: &[OsString]) -> Result<Action, String> {
    let Some(first) = args.first() else {
        return Ok(Action::Forward(Vec::new()));
    };
    let rest = &args[1..];

    let action = match first.to_str() {
        Some("--") => return Ok(Action::Forward(rest.to_vec())),
        Some("setup") => Action::Setup,
        Some("config") => Action::ShowConfig,
        Some("doctor") => Action::Doctor,
        Some("models") => Action::Models,
        Some("rotate-key") => Action::RotateKey,
        Some("--wrapper-version") => Action::Version,
        Some("--wrapper-help") => Action::Help,
        _ => return Ok(Action::Forward(args.to_vec())),
    };

    if !rest.is_empty() {
        return Err(format!(
            "`{}` takes no arguments. To pass these arguments to Claude Code instead, \
             run: claude-litellm -- {} ...",
            first.to_string_lossy(),
            first.to_string_lossy()
        ));
    }
    Ok(action)
}

pub const HELP: &str = "\
claude-litellm - run Claude Code through a LiteLLM gateway

USAGE:
    claude-litellm [CLAUDE ARGS...]      Launch Claude Code via the gateway
    claude-litellm -- [CLAUDE ARGS...]   Forward everything after `--` verbatim
    claude-litellm <WRAPPER COMMAND>

WRAPPER COMMANDS (only recognised as the first argument):
    setup               Configure the gateway URL and store the API key in the
                        macOS Keychain (reuses existing values)
    config              Show the current configuration (never shows the key)
    doctor              Check Claude Code, configuration, Keychain access and
                        the gateway (no model inference is performed)
    models              List models from the gateway's /v1/models endpoint
    rotate-key          Replace the stored API key
    --wrapper-version   Print the wrapper version
    --wrapper-help      Print this help

EXAMPLES:
    claude-litellm                       Interactive session; pick models with /model
    claude-litellm --model MODEL_ID      Start with a specific gateway model
    claude-litellm --continue            Continue the most recent conversation
    claude-litellm --help                Claude Code's own help
    claude-litellm -- doctor             Claude Code's own `doctor` command

ENVIRONMENT SET FOR CLAUDE CODE:
    ANTHROPIC_BASE_URL                         gateway URL from the config file
    ANTHROPIC_AUTH_TOKEN                       API key from the Keychain
    CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY 1
  Removed: ANTHROPIC_API_KEY, ANTHROPIC_MODEL and the CLAUDE_CODE_USE_* provider
  switches (Bedrock, Vertex, Foundry, Anthropic AWS, Mantle).

WRAPPER ENVIRONMENT VARIABLES:
    CLAUDE_LITELLM_CONFIG        Path of the config file
                                 (default: ~/.config/claude-litellm/config.json)
    CLAUDE_LITELLM_CLAUDE_BIN    Path of the Claude Code executable
                                 (default: search PATH for `claude`)
";

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn no_args_forwards_nothing() {
        assert_eq!(parse(&[]), Ok(Action::Forward(vec![])));
    }

    #[test]
    fn wrapper_commands_are_recognised() {
        assert_eq!(parse(&os(&["setup"])), Ok(Action::Setup));
        assert_eq!(parse(&os(&["config"])), Ok(Action::ShowConfig));
        assert_eq!(parse(&os(&["doctor"])), Ok(Action::Doctor));
        assert_eq!(parse(&os(&["models"])), Ok(Action::Models));
        assert_eq!(parse(&os(&["rotate-key"])), Ok(Action::RotateKey));
        assert_eq!(parse(&os(&["--wrapper-version"])), Ok(Action::Version));
        assert_eq!(parse(&os(&["--wrapper-help"])), Ok(Action::Help));
    }

    #[test]
    fn claude_arguments_are_forwarded_verbatim() {
        for args in [
            vec!["--model", "MODEL_ID"],
            vec!["--continue"],
            vec!["--resume"],
            vec!["--help"],
            vec!["--version"],
            vec!["-p", "explain models"],
            vec!["mcp", "list"],
            vec!["--model", "setup"],
        ] {
            let args = os(&args);
            assert_eq!(parse(&args), Ok(Action::Forward(args.clone())));
        }
    }

    #[test]
    fn double_dash_reaches_claude_subcommands() {
        assert_eq!(
            parse(&os(&["--", "doctor"])),
            Ok(Action::Forward(os(&["doctor"])))
        );
        assert_eq!(
            parse(&os(&["--", "--", "x"])),
            Ok(Action::Forward(os(&["--", "x"])))
        );
    }

    #[test]
    fn wrapper_commands_reject_extra_arguments() {
        let err = parse(&os(&["models", "--json"])).unwrap_err();
        assert!(err.contains("claude-litellm -- models"));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_arguments_are_forwarded() {
        use std::os::unix::ffi::OsStringExt;
        let args = vec![OsString::from_vec(vec![0xff, 0xfe])];
        assert_eq!(parse(&args), Ok(Action::Forward(args.clone())));
    }
}
