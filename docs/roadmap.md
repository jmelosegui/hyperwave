# Roadmap

Four plans: publishing to winget, adding more providers, integrating with
[calvin](https://github.com/jmelosegui/calvin), and an agent skill. They are independent;
winget is the smallest and unblocks Windows users first.

Status keys: **todo**, **doing**, **done**.

---

## 1. winget

**Goal:** `winget install jmelosegui.hyperwave` works, and every stable release reaches winget
without manual steps.

**Where we are:** `release.yml` already has a `winget` job (winget-releaser, stable tags only,
`hyperwave_<version>_windows_<arch>.zip`). It can only *update* an existing package, so the
first version must be submitted by hand.

### Steps

| # | Step | Who | Status |
|---|---|---|---|
| 1 | Publish the repo and tag `v0.1.0`, so the release zips exist. | owner | todo |
| 2 | Make sure `jmelosegui/winget-pkgs` (a fork of `microsoft/winget-pkgs`) exists. git-sweep already uses it. | owner | todo |
| 3 | Create a classic PAT with `public_repo` scope and add it to the repo as the `WINGET_TOKEN` secret. | owner | todo |
| 4 | Until step 5 is merged, the `winget` job fails on release. Mark it `continue-on-error: true`, or skip it with a repo variable (`if: vars.WINGET_ENABLED == 'true'`). | code | todo |
| 5 | First submission by hand (below). Moderation takes a few days. | owner | todo |
| 6 | After it merges, set `WINGET_ENABLED=true`. From the next stable tag on, the job opens the PR. | owner | todo |
| 7 | Make `hyperwave update` winget-aware (below). | code | todo |
| 8 | Add `winget install jmelosegui.hyperwave` / `winget upgrade` to README and docs/setup.md. | code | todo |

### First submission

```powershell
winget install Microsoft.WingetCreate
wingetcreate new `
  https://github.com/jmelosegui/hyperwave/releases/download/v0.1.0/hyperwave_0.1.0_windows_amd64.zip `
  https://github.com/jmelosegui/hyperwave/releases/download/v0.1.0/hyperwave_0.1.0_windows_arm64.zip
```

Answer the prompts with:

- PackageIdentifier `jmelosegui.hyperwave`, Publisher `jmelosegui`, License `MIT`
- InstallerType `zip`, NestedInstallerType `portable`
- NestedInstallerFiles: `RelativeFilePath: hyperwave.exe`, `PortableCommandAlias: hyperwave`
- ShortDescription: "A message bridge between your phone and your AI agents"

Validate with `winget validate <manifest folder>` and `winget install --manifest <folder>`
in Windows Sandbox, then submit with `wingetcreate submit <folder>`.

### `hyperwave update` and winget

winget records the version it installed. If `hyperwave update` replaces the exe in place,
`winget upgrade` and `winget list` report the wrong version. Plan:

- Detect a winget install: the exe lives under `%LOCALAPPDATA%\Microsoft\WinGet\Packages\jmelosegui.hyperwave_*`,
  or is reached through the `%LOCALAPPDATA%\Microsoft\WinGet\Links` alias.
- In that case `update` prints `installed with winget: run  winget upgrade jmelosegui.hyperwave`
  and exits 0. `update --check` and the daily notice say the same.
- `service install` must point the logon entry at the stable `Links\hyperwave.exe`, not the
  versioned package folder, so it survives upgrades.
- Test with a fake path layout (no real winget needed).

---

## 2. More providers

**Goal:** talk to your agents from the app you already use, with more than one provider
enabled at a time.

**Where we are:** the `Provider` trait (`src/providers/mod.rs`) already covers receive, send,
status, linking and secrets. The router sends replies to the provider you last wrote from.
Every message records its provider. What is still Telegram-specific is the wiring in
`daemon.rs` (`providers_from_env`, `any_provider_configured`, `no_provider_message`), the
setup help and the docs.

### Phase A: make adding a provider a one-file change

- **Registry.** Each provider module exports one `ProviderSpec { id, env_vars, from_env, setup_help }`.
  `daemon.rs` iterates over a static list instead of naming Telegram.
- **Messages.** `no_provider_message` and `hyperwave setup` list every provider and the
  variables that enable it.
- **Selection.** Each provider is enabled by its own `HYPERWAVE_<PROVIDER>_*` variables.
  `HYPERWAVE_PROVIDERS=telegram,discord` (optional) limits which enabled ones start.
- **Contract tests.** Shared tests that run against every provider with a fake server:
  linking, stranger messages dropped, chunking at the size limit, resume after restart, and
  backoff on transient errors. tests/telegram.rs becomes the first user.
- **Cargo features.** One feature per provider (all on by default), so heavy dependencies
  such as WebSocket or IMAP can be left out of custom builds.
- **Docs.** `docs/providers/<id>.md` per provider, using telegram.md as the template.

### Phase B: providers, in order

| Order | Provider | How it receives | Linking | Why this order |
|---|---|---|---|---|
| 1 | **ntfy** (ntfy.sh or self-hosted) | HTTP JSON stream on a topic | secret topic name plus optional access token | Smallest: plain HTTP, no account needed, self-hostable. Proves the registry. |
| 2 | **Discord** | Gateway WebSocket, DM with the bot | owner DMs `/start`, like Telegram | Popular with developers; same bot model as Telegram. |
| 3 | **Slack** | Socket Mode WebSocket (no public URL) | owner DMs the app | Work use; needs an app token and a bot token. |
| 4 | **Matrix** | `/sync` long poll | invite the bot to a room | Self-hostable. Unencrypted rooms first; E2EE later. |
| 5 | **Email** | IMAP IDLE plus SMTP | allowed sender address | Works everywhere; slow; heaviest dependencies. |

Not planned: WhatsApp (Business API needs a verified business and paid templates) and
Signal (no official bot API; would need `signal-cli`). Revisit if there is demand.

### Checklist for each new provider

1. A `src/providers/<id>.rs` implementing `Provider`, plus its `ProviderSpec`.
2. `HYPERWAVE_<ID>_*` variables, read through `config::env_var` so the Windows fallback works.
3. Secrets and secret patterns registered for redaction.
4. Only the linked owner is heard; strangers are counted in `dropped_from_strangers`.
5. Size limit and chunking; plain text only.
6. Resume position stored, so a restart does not replay or lose messages.
7. Contract tests passing against a fake server.
8. `docs/providers/<id>.md`, the README provider list, and SPEC.md.

---

## 3. calvin integration

**Goal:** calvin knows what your agents are doing; hyperwave reaches your phone. Together,
calvin can tell you on your phone when something needs you, and you can ask calvin from
your phone how things are going.

**Ground rules (from calvin's README):** calvin is local only and never sends data anywhere
unless you ask. So:

- calvin only talks to hyperwave on `127.0.0.1`. hyperwave is what sends text off the
  machine, so every calvin notification is **off by default** and enabled per kind.
- Notifications carry counts, project names and short labels, never prompt text, code or
  tool output, unless you opt in per kind.
- `calvin notify --preview` shows exactly what would be sent.
- Neither tool requires the other. If hyperwave is not running, calvin skips silently and
  shows it in `calvin doctor`.

### Phase 1: calvin → phone (changes in calvin)

calvin posts to hyperwave's REST API: `POST /api/send?client=calvin` with `{"text": ...}`,
after `GET /api/status` confirms the daemon is up.

| Notification | Trigger, from data calvin already has | Example |
|---|---|---|
| Failure loop | the live session repeats the same failing call 3+ times | `calvin: hyperwave (Copilot CLI) is looping on cargo test (4 tries)` |
| Waiting for you | an agent turn ended with a question, or a permission prompt has waited N minutes | `calvin: claude in calvin has waited 10 min for an answer` |
| Spend | daily spend crosses a set amount | `calvin: $12 today, over your $10 alert` |
| Daily digest | once a day at a set time | sessions, spend, cache hit rate, top opportunity |

Config in calvin's `config.toml`:

```toml
[notify]
hyperwave = "http://127.0.0.1:8765"   # empty disables everything
kinds = ["loop", "waiting"]           # opt in per kind
digest_at = "18:00"
spend_alert_usd = 10
quiet_hours = "22:00-07:00"
```

Rate limits: at most one notification per session per kind every 15 minutes, and a combined
cap per hour.

### Phase 2: phone → calvin (changes in both)

Today every hyperwave client sees every owner message. That is right for agents but wrong
for questions meant for calvin. So:

- **hyperwave: addressed messages.** A message starting with `@<client>` (for example
  `@calvin status`) is delivered only to that client and hidden from the others' `read`,
  `wait`, `peek` and hooks. Unaddressed messages work as now. Stored with a new nullable
  `to_client` column; tests cover the cursors.
- **calvin: a small command reader.** It long-polls `GET /api/wait?client=calvin` and
  answers `@calvin status`, `@calvin today`, `@calvin sessions` and `@calvin digest`
  with the same summaries the terminal reports print. It answers with `POST /api/send`.
  Same privacy rules as Phase 1.

### Phase 3: hyperwave as a calvin data source (changes in calvin)

hyperwave already stores each message's provider, direction, time and sending client. A
calvin adapter can read `GET /api/history`, or the SQLite file read-only, to show:

- how often agents had to ask you, and how long you took to reply
- sessions that ran unattended because you answered from your phone
- which agents and providers you use for remote work

Only counts and timings are imported by default; message text needs an explicit setting.

### Shared work

- One install note in each README pointing to the other.
- Matching conventions, which both follow already: `127.0.0.1` only, one binary, the same
  installer style, `status` and `doctor` commands.
- An integration test in calvin against a fake hyperwave (a small axum server), so calvin's
  CI does not need hyperwave installed.

### Decisions to make

1. Should "waiting for you" use calvin's session watching (no hooks, calvin's rule) or
   hyperwave's hook? Proposed: calvin's watching, because it needs no setup.
2. Is `@calvin` the right addressing syntax, or should it be `/calvin`? Telegram treats
   `/command` specially and shows a command menu, which is nice but provider-specific.
3. Should the daily digest live in calvin (it owns the data) or in hyperwave? Proposed: calvin.

---

## 4. Agent skill

**Goal:** agents know *when* and *how* to use hyperwave, not just which tools exist.

**Where we are:** the MCP server's `instructions` and tool descriptions explain `send`,
`read` and `wait`, and the hook delivers new messages mid-task. That covers the mechanics.
It does not cover the behavior people want from "I'm leaving, keep me posted on my phone".

### What the skill teaches

- **Away mode.** Trigger phrases such as "keep me posted", "I'm away" or "message me". Send a
  short note at milestones, blockers and the end, not after every step.
- **Asking.** When a decision is needed, ask one clear question, with numbered options when
  possible, then `wait` with a timeout. On timeout, take the safe default and say so, or stop.
- **Message style.** Plain text, a few lines, lead with the outcome. No code dumps, secrets,
  tokens or full logs.
- **Safety.** Messages come over a chat app: confirm before anything destructive or
  irreversible, even when the message says to do it.
- **Ending.** Send a final summary and stop waiting when the task is done.

### Installation

- The content is `SKILL.md` with `name` and `description` front matter, embedded in the
  binary with `include_str!`.
- `hyperwave setup claude` writes it to `~/.claude/skills/hyperwave/SKILL.md` (respecting
  `CLAUDE_CONFIG_DIR`).
- `hyperwave setup copilot` writes it to `~/.copilot/skills/hyperwave/SKILL.md` (respecting
  `COPILOT_HOME`).
- `--no-skill` skips it, and `--remove` deletes it, but only when the file is unchanged from
  what hyperwave wrote. A file the user edited is left alone, with a notice.
- Re-running setup after an update refreshes the file when it is unchanged, so the skill
  matches the binary's version.
- Tests: written, refreshed, kept when edited by the user, and removed.

### Decisions to make

1. Should the skill stay small and refer to the MCP tools, or repeat their details? Proposed:
   small, since only its description is loaded until it triggers.
2. Should the MCP `instructions` shrink once the skill exists? Proposed: no. Clients without
   skill support (VS Code, HTTP clients) still need them.
