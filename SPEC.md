# hyperwave: specification

A personal message bridge between one owner and any number of MCP clients (Claude Code, Copilot CLI, VS Code,
Claude Desktop, Cursor). The owner talks to their agents from a phone through a messaging **provider**; clients read
the owner's messages and write back. Messages reach a client within seconds, including when the client is idle.

The name comes from Asimov's Foundation series, where the hyperwave carries messages across the galaxy. It is a
sibling of Calvin (a tool for understanding what AI is doing): Calvin helps the owner understand the agents,
hyperwave lets the owner talk to them.

Version 1 ships one provider, **Telegram**. The core (store, cursors, MCP tools, REST API, CLI, hooks) does not know
which provider a message came from beyond a `provider` label, so further providers (Slack, Signal, Discord, email,
SMS) can be added without changing the core or the tools.

## Goals

- One owner. On each provider, exactly one owner channel (for Telegram: one private bot, one owner chat). Nobody
  else can talk to hyperwave or read from it.
- Provider-agnostic core: providers plug in behind one Rust trait.
- Any MCP client can use it: stdio for local clients, Streamable HTTP for the rest.
- Several clients at once without stealing each other's messages: each client has its own read position.
- Near-instant delivery: a client can block until the next message arrives, and Claude Code gets messages pushed
  into its context through a hook while it works.
- Nothing is lost while no client is running: the daemon keeps every message.
- Provider secrets (for Telegram, the bot token) are never written to disk, logged, returned by a tool or included in
  an error.

## Non-goals (version 1)

- Providers other than Telegram (the trait exists; only Telegram is implemented).
- Group chats and several owners.
- Files, photos and voice (text only; non-text messages are recorded as `[photo]`, `[voice]` and so on).
- A hosted service. Everything runs on the owner's own computer (Windows, macOS or Linux).

## Architecture

```
Telegram Bot API  <--long poll / sendMessage-->  +-------------------------------+
(future providers) <------------------------->   | hyperwave daemon (one/machine)|
                                                 |  providers/  (Provider trait) |
                                                 |  SQLite store (messages,      |
                                                 |    cursors, state)            |
                                                 |  HTTP on 127.0.0.1:8765       |
                                                 |    /mcp   Streamable HTTP MCP |
                                                 |    /api/  REST for CLI, hooks |
                                                 +-------------------------------+
     MCP clients (HTTP) ------------------------------------^
     MCP clients (stdio) --> hyperwave stdio (thin proxy to the daemon's /mcp)
     Claude Code hooks   --> hyperwave peek / wait / hook
```

- **daemon**: the only process that talks to providers. It runs each enabled provider's receive loop, stores every
  message from the owner channel, and serves the MCP endpoint and the REST API. It runs at logon
  (`hyperwave service install`: the per-user Run key on Windows, a systemd user unit on Linux, a LaunchAgent on
  macOS; none need administrator rights).
- **stdio proxy**: a stdio MCP server for clients that only speak stdio. It forwards every JSON-RPC request to the
  daemon's `/mcp` and passes back the answers. If the daemon is not running, it starts it (detached) and retries for
  up to 10 s.
- **CLI**: commands for people, scripts and hooks (`status`, `send`, `peek`, `read`, `wait`, `history`, `hook`,
  `link`, `service`, `setup`, `update`).

## Providers

A provider connects hyperwave to one messaging service. Each provider implements:

```rust
#[async_trait]
pub trait Provider: Send + Sync {
    /// Stable short id, stored with every message: "telegram".
    fn id(&self) -> &'static str;
    /// Secrets that redact() must remove from every log line, error and tool result.
    fn secrets(&self) -> Vec<String>;
    /// Receive loop. Stores owner messages through `sink` and returns only on shutdown or a fatal error
    /// (for example a bad token). Handles its own linking, backoff and resume position (kept in `state`).
    async fn run(&self, sink: InboundSink, shutdown: CancellationToken) -> Result<(), ProviderError>;
    /// Sends plain text to the owner channel, split to the provider's size limit.
    async fn send(&self, text: &str) -> Result<SentRef, ProviderError>;
    /// Health for `status`: linked, last receive time, error state, messages dropped from strangers.
    fn status(&self) -> ProviderStatus;
    /// Unlinks the owner channel so the next link request links again (`hyperwave link <id> --reset`).
    async fn reset_link(&self) -> Result<(), ProviderError>;
}
```

