# Connecting agents

Every agent should use its own `--client` name: each name has its own read position, so two agents both receive
every message once. A new client name starts at the latest message (it does not replay old history; use
`history` for that).

Tools: `send`, `read`, `wait`, `peek`, `history`, `status`.

## The quick way

```bash
hyperwave setup claude     # Claude Code
hyperwave setup copilot    # GitHub Copilot CLI
```

Each adds the MCP server and the message hooks described below to the agent's own files, keeping everything else
(the previous file is saved as `<file>.hyperwave.bak`). Run it again at any time; it replaces its own entries.

| Option | Effect |
| --- | --- |
| `--client NAME` | Use another client name (default `claude-code` / `copilot`) |
| `--no-hooks` | Only the MCP server |
| `--remove` | Take hyperwave out of the agent |

Restart the agent afterwards. The sections below show what gets written, for doing it by hand.

## Claude Code

```bash
claude mcp add --scope user hyperwave -- hyperwave stdio --client claude-code
```

### While it works: a hook

The hook adds your unread messages to the model's context at every tool call and prompt. It prints nothing when
there is nothing new (about 20 ms) and never fails the agent. Use the same `--client` name as the MCP server so a
message is delivered once. In `~/.claude/settings.json`:

```json
{
  "hooks": {
    "PostToolUse": [
      { "matcher": "*", "hooks": [ { "type": "command", "command": "hyperwave hook --client claude-code" } ] }
    ],
    "UserPromptSubmit": [
      { "hooks": [ { "type": "command", "command": "hyperwave hook --client claude-code" } ] }
    ]
  }
}
```

### While it is idle: the waker

Ask the session to run this as a background command:

```bash
hyperwave wait --client claude-code --timeout 3000
```

Claude Code wakes the session when a background command exits, so your message wakes it within seconds. `wait`
does not mark messages read, so the session then calls the `read` tool and starts the waker again.

## GitHub Copilot CLI

`~/.copilot/mcp-config.json`:

```json
{
  "mcpServers": {
    "hyperwave": {
      "type": "local",
      "command": "hyperwave",
      "args": ["stdio", "--client", "copilot"],
      "tools": ["*"]
    }
  }
}
```

Hooks, in `~/.copilot/settings.json` (Copilot expects `--format copilot`):

```json
{
  "hooks": {
    "postToolUse": [ { "type": "command", "command": "hyperwave hook --client copilot --format copilot", "timeoutSec": 10 } ],
    "userPromptSubmitted": [ { "type": "command", "command": "hyperwave hook --client copilot --format copilot", "timeoutSec": 10 } ]
  }
}
```

## VS Code

`.vscode/mcp.json` (or the user configuration):

```json
{
  "servers": {
    "hyperwave": { "type": "stdio", "command": "hyperwave", "args": ["stdio", "--client", "vscode"] }
  }
}
```

## Claude Desktop, Cursor and other stdio clients

Command `hyperwave`, arguments `stdio --client <name>`.

## HTTP clients

- URL: `http://127.0.0.1:8765/mcp` (Streamable HTTP)
- Header `Authorization: Bearer <contents of the api-key file in the data folder>`
- Optional header `X-Client: <name>` (otherwise the client's MCP name is used)

The REST API for scripts is under `/api` with the same key: `GET /api/peek|read|wait|history|status`,
`POST /api/send`. See [SPEC.md](../SPEC.md#rest-api-for-the-cli-and-hooks).

## Scripts

```bash
make test && hyperwave send "tests passed" || hyperwave send "tests failed"
hyperwave wait --timeout 3600 --json | jq -r '.messages[].text'
```
