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

Each adds the MCP server, the message hooks described below and the hyperwave skill to the agent's own files,
keeping everything else (the previous file is saved as `<file>.hyperwave.bak`). Run it again at any time; it
replaces its own entries.

| Option | Effect |
| --- | --- |
| `--client NAME` | Use another client name (default `claude-code` / `copilot`) |
| `--no-hooks` | No hooks |
| `--no-skill` | No skill |
| `--remove` | Take hyperwave out of the agent |

The skill (`skills/hyperwave/SKILL.md` in `~/.claude` or `~/.copilot`) teaches the agent when to message you, how
to ask and wait, how to write for a phone, to confirm risky actions, and how to listen while idle. Setup updates it
on every run. To keep your own edits, delete its marker line (`<!-- Written by hyperwave setup ... -->`); setup
then never touches it.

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

### While it is idle: channels

Start Claude Code through hyperwave:

```bash
hyperwave claude                 # any claude arguments work too: hyperwave claude --resume <id>
```

This runs `claude --dangerously-load-development-channels server:hyperwave` and tells the hyperwave MCP server to
push each new message into the session as a [channel](https://code.claude.com/docs/en/channels) event. Claude
reacts to your message right away, even when it is waiting for you, and answers with the `send` tool. Pushed
messages are marked read, so the hook does not repeat them.

Good to know:

- Claude Code shows a warning about development channels at every start; accept it. hyperwave is not on the
  channel allowlist, so this flag is the only way to load it.
- Channels work in interactive sessions with a claude.ai or Console login. They are off for Bedrock and Vertex,
  and claude.ai Team and Enterprise admins must allow them (`channelsEnabled`).
- A plain `claude` start keeps working as before (hooks only): hyperwave only pushes when started this way, so
  no message is lost to a session that cannot show it.

### Without channels: the waker

Ask the session to run this as a background command:

```bash
hyperwave wait --client claude-code --timeout 3000
```

Claude Code wakes the session when a background command exits, so your message wakes it within seconds. `wait`
does not mark messages read, so the session then calls the `read` tool and starts the waker again. The same loop
works in GitHub Copilot CLI (`--client copilot`), which has no channels. The hyperwave skill teaches this loop, so
saying "listen for my messages" is enough.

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
