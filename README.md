# claude-litellm

A small native Rust launcher that runs [Claude Code](https://code.claude.com/docs) through a
[LiteLLM](https://docs.litellm.ai/) gateway. The gateway API key stays in the macOS Keychain.

```bash
claude-litellm                 # same as `claude`, but routed through your LiteLLM gateway
```

It is a compiled binary, not a shell alias or function. It doesn't change your shell
environment, your `~/.claude/settings.json`, or how the normal `claude` command behaves.

---

## Contents

- [How it works](#how-it-works)
- [Prerequisites](#prerequisites)
- [Build from source](#build-from-source)
- [Install](#install)
- [Initial configuration](#initial-configuration)
- [Commands](#commands)
- [Model discovery and selection](#model-discovery-and-selection)
- [API key management and rotation](#api-key-management-and-rotation)
- [Troubleshooting](#troubleshooting)
- [Security considerations](#security-considerations)
- [Uninstall](#uninstall)
- [Known limitations](#known-limitations)
- [Development](#development)

---

## How it works

```
claude-litellm [args...]
   │
   ├─ first arg is a wrapper command? (setup, config, doctor, models, rotate-key,
   │                                    --wrapper-version, --wrapper-help)
   │      └─ yes → run it and exit
   │
   ├─ load gateway URL   ← ~/.config/claude-litellm/config.json  (mode 0600)
   ├─ load API key       ← macOS Keychain (service "claude-litellm")
   ├─ find real `claude` ← $CLAUDE_LITELLM_CLAUDE_BIN, else PATH (skipping itself),
   │                       else ~/.local/bin, ~/.claude/local, /opt/homebrew/bin, /usr/local/bin
   ├─ prepare the environment for Claude Code:
   │      set    ANTHROPIC_BASE_URL=<gateway URL>
   │      set    ANTHROPIC_AUTH_TOKEN=<API key>
   │      set    CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1
   │      unset  ANTHROPIC_API_KEY, ANTHROPIC_MODEL,
   │             CLAUDE_CODE_USE_{BEDROCK,VERTEX,FOUNDRY,ANTHROPIC_AWS,
   │                              ANTHROPIC_GOOGLE_CLOUD,MANTLE,GATEWAY}
   └─ execve() Claude Code with the original arguments, unchanged
```

The last step uses Unix process replacement (`std::os::unix::process::CommandExt::exec`).
Claude Code replaces the wrapper in the same process, so it keeps the same PID, terminal,
process group, working directory and signal handling as if you had typed `claude`. The exit
code you see is Claude Code's own. Nothing remains running after the launch.

### Why these variables

The choices follow the official Claude Code docs
([LLM gateway connection](https://code.claude.com/docs/en/llm-gateway-connect),
[gateway protocol](https://code.claude.com/docs/en/llm-gateway-protocol),
[environment variables](https://code.claude.com/docs/en/env-vars)). They were checked
against Claude Code 2.1.348.

| Variable | Why |
| --- | --- |
| `ANTHROPIC_BASE_URL` | Sends Claude Code's requests to the gateway. Claude Code appends `/v1/messages` itself, so the wrapper strips a trailing `/v1`. |
| `ANTHROPIC_AUTH_TOKEN` | Sent as `Authorization: Bearer <key>`, the header LiteLLM reads. It takes effect right away. `ANTHROPIC_API_KEY` would need a one-time approval in interactive mode. |
| `CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1` | Fills the `/model` picker from the gateway's `GET /v1/models`. |
| unset `ANTHROPIC_API_KEY` | An inherited key would be sent as a second credential and cause an auth conflict. |
| unset `ANTHROPIC_MODEL` | It would pin a model. The wrapper sets no default model. |
| unset `CLAUDE_CODE_USE_*` | Any provider switch sends Claude Code to another backend and turns off gateway model discovery. |

All other inherited variables are passed through unchanged, including proxy settings,
`NODE_EXTRA_CA_CERTS` and `ANTHROPIC_CUSTOM_HEADERS`.

### Source layout

```
src/
  main.rs         process entry point; maps errors to exit code 2
  lib.rs          dispatch: wrapper command or launch
  cli.rs          argument classification and --wrapper-help text
  config.rs       config file location, URL validation/normalisation, 0600 writes
  credentials.rs  CredentialStore trait; macOS Keychain implementation
  gateway.rs      HTTPS client for /v1/models and endpoint probes
  launch.rs       Claude Code discovery, environment plan, exec()
  commands.rs     setup, config, doctor, models, rotate-key
  secret.rs       non-printable Secret type and text redaction
  error.rs        error type (messages never contain credentials)
tests/cli.rs      end-to-end tests with a mock `claude` and a mock HTTP gateway
```

### Dependencies

| Crate | Why it's needed |
| --- | --- |
| `security-framework` (macOS only) | Keychain access through Apple's Security.framework. No equivalent exists in `std`. |
| `ureq` (`native-tls-no-default` feature) | Small blocking HTTPS client. TLS uses macOS Secure Transport and verifies against the **system trust store**, so corporate root CAs installed in the Keychain work. No Mozilla root bundle is compiled in. |
| `serde_json` | Parses the config file and `/v1/models` responses. Used through `serde_json::Value`, without derive macros. |
| `rpassword` | Reads the API key from the terminal with echo turned off. |

---

## Prerequisites

- macOS on Apple Silicon or Intel
- Rust stable 1.88 or newer (`rustup`, `cargo`)
- Claude Code installed with `claude` on your `PATH`. Version 2.1.257 or newer is
  recommended for model discovery. Check with `claude --version`.
- A LiteLLM gateway URL and a LiteLLM virtual key

## Build from source

```bash
git clone <this repository> claude-litellm
cd claude-litellm
cargo build --release
# binary: target/release/claude-litellm
```

## Install

```bash
mkdir -p ~/.local/bin
install -m 0755 target/release/claude-litellm ~/.local/bin/claude-litellm
```

Check that `~/.local/bin` is on your `PATH`:

```bash
command -v claude-litellm || echo 'not on PATH'
```

If it isn't, add this line to `~/.zshrc` and open a new terminal:

```bash
export PATH="$HOME/.local/bin:$PATH"
```

## Initial configuration

```bash
claude-litellm setup
```

`setup` asks for:

1. **The gateway base URL**, for example `https://llm-gateway.example.com`. It must use
   `https://`. Plain `http://` is accepted only for `localhost` or `127.0.0.1`. A trailing
   `/v1` or `/` is removed. If a URL is already configured, press Enter to keep it.
2. **The API key.** Input is hidden. The key is stored in the macOS Keychain and never
   written to disk by this tool. If a key is already stored, you're asked whether to replace
   it.

Before storing a key, `setup` checks it with `GET /v1/models` (no inference). If the
gateway rejects the key, you're asked whether to store it anyway.

Then run:

```bash
claude-litellm doctor
claude-litellm
```

> Enter the API key only at the wrapper's hidden prompt. Never paste it into a Claude Code
> conversation.

## Commands

Wrapper commands are recognised **only as the first argument**. Everything else goes to
Claude Code unchanged.

| Command | What it does |
| --- | --- |
| `claude-litellm [args...]` | Launches Claude Code through the gateway with `args` forwarded verbatim |
| `claude-litellm setup` | Interactive setup of the URL and key. Reuses existing values. |
| `claude-litellm config` | Shows the config path, gateway URL, whether a key is stored (never the key), the Claude Code path and the environment that will be applied |
| `claude-litellm doctor` | Health check: Claude Code binary and version, config, Keychain, conflicting settings, TLS connectivity, authentication, `/v1/models`, `/v1/messages`, `/v1/messages/count_tokens`. Exits with 1 if any check fails. |
| `claude-litellm models` | Lists the models from `GET /v1/models` |
| `claude-litellm rotate-key` | Replaces the stored key, after checking it against the gateway |
| `claude-litellm --wrapper-version` | Shows the wrapper version |
| `claude-litellm --wrapper-help` | Shows wrapper help |
| `claude-litellm -- [args...]` | Forwards everything after `--` verbatim, even when it matches a wrapper command name |

Examples:

```bash
claude-litellm --model MODEL_ID       # start on a specific gateway model
claude-litellm --continue             # continue the last conversation
claude-litellm --resume               # pick a conversation to resume
claude-litellm -p "summarise README"  # non-interactive print mode
claude-litellm --help                 # Claude Code's own help
claude-litellm --version              # Claude Code's version
claude-litellm -- doctor              # Claude Code's own `doctor`, via the gateway
```

**Name conflicts.** Claude Code has its own `doctor` subcommand. In the wrapper, `doctor`
means the wrapper's check. Use `claude-litellm -- doctor`, or plain `claude doctor`, for
Claude Code's. The other wrapper names (`setup`, `config`, `models`, `rotate-key`,
`--wrapper-*`) aren't Claude Code subcommands in 2.1.348. If you want to send a one-word
prompt such as `models` to Claude Code, use `claude-litellm -- models`.

Wrapper commands take no extra arguments. `claude-litellm models --json` is an error that
suggests the `--` form.

### Environment variables read by the wrapper

| Variable | Purpose |
| --- | --- |
| `CLAUDE_LITELLM_CONFIG` | Alternative path for the config file |
| `CLAUDE_LITELLM_CLAUDE_BIN` | Explicit path to the Claude Code executable |
| `XDG_CONFIG_HOME` | When set, the config file is `$XDG_CONFIG_HOME/claude-litellm/config.json` |

The config file has one field:

```json
{
  "base_url": "https://llm-gateway.example.com"
}
```

The loader refuses a config file that contains `api_key`, `token` or similar fields.

## Model discovery and selection

There is no default model. The wrapper never sets `ANTHROPIC_MODEL` or `--model`.

- **In a session:** run `/model`. With discovery on, Claude Code calls
  `GET <gateway>/v1/models?limit=1000` at startup and adds the results to the picker.
- **At launch:** `claude-litellm --model MODEL_ID`. Any id the gateway serves works here.
- **To see what the gateway offers:** `claude-litellm models`. Ids marked `*` appear in the
  `/model` picker.

Claude Code's discovery rules (from the gateway protocol docs):

- It keeps only ids that contain `claude` or `anthropic`, case-insensitive. Other ids,
  such as `gpt-*`, don't appear in `/model` but still work with `--model`.
- The request times out after 3 s by default. Raise the limit with
  `CLAUDE_CODE_GATEWAY_MODEL_DISCOVERY_TIMEOUT_MS`.
- Redirects count as failures. Use the final gateway URL, not one that redirects.
- Results are cached in `~/.claude/cache/gateway-models.json`. If discovery fails, Claude
  Code uses the cache or its built-in list.
- An `availableModels` allowlist in managed settings filters discovered models.
- To confirm discovery ran, start `claude-litellm --debug` and look for
  `[gatewayDiscovery]` lines in `~/.claude/debug/<session-id>.txt`.

If `/model` uses Claude Code's built-in aliases (`opus`, `sonnet`, `haiku`), the gateway
must serve those model names. Otherwise pick a discovered entry or pass `--model`.

## API key management and rotation

The key is a generic password in your login Keychain:

- service: `claude-litellm`
- account: `litellm-api-key`

**Rotate (interactive, input hidden):**

```bash
claude-litellm rotate-key
```

The new key is checked against `/v1/models` before it replaces the old one. A rejected key
is stored only if you confirm. If the new key is identical to the stored one, nothing
changes. After rotating, revoke the old key in LiteLLM.

**Rotate from another secret source (non-interactive):** `rotate-key` reads one line from
stdin when stdin isn't a terminal. A rejected key is never stored in this mode.

```bash
your-secret-tool get litellm-key | claude-litellm rotate-key
```

**Inspect or delete with Apple's tools:**

```bash
open -a "Keychain Access"     # search for "claude-litellm"
security delete-generic-password -s claude-litellm -a litellm-api-key
```

macOS may ask whether `claude-litellm` may use the Keychain item. Click **Always Allow**.
After you rebuild or reinstall the binary, its code signature changes, so macOS may ask
again.

## Troubleshooting

Run `claude-litellm doctor` first. It makes no inference requests: the `/v1/messages`
probes send an empty JSON body, which the gateway rejects with 400 after checking the key.

| Symptom | Cause and fix |
| --- | --- |
| `no configuration found` | Run `claude-litellm setup`. |
| `no LiteLLM API key found` | Run `claude-litellm setup` or `rotate-key`. |
| `cannot read the API key from the macOS Keychain: User interaction is not allowed` | The Keychain is locked, or you're in an SSH session without GUI access. Unlock it with `security unlock-keychain`. |
| `HTTP 401 ... authentication failed` | The key is wrong, revoked or expired. Run `claude-litellm rotate-key`. |
| `HTTP 404 from /v1/models` | The base URL path is wrong. Use the gateway root, not a sub-route. |
| `HTTP 30x ... redirected to ...` | Configure the redirect target as the base URL. Claude Code won't follow redirects either. |
| `TLS certificate verification failed` | A corporate TLS-inspection CA isn't trusted by macOS. Install it in the System keychain. Claude Code itself may also need `NODE_EXTRA_CA_CERTS=/path/to/ca.pem`. |
| `DNS lookup failed` / `connection refused` / `timed out` | Check VPN, proxy (`HTTPS_PROXY`) and firewall settings. |
| `doctor` warns that a settings file `sets env.ANTHROPIC_...` | Claude Code applies the settings `env` block **on top of** the process environment, so those values override the wrapper. Remove them from that settings file if you want the wrapper to control the gateway. The wrapper never edits settings files. |
| `/model` doesn't show gateway models | Check `claude-litellm models` for ids containing `claude`/`anthropic`. Make sure no `CLAUDE_CODE_USE_*` is set in a settings file, and see the discovery notes above. |
| `400 ... Extra inputs are not permitted` during a session | The gateway's upstream rejects beta fields. Try `CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS=1 claude-litellm`. |
| Startup warns about two credential sources | You also have a claude.ai login. With `ANTHROPIC_AUTH_TOKEN` set, the gateway token takes precedence. Run `/status` in Claude Code to confirm. |
| `Claude Code (claude) was not found` | Install Claude Code or set `CLAUDE_LITELLM_CLAUDE_BIN=/path/to/claude`. |

Inside a session, `/status` shows the `Anthropic base URL` and `Auth token` source
Claude Code is using.

## Security considerations

- **The key is stored only in the macOS Keychain.** It never goes into the config file, the
  repository, the binary or shell history. The config loader rejects key-like fields.
- **The key never appears in output.** The `Secret` type prints as `[REDACTED]` in both
  `Debug` and `Display`. Gateway error bodies are redacted before display: the exact key,
  `sk-…` patterns and `Bearer …` values are masked, because LiteLLM echoes part of the
  received key in some auth errors. Tests check this on every path that prints.
- **The key is only passed to the Claude Code process**, as `ANTHROPIC_AUTH_TOKEN`. Like any
  environment variable, it's visible to processes running as your user (for example
  `ps eww <pid>`), and Claude Code's own child processes (tools, hooks, MCP servers)
  inherit it. This is the same exposure as exporting the variable in your shell, but it
  stays limited to Claude Code sessions started through the wrapper.
- **TLS:** certificates are always verified against the macOS trust store. Plain `http://`
  is refused except for loopback addresses. URLs with embedded `user:pass@` are refused.
- **No redirects:** a redirect could forward the `Authorization` header to another host, so
  redirects are reported, not followed.
- **No inference during tests or `doctor`:** automated tests use a mock gateway, a mock
  `claude` and mock keys. `doctor` uses only metadata calls and empty-body probes.
- **Test-only hook:** debug builds accept `CLAUDE_LITELLM_DEBUG_TEST_KEY` to replace the
  Keychain in tests. It's compiled out of release builds (`#[cfg(debug_assertions)]`).
- **Files:** the config file is written atomically with mode `0600` in a `0700` directory.
  `.gitignore` excludes `config.json`, `.env*`, key files and local Claude settings.

## Uninstall

```bash
rm ~/.local/bin/claude-litellm
rm -r ~/.config/claude-litellm
security delete-generic-password -s claude-litellm -a litellm-api-key
```

Claude Code itself and its settings aren't affected. You can also delete the
discovery cache at `~/.claude/cache/gateway-models.json`. Claude Code recreates it.

## Known limitations

- **macOS only for credentials.** The code is structured for other platforms (the
  `CredentialStore` trait and `cfg`-gated `exec`), but Linux Secret Service and Windows
  Credential Manager backends aren't implemented. On other platforms, wrapper commands that
  need the key fail with a clear message.
- **Bearer authentication only.** The wrapper always uses `ANTHROPIC_AUTH_TOKEN`
  (`Authorization: Bearer`). A gateway that accepts only `x-api-key` would need a small
  change.
- **Settings files win.** If `~/.claude/settings.json`, a project `.claude/settings*.json`
  or managed settings set `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, `apiKeyHelper` and
  similar keys, Claude Code uses those over the wrapper's environment. `doctor` detects and
  reports this but doesn't change anything.
- **Discovery filter.** Claude Code's `/model` picker shows only ids containing
  `claude`/`anthropic`. Other gateway models work only with `--model`.
- **Background agents** hosted by Claude Code's supervisor may not inherit environment
  variables from the launching process. Use a settings file for gateways that background
  agents must always use. See the Claude Code docs on agent view.
- **Remote Control, voice dictation and claude.ai-only features** are unavailable in gateway
  sessions. This is a Claude Code limitation.
- **Keychain prompts after rebuilds**, because the binary's code signature changes.

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

`tests/cli.rs` runs the real debug binary against:

- a mock `claude` shell script that records its arguments, environment, working directory
  and PID, and exits with 42
- an in-process mock HTTP gateway on `127.0.0.1` that behaves like LiteLLM: model list,
  401 with an echoed key, 404, 500, redirects and non-JSON bodies
- mock keys supplied through the debug-only test hook

No real credentials, Keychain items or network services are used. CI
(`.github/workflows/ci.yml`) runs the same checks on macOS, plus lint and tests on Linux
for portability.
