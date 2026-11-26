# hyperwave

Talk to your AI agents from your phone.

hyperwave is a personal message bridge between you and your AI agents (Claude Code, GitHub Copilot CLI, VS Code,
Cursor and any other MCP client). You write to your own bot (Telegram for now) and your agents read your messages
and answer you, even while they are busy or idle. Several agents can listen at once, each gets every message once,
and nothing is lost while none of them is running.

The name comes from Asimov's Foundation, where the hyperwave carries messages across the galaxy. It is a sibling of
[Calvin](https://github.com/jmelosegui/calvin): Calvin helps you understand what your agents do, hyperwave lets you
talk to them.

## Why

AI agents now run long tasks on their own: refactors, test runs, migrations. But they still need you. They get
stuck on a question, need approval for something risky, or finish while you are away from the desk. Today that means
the agent waits in a terminal until you come back, and you don't know it is waiting.

hyperwave closes that gap. Your phone becomes a remote for the agents running on your machine:

- **Agents can reach you.** "Tests pass, PR is ready", "I need to drop a table, OK?", "Blocked on a missing key".
- **You can reach them.** Answer the question, change the plan, or start new work from wherever you are, and the
  agent picks it up mid-task or wakes up from idle.
- **It stays yours.** Only the chat you link can talk to your agents. Everything runs on your machine, listens on
  localhost only, and never writes your bot token to disk.
- **It is not tied to one app or one agent.** Telegram is the first provider, and more can be added without
  changing the agents' side. Any MCP client can connect, several at once, and each gets every message once.

There are one-off scripts that let a single agent send you a Telegram alert. hyperwave is the shared, durable piece
behind them: one background service, one link to your phone, any number of agents, and no lost messages.

## Install

Linux and macOS:

```bash
curl -fsSL https://raw.githubusercontent.com/jmelosegui/hyperwave/main/scripts/install.sh | bash
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/jmelosegui/hyperwave/main/scripts/install.ps1 | iex
```

Prereleases: add `-s -- --prerelease` to the bash pipe, or use
`& ([scriptblock]::Create((irm https://raw.githubusercontent.com/jmelosegui/hyperwave/main/scripts/install.ps1))) -Prerelease`.

The installers verify the release checksum, put `hyperwave` in `~/.hyperwave/bin` (Windows:
`%LOCALAPPDATA%\Programs\hyperwave`) and add it to your PATH. Set `HYPERWAVE_INSTALL_DIR` to choose another folder.

From source: `cargo install --git https://github.com/jmelosegui/hyperwave`.

## Update

```bash
hyperwave update              # install the newest release (restarts the daemon if it runs)
hyperwave update --check      # only tell me
hyperwave update --prerelease
```

hyperwave also tells you once a day, on stderr, when a newer release is out. Set `HYPERWAVE_NO_UPDATE_CHECK=1` to
turn that off.

## Quick start

1. Create a Telegram bot: talk to [@BotFather](https://t.me/BotFather), send `/newbot`, copy the token.
2. Give hyperwave the token:
   - Windows: `setx HYPERWAVE_TELEGRAM_TOKEN "123456:ABC..."` (no need to open a new terminal).
   - Linux and macOS: `mkdir -p ~/.config/hyperwave && echo 'HYPERWAVE_TELEGRAM_TOKEN=123456:ABC...' > ~/.config/hyperwave/env && chmod 600 ~/.config/hyperwave/env`
     (and `export` it in your shell profile if you also run the daemon from a terminal).
3. `hyperwave service install` starts the daemon now and at every logon (no administrator rights needed).
4. Send `/start` to your bot. It answers "Linked". Only that chat can talk to your agents.
5. `hyperwave status` should show `telegram: running, linked`.
6. Connect your agents:

   ```bash
   hyperwave setup claude     # Claude Code: MCP server, message hooks and skill
   hyperwave setup copilot    # GitHub Copilot CLI: MCP server, message hooks and skill
   ```

   Then restart the agent. Both are safe to run again; `--remove` undoes them, and `--no-hooks` and `--no-skill`
   leave those parts out. `hyperwave setup --clients` prints the configuration for other agents. See
   [docs/clients.md](docs/clients.md).
7. Start Claude Code with `hyperwave claude` (it takes the same arguments as `claude`). Your messages then reach the
   session right away, even while it waits for you. In Copilot CLI, ask the agent to listen for your messages.

## Usage

```text
hyperwave status                  is everything running and linked?
hyperwave send "Build finished"   message yourself (`-` reads stdin)
hyperwave peek                    count unread messages
hyperwave read                    print unread messages and mark them read
hyperwave wait --timeout 600      block until you write something (exit 2 on timeout)
hyperwave history -n 50           the last 50 messages in both directions
hyperwave hook                    agent hook: inject unread messages into the agent's context
hyperwave link telegram --reset   link a different chat
hyperwave service start|stop|status|install|uninstall
hyperwave setup [--clients]       setup steps
hyperwave setup claude|copilot    add hyperwave to Claude Code or Copilot CLI (--remove undoes it)
hyperwave claude [ARGS]           start Claude Code with your messages pushed into the session
```

Every command has `--help`. Agents get six MCP tools: `send`, `read`, `wait`, `peek`, `history` and `status`.

## How it works

A small daemon on `127.0.0.1:8765` is the only process that talks to Telegram. It stores your messages in SQLite and
serves MCP over Streamable HTTP (`/mcp`) and a REST API (`/api`) for the CLI and hooks, both protected by a local
API key. `hyperwave stdio` is a thin MCP proxy for agents that launch servers over stdio; it starts the daemon when
needed. Each agent has its own read position, so they never steal each other's messages.

Security: only the linked chat is heard (others are dropped and counted), the bot token is never written to disk or
logs, the server listens on localhost only and checks the `Host` header and the key on every request. See
[SPEC.md](SPEC.md) for the full design.

## Docs

- [docs/setup.md](docs/setup.md): setup, data folder, logs, troubleshooting
- [docs/clients.md](docs/clients.md): Claude Code, Copilot CLI, VS Code and HTTP clients; hooks, channels and the idle waker
- [docs/providers/telegram.md](docs/providers/telegram.md): the Telegram provider
- [docs/roadmap.md](docs/roadmap.md): plans for more providers, calvin integration and an agent skill

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Releases: push a `vX.Y.Z` tag (`vX.Y.Z-rc.1` for a prerelease). The release workflow builds Linux, macOS and
Windows on amd64 and arm64 and publishes the archives with `checksums.txt`.

## License

[MIT](LICENSE)
