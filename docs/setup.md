# Setup

## 1. Install

See the [README](../README.md#install). Check with `hyperwave --version`.

## 2. Connect a provider

Only Telegram exists today: follow [providers/telegram.md](providers/telegram.md). In short, create a bot with
@BotFather and make `HYPERWAVE_TELEGRAM_TOKEN` available:

| OS | Where the token goes |
| --- | --- |
| Windows | `setx HYPERWAVE_TELEGRAM_TOKEN "<token>"`. hyperwave also reads saved user variables, so terminals that were already open work too. |
| Linux, macOS | `~/.config/hyperwave/env` with `HYPERWAVE_TELEGRAM_TOKEN=<token>`, `chmod 600`. The systemd unit and the LaunchAgent read this file; export the variable in your shell profile too if you run commands that start the daemon from a terminal. |

Type the token yourself. Never paste it into a chat with an assistant.

## 3. Start the daemon at logon

```bash
hyperwave service install
```

| OS | What it creates |
| --- | --- |
| Windows | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\hyperwave` running `hyperwave daemon --detach` |
| Linux | `~/.config/systemd/user/hyperwave.service` (enabled; `Restart=on-failure`) |
| macOS | `~/Library/LaunchAgents/com.jmelosegui.hyperwave.plist` |

`hyperwave service uninstall` removes it and stops the daemon. `hyperwave service start|stop|status` control the
daemon without touching the logon entry. Agents started with `hyperwave stdio` also start the daemon on demand.

On Linux, user services stop when you log out unless lingering is enabled: `loginctl enable-linger $USER`.

## 4. Link your chat

Send `/start` to your bot. It answers "Linked. I will read and answer messages from this chat only." Check with
`hyperwave status`.

## 5. Connect agents

`hyperwave setup claude` or `hyperwave setup copilot`, then restart the agent. For other agents see
[clients.md](clients.md), or run `hyperwave setup --clients`.

## Data folder

| OS | Default |
| --- | --- |
| Windows | `%LOCALAPPDATA%\hyperwave` |
| Linux | `~/.local/share/hyperwave` |
| macOS | `~/Library/Application Support/hyperwave` |

Override with `HYPERWAVE_HOME` or `--home`. It holds:

- `hyperwave.db`: messages, read positions and provider state (SQLite)
- `api-key`: the local key HTTP clients send as `Authorization: Bearer <key>`
- `hyperwave.log`, `stdio.log`, `hook.log`: logs, rotated at 5 MB, 3 files kept, secrets redacted
- `daemon.lock`, `daemon.pid`: single-instance lock

## Port

The daemon listens on `127.0.0.1:8765`. Change it with `HYPERWAVE_PORT` (set it for the logon entry too: run
`hyperwave --port N service install`).

## Troubleshooting

| Symptom | What to do |
| --- | --- |
| `status` says the daemon is not running | `hyperwave daemon` in a terminal shows why it stops (for example the token is missing). |
| `no provider is enabled` | `HYPERWAVE_TELEGRAM_TOKEN` is not visible to the daemon: on Windows check `setx` worked (`reg query HKCU\Environment`); on Linux and macOS check `~/.config/hyperwave/env`. |
| `telegram: ... error: the bot token was rejected` | The token is wrong or was revoked: get a new one from @BotFather. |
| `another program is polling this bot` | Only one program can read a bot: stop the other one (or the other hyperwave on another machine). |
| The bot does not answer `/start` | Another chat is already linked: `hyperwave link telegram --reset`, then `/start` again. |
| More detail | `HYPERWAVE_LOG=debug hyperwave daemon` |