- A provider is enabled when its required environment variables are present (Telegram: `HYPERWAVE_TELEGRAM_TOKEN`). The
  daemon refuses to start with no provider enabled.
- `InboundSink::store(external_id, text, sent_at)` writes the message with the provider id and returns once it is
  committed. Providers advance their resume position (for example the Telegram offset) only after that.
- **Outgoing routing.** `send` goes to the provider the owner last wrote from; if the owner has not written yet, to
  the first enabled provider. A client may pass an explicit `provider`.
- Provider-specific state lives in `state` under keys prefixed with the provider id (`telegram.offset`,
  `telegram.chat_id`, `telegram.dropped_count`).

### Telegram provider (version 1)

- Long-polls `getUpdates` with `timeout=50`, `allowed_updates=["message"]`.
- **Linking.** When `HYPERWAVE_TELEGRAM_CHAT_ID` is missing, the first chat that sends `/start` is linked and saved as
  `telegram.chat_id`. The bot answers "Linked. I will read and answer messages from this chat only." `/start` after
  linking is ignored. Other `/commands` are stored as ordinary messages. Relinking needs
  `hyperwave link telegram --reset` run locally.
- Messages from any other chat are dropped and not stored; only their count appears in `status`.
- Backoff on network errors: 1, 2, 5, 10, 30 s, and it keeps going. HTTP 401 (bad token): stops polling and reports it
  in `status`. HTTP 409 (another `getUpdates` consumer, for example a webhook): reports it in `status` and retries
  every 60 s.
- Outgoing text is plain (no parse mode), split into chunks of at most 4000 characters (Telegram's limit is 4096).
- Secrets for redaction: the token, plus anything matching `\d+:[A-Za-z0-9_-]{30,}`.

## Technology

Rust, stable toolchain (1.89 or newer), edition 2024. One binary, `hyperwave` (`hyperwave.exe` on Windows), with
subcommands, so there is one thing to install and version. Builds for Windows, macOS and Linux on x86_64 and arm64.

```
hyperwave daemon            # the daemon
hyperwave stdio --client X  # the stdio MCP proxy (--channel: push messages as Claude Code channel events)
hyperwave claude [ARGS]     # starts Claude Code with hyperwave loaded as a channel
hyperwave <cli command>     # status, send, peek, read, wait, history, hook, link, service, setup, update
```

Crates:

| Need | Crate |
| --- | --- |
| Async runtime | `tokio` (full), `tokio-util` (`CancellationToken`) |
| Async trait | `async-trait` (or native async fn in traits if object safety allows) |
| MCP server, stdio and Streamable HTTP | `rmcp` (the official Rust MCP SDK) with the `server`, `transport-io` and `transport-streamable-http-server` features |
| HTTP server for `/mcp` and `/api` | `axum` (rmcp's HTTP transport mounts on it) |
| Provider HTTP calls | `reqwest` with `rustls` and `json`, no default features (no OpenSSL) |
| Store | `rusqlite` with the `bundled` feature (no system SQLite needed) |
| JSON | `serde`, `serde_json` |
| CLI | `clap` (derive, env, wrap_help) |
| Errors | `thiserror` in the library, `anyhow` at the edges |
| Logging | `tracing`, `tracing-subscriber`, with a size-rotating, redacting file writer |
| Time | `chrono` |
| Single instance lock | `std::fs::File::try_lock` |
| Data folder | `dirs` (`data_local_dir`) |
| Tests | `cargo test`, `tokio::test`, `wiremock` for the fake Telegram API, `tempfile` for the store, `assert_cmd` for the CLI |

Lint and format: `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` must pass. No `unsafe`
(`#![forbid(unsafe_code)]`).

Layout (one crate, a library plus the binary, so the tests can use the library directly):

```
src/
  main.rs              entry point, calls cli::main
  lib.rs
  version.rs           version string (HYPERWAVE_VERSION at release build time)
  logging.rs           rotating, redacting log files
  daemon.rs            daemon startup: lock, providers, store, HTTP server
  hub.rs               operations shared by the MCP tools and the REST API
  client.rs            REST client for the CLI, hooks and stdio proxy; starts the daemon detached
  config.rs            environment, data folder, api key, enabled providers
  redact.rs            secret redaction, used by every log line and error
  store.rs             SQLite: messages, cursors, state; new-message notifications
  router.rs            starts providers, routes outgoing messages
  providers/
    mod.rs             Provider trait, InboundSink, ProviderStatus, ProviderError
    telegram.rs        Telegram Bot API client, long poll loop, linking, backoff
  mcp.rs               the MCP tools (rmcp tool router), shared by HTTP and stdio
  http.rs              axum router: /mcp, /api/*, bearer key and Host checks
  stdio.rs             stdio proxy to the daemon's /mcp, starts the daemon if needed
  cli.rs               clap commands and their output
  agents.rs            `setup claude|copilot`: idempotent edits of the agents' MCP and hook config files
  service.rs           logon start: Run key (Windows), systemd user unit (Linux), LaunchAgent (macOS)
  update.rs            daily update notice and `hyperwave update` (runs the installer script)
tests/                 integration tests (fake provider, wiremock Telegram, end-to-end through the binary)
docs/                  setup.md, clients.md, providers/telegram.md
scripts/               install.sh (Linux, macOS) and install.ps1 (Windows)
.github/workflows/     ci.yml, release.yml (tag v*.*.* builds and publishes)
Cargo.toml, README.md, LICENSE
```

The stdio proxy forwards JSON-RPC to the daemon rather than opening the store itself, so there is always exactly one
process talking to each provider and one writer to SQLite.

## Configuration

Everything comes from environment variables; nothing secret is written to disk.

| Variable | Required | Meaning |
| --- | --- | --- |
| `HYPERWAVE_PORT` | no | HTTP port on 127.0.0.1, default `8765`. |
| `HYPERWAVE_HOME` | no | Data folder (store, logs, local API key). Default `%LOCALAPPDATA%\hyperwave` on Windows, `~/.local/share/hyperwave` on Linux, `~/Library/Application Support/hyperwave` on macOS. |
| `HYPERWAVE_LOG` | no | Log level (`info` by default). |
| `HYPERWAVE_NO_UPDATE_CHECK` | no | Set to turn off the daily update notice. |
| `HYPERWAVE_CHANNEL` | no | Same as `stdio --channel`. `hyperwave claude` sets it for the `hyperwave stdio` that Claude Code starts. |
| `HYPERWAVE_TELEGRAM_TOKEN` | for Telegram | The bot token from @BotFather. Enables the Telegram provider. On Windows set it with `setx`; on Linux and macOS put it in `~/.config/hyperwave/env` (mode 600), which the logon service reads. |
| `HYPERWAVE_TELEGRAM_CHAT_ID` | no | The owner chat id. When missing, the first chat that sends `/start` is linked. |
| `HYPERWAVE_TELEGRAM_API_BASE` | no | Bot API base URL, for tests. |

`--home` and `--port` override `HYPERWAVE_HOME` and `HYPERWAVE_PORT` on every command.

Every variable starts with `HYPERWAVE_`, so hyperwave never picks up settings meant for another tool (another bot's
`TELEGRAM_BOT_TOKEN`, for example, which would make two programs poll one bot). Provider variables are
`HYPERWAVE_<PROVIDER>_<SETTING>` (`HYPERWAVE_TELEGRAM_TOKEN`, later `HYPERWAVE_SLACK_TOKEN` and so on); a provider is
enabled when its required variables are set, and several can be enabled at once.

A random local API key is generated on first start and saved in `HYPERWAVE_HOME/api-key` (in the owner's profile on
Windows, mode 600 on Linux and macOS). HTTP callers must send it as `Authorization: Bearer <key>`. This protects the daemon from
other local processes and from web pages making requests to localhost.

## Security

- **One owner channel per provider.** Messages from anyone else are dropped and not stored; only their count appears
  in `status`. Linking happens only while nothing is linked; relinking needs a local `hyperwave link <provider>
  --reset`.
- **Secret hygiene.** Provider secrets appear only in requests to the provider's API. Every log line and every error
  message passes through `redact()`, which removes the secrets that every enabled provider registers (replaced by
  `<secret>`). Tested.
- **Localhost only.** The HTTP server binds to `127.0.0.1`, never `0.0.0.0`. It rejects requests whose `Host` header is
  not `127.0.0.1:<port>` or `localhost:<port>` (DNS rebinding) and requires the bearer key on every route.
- **Untrusted text.** Message text is data. Tool results label it as the owner's message, and the hook output wraps it
  in a clearly delimited block. Nothing in hyperwave executes message content.
- **Size limits.** Outgoing text is split to each provider's limit. Incoming text is stored as is up to 16 KB per
  message, truncated beyond.

## Data model (SQLite)

```
messages(id INTEGER PRIMARY KEY, provider TEXT NOT NULL, external_id TEXT NULL,
         direction TEXT CHECK(direction IN ('in','out')), text TEXT, sent_at TEXT, client TEXT NULL,
         UNIQUE(provider, external_id))
cursors(client TEXT PRIMARY KEY, last_read_id INTEGER NOT NULL DEFAULT 0, updated_at TEXT)
state(key TEXT PRIMARY KEY, value TEXT)      -- provider-prefixed keys: telegram.offset, telegram.chat_id, ...
```

- `messages.id` is hyperwave's own sequence across all providers; clients see it as `id`.
- `external_id` is the provider's id for an incoming message (Telegram: `update_id`), so a replayed batch never
  creates duplicates.
- `direction = 'out'` rows record what clients sent, with the sending client's name and the provider used.
- A provider's resume position is advanced only after the batch is stored, so a crash never loses a message.

## Client identity and cursors

Every MCP call carries a client name:
- HTTP: the `X-Client` header, or the MCP `clientInfo.name` from `initialize` when the header is missing.
- stdio: `--client <name>` on the command line (for example `claude-code`, `copilot`), else `clientInfo.name`.

Each client has its own cursor over all providers. Reading moves only the caller's cursor. A new client starts at the
latest message (it does not replay history) unless it calls `history`.

## MCP tools

The MCP server is named `hyperwave`; clients namespace its tools (for example `mcp__hyperwave__send` in Claude
Code), so tool names are short.

| Tool | Input | Result |
| --- | --- | --- |
| `send` | `text` (string, required), `provider` (optional) | `{ sent: true, id, provider }`. Sends to the owner (routing rule above); records an `out` row. |
| `read` | `limit` (int, default 20) | The caller's unread owner messages, oldest first: `[{ id, at, provider, text }]`. Moves the caller's cursor past them. |
| `wait` | `timeoutSeconds` (int, default 50, max 300) | Blocks until the caller has an unread message or the timeout passes; returns like `read` (empty on timeout). |
| `peek` | none | `{ unread, latestAt }` for the caller, without moving the cursor. |
| `history` | `limit` (int, default 20), `beforeId` (optional) | Recent messages both ways, without moving the cursor. |
| `status` | none | `{ daemonUptime, unread, providers: [{ id, linked, lastReceiveAt, error, droppedFromStrangers }] }`. Never includes secrets or owner ids. |

Tool descriptions should say plainly that the text comes from the owner's phone, so a client treats it as the
owner's words and still uses judgment.

## REST API (for the CLI and hooks)

All routes need the bearer key and take `?client=<name>`.

- `GET /api/peek` returns `{ unread, latestAt }`.
- `GET /api/read?limit=20` returns unread messages and moves the cursor.
- `GET /api/wait?timeout=50` long-polls like `wait`.
- `GET /api/wait?timeout=50&consume=false` waits without consuming (used by `hyperwave wait`).
- `GET /api/history?limit=20&beforeId=N` returns both directions, oldest first.
- `POST /api/send` with `{ "text": "...", "provider": "telegram" }` (`provider` optional).
- `GET /api/status`.
- `POST /api/link/reset?provider=telegram` unlinks the owner channel.
- `POST /api/shutdown` stops the daemon (used by `hyperwave service stop`).

`read` also accepts `maxChars` (the hook uses it to stay under Claude Code's context limit). Errors are
`{ "error": "..." }` with 400, 401, 403, 409 (not linked), 502 (provider failure) or 500.

## CLI

```
hyperwave status [--json]                     # exit 3 when the daemon is not running
hyperwave send "text" [--provider telegram]   # as client "cli"; `-` reads the text from stdin
hyperwave peek  --client claude-code          # prints unread count, exit 0
hyperwave read  --client claude-code          # prints and consumes unread messages
hyperwave wait  --client claude-code --timeout 3000
                                              # blocks until a message arrives, prints it WITHOUT consuming it,
                                              # exits 0; exits 2 on timeout. Used as a background waker.
hyperwave hook  --client claude-code          # for agent hooks, see below (--format claude|copilot|plain)
hyperwave history [-n 50] [--before ID]       # both directions
hyperwave link telegram --reset               # unlink so the next /start links again
hyperwave service install | uninstall         # start the daemon at logon (and now) / stop doing so
hyperwave service start | stop | status       # control the background daemon
hyperwave setup [--clients]                   # setup steps for providers and MCP clients
hyperwave setup claude | copilot [--client NAME] [--no-hooks] [--no-skill] [--remove]
                                              # add (or remove) the MCP server, hooks and skill in the agent's config
hyperwave claude [CLAUDE ARGS]                # run Claude Code with hyperwave as a channel (see below)
hyperwave update [--prerelease] [--check] [--force]
```

Every command has `--help` with examples; `--json` gives machine-readable output where it makes sense. Commands that
need the daemon start it when it is not running (except `status`, `hook` and `service stop|status`).

## Install and update

Releases are built by `.github/workflows/release.yml` when a `vX.Y.Z` tag is pushed (a tag with `-` is a
prerelease). Each target produces `hyperwave_<version>_<os>_<arch>.tar.gz` (`.zip` on Windows) with the binary,
`LICENSE` and `README.md`, plus one `checksums.txt` (SHA-256). Targets: linux, darwin and windows on amd64 and arm64.

The installers follow git-sweep's:

- `curl -fsSL https://raw.githubusercontent.com/jmelosegui/hyperwave/main/scripts/install.sh | bash`
  installs to `~/.hyperwave/bin` and adds it to the shell's PATH.
- `irm https://raw.githubusercontent.com/jmelosegui/hyperwave/main/scripts/install.ps1 | iex` installs to
  `%LOCALAPPDATA%\Programs\hyperwave` and adds it to the user PATH.
- `--prerelease` / `-Prerelease` picks the newest release including prereleases. `HYPERWAVE_INSTALL_DIR`,
  `HYPERWAVE_VERSION_TAG` and `HYPERWAVE_DOWNLOAD_BASE` override the folder, the tag and the download location.
- Both verify the checksum, replace a binary that is in use safely (rename aside on Windows, rename over on Unix),
  and restart the daemon when it was running.

`hyperwave update` asks GitHub for the newest release and, when it is newer, runs the installer for this platform
with the resolved tag and the current binary's folder. Interactive commands print a one-line notice on stderr when a
newer release exists (checked at most once a day, never for development builds, off with
`HYPERWAVE_NO_UPDATE_CHECK`).

## Instant delivery in Claude Code

Two parts, both documented in `docs/clients.md` with copy-paste config.

1. **While Claude Code is working: a hook.** `hyperwave hook --client claude-code` reads the hook event JSON on
   stdin. If the client has unread messages, it consumes them and prints hook output JSON that adds them to the
   model's context:

   ```json
   { "hookSpecificOutput": { "hookEventName": "PostToolUse",
       "additionalContext": "Messages from the owner via hyperwave (newest last):\n[2026-11-25 19:02 telegram] can you also ..." } }
   ```

   With nothing unread it prints nothing and exits 0 within 200 ms (it must never slow a tool call down; on any
   error it exits 0 silently and logs to the data folder). Register it for `PostToolUse` and `UserPromptSubmit`
   in `~/.claude/settings.json`:

   ```json
   { "hooks": {
       "PostToolUse": [ { "matcher": "*", "hooks": [ { "type": "command", "command": "hyperwave hook --client claude-code" } ] } ],
       "UserPromptSubmit": [ { "hooks": [ { "type": "command", "command": "hyperwave hook --client claude-code" } ] } ] } }
   ```

   The exact hook output schema must be checked against the current Claude Code hooks documentation when building.

2. **While Claude Code is idle: a channel.** `hyperwave claude [ARGS]` starts the daemon if needed and runs
   `claude --dangerously-load-development-channels server:hyperwave ARGS` with `HYPERWAVE_CHANNEL=1`, so the
   `hyperwave stdio` that Claude Code launches runs in channel mode. In channel mode the proxy:
   - adds `experimental: {"claude/channel": {}}` to the `initialize` result and appends channel instructions;
   - answers `server/discover` with `-32601`, because Claude Code skips channels on the stateless protocol and falls
     back to `initialize` when discovery fails;
   - after `notifications/initialized`, loops on `GET /api/wait` (consuming, up to 20 messages, 300 s) and writes
     one `notifications/claude/channel` notification per message: `{content: text, meta: {provider, message_id,
     sent_at}}`. Errors back off from 1 to 30 seconds and restart the daemon when it is gone.

   Channel mode is opt-in because Claude Code silently drops channel events from a server it did not load as a
   channel; consuming then would lose the message. A dialog warns about development channels at each start.
   Channels need an interactive session and a first-party login, and a claude.ai Team or Enterprise org must allow
   them (`channelsEnabled`).

3. **Without channels: a waker.** The session runs `hyperwave wait --client claude-code --timeout 3000` as a
   background command. Claude Code wakes the session when a background command exits, so a message arriving at any
   time wakes it within seconds. The session then reads the message with `read` and starts the waker again. `wait`
   does not consume, so the message is still there for `read`. Copilot CLI, which has no channels, uses this.

Other clients use `wait` or poll `read`; `docs/clients.md` shows their MCP config:
- Claude Code: `claude mcp add --scope user hyperwave -- hyperwave stdio --client claude-code`
- Copilot CLI: an entry named `hyperwave` in `~/.copilot/mcp-config.json` running `hyperwave stdio --client copilot`
- HTTP clients: `http://127.0.0.1:8765/mcp` with the bearer header.

## Agent setup commands

`hyperwave setup claude` and `hyperwave setup copilot` write the configuration above for the user:

| Agent | MCP server | Hooks |
| --- | --- | --- |
| Claude Code | `mcpServers.hyperwave` in `~/.claude.json` (`type: stdio`) | `PostToolUse` (matcher `*`) and `UserPromptSubmit` in `~/.claude/settings.json`; both files in `$CLAUDE_CONFIG_DIR` when set |
| Copilot CLI | `mcpServers.hyperwave` in `$COPILOT_HOME/mcp-config.json` (`type: local`, default `~/.copilot`) | `postToolUse` and `userPromptSubmitted` in `$COPILOT_HOME/settings.json`, running `hook --format copilot`, which prints `{"additionalContext": ...}` |

- Idempotent: hyperwave's server entry is replaced, and every existing hyperwave hook (a command that runs
  `hyperwave [--home X] [--port N] hook`) is removed before the new ones are added. Other keys keep their order
  (`serde_json` `preserve_order`).
- The command is `hyperwave` when the `hyperwave` on PATH is the running binary, otherwise its absolute path
  (quoted for the shell; Copilot hooks then get separate `bash` and `powershell` commands). Non-default
  `--home`/`--port` are passed on so the agent reaches the same daemon.
- A missing or empty file counts as `{}`. A file that is not valid JSON (comments included) is left untouched and
  the command fails. Writes are atomic (temp file and rename) and keep the previous file as `<file>.hyperwave.bak`.
- `--client NAME` changes the client name (defaults `claude-code` and `copilot`), `--no-hooks` writes only the MCP
  server (and removes hyperwave hooks), `--remove` removes both, dropping hook groups and events it leaves empty.
- The output lists each file as `updated` or `unchanged`, then tells the user to restart the agent.
- The skill: `assets/SKILL.md`, embedded with `include_str!`, is written to `skills/hyperwave/SKILL.md` in the
  Claude config folder (`~/.claude` or `$CLAUDE_CONFIG_DIR`) or in `$COPILOT_HOME` (`~/.copilot`). The listener
  command in it is rendered for the client name, `--home`/`--port` and the executable path (bash and PowerShell
  forms when hyperwave is not on PATH). A marker comment line marks the file as hyperwave's: setup replaces it on
  every run and `--remove`/`--no-skill` delete it. Without the marker (the owner removed it to keep edits) the
  file is never replaced or deleted.

## Owner setup (docs/setup.md and docs/providers/telegram.md)

1. In Telegram, message @BotFather, send `/newbot`, choose a name and a username.
2. Windows: `setx HYPERWAVE_TELEGRAM_TOKEN "<token>"` (hyperwave also reads saved user variables from `HKCU\Environment`, so terminals opened before `setx` work too; `HYPERWAVE_IGNORE_USER_ENV` turns that off). Linux and macOS: put
   `HYPERWAVE_TELEGRAM_TOKEN=<token>` in `~/.config/hyperwave/env` (mode 600). The token is typed by the owner, never
   pasted into a chat with an assistant.
3. Install with the one-line installer (or `cargo install --path .` from the repo), then `hyperwave service install`
   and `hyperwave status`.
4. Send `/start` to the bot. The bot answers "Linked. I will read and answer messages from this chat only."
5. Add the client configs from `docs/clients.md`.

## Behavior details

- Only one daemon per data folder: a lock file plus `daemon.pid`; a second daemon prints a clear message and exits 0
  (so a service manager does not restart it in a loop).
- With no provider configured, the daemon exits with an error that explains how to set `HYPERWAVE_TELEGRAM_TOKEN`.
- A provider that stops with a fatal error (for example a bad Telegram token) is reported in `status`; the daemon and
  the other providers keep running.
- Log file `HYPERWAVE_HOME/hyperwave.log` (the stdio proxy writes `stdio.log`, the hook `hook.log`), rotated at
  5 MB, keeping 3 files, every line redacted.

## Tests (cargo test)

Use a fake in-memory provider for core tests, `wiremock` as the fake Telegram API, and a `tempfile` SQLite store.

Core (fake provider):
- Two clients each read every message once; one client reading does not move the other's cursor; a new client
  starts at the latest message.
- `wait` returns as soon as a message is stored (no fixed sleeps in the test: resolve on the store event) and returns
  empty on timeout (tokio::time::pause and advance).
- `wait` in the CLI does not consume; `read` consumes.
- Messages carry their provider id; outgoing routing picks the provider the owner last wrote from, and an explicit
  `provider` overrides it.
- A provider that fails fatally shows in `status` without stopping the daemon.
- `redact()` removes every registered provider secret from errors, logs and tool results.
- HTTP: requests without the bearer key get 401; a foreign `Host` header gets 403; the server listens on 127.0.0.1 only.
- The hook command prints nothing and exits 0 when nothing is unread, and prints valid hook JSON when something is.
- The stdio proxy starts the daemon when it is not running.
- In channel mode the proxy declines `server/discover`, declares `claude/channel`, and pushes a new owner message
  as `notifications/claude/channel`, marking it read.

Telegram provider (wiremock):
- Linking: the first `/start` links and answers; later `/start` from another chat is dropped; `HYPERWAVE_TELEGRAM_CHAT_ID`
  overrides linking.
- Other chats are never stored or returned.
- The offset is committed only after storing; a simulated crash between fetch and store replays the batch with no
  duplicates (`UNIQUE(provider, external_id)`).
- The token is redacted, including inside the URL of a reqwest error.
- Long outgoing text is split at 4000 characters.
- 401 stops the provider and shows in `status`; 409 shows in `status` and retries.

## Acceptance

- From the phone, a Telegram message reaches an idle Claude Code session within 5 seconds (channel or waker) and a
  busy one at its next tool call (hook).
- Claude Code and Copilot CLI connected at the same time each receive every message once.
- Restarting the PC loses no message sent while it was off (Telegram keeps undelivered updates for 24 hours; the
  daemon picks them up at logon).
- Searching the data folder and the logs for the token finds nothing.
- Adding a second provider needs a new file under `src/providers/` and a line in `config.rs`, with no change to the
  store schema, tools, REST API or CLI.
