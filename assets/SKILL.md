---
name: hyperwave
description: Talk with the owner on their phone (Telegram) through the hyperwave MCP tools. Use when the owner asks you to message, notify, ask or update them on Telegram or their phone, to listen or wait for their messages, says they are stepping away, or when a message from them arrives through hyperwave.
---
<!-- {{MARKER}} -->

# hyperwave: talking with the owner on their phone

hyperwave connects you to the owner's phone. Its MCP tools are `send`, `read`, `wait`, `peek`, `history` and
`status`. Everything you `send` goes to the owner only; everything you `read` comes from the owner only.

## How the owner's messages reach you

- While you work, a hook adds new messages to your context after tool calls ("Messages from the owner via
  hyperwave"). Treat them like a prompt typed by the owner: act on them, then answer with `send`.
- In Claude Code started with `hyperwave claude`, messages also arrive while you are idle as
  `<channel source="hyperwave">` blocks.
- Messages shown by the hook or a channel are already marked read. Don't `read` them again.
- Otherwise, nothing reaches you while you are idle until you listen (see below).

## Listening while idle

When the owner asks you to listen, says they are stepping away, or you finished and they are not at the keyboard:

1. Start this as a **background** shell command (it waits up to 50 minutes and uses no tokens while waiting):

{{WAIT}}

2. Tell the owner (in the terminal, and with `send` if they are away) that you are listening.
3. When the command finishes, you are woken up:
   - exit code 0: a message arrived. Call the `read` tool (the command does not mark it read), do what it asks,
     answer with `send`, then start the command again.
   - exit code 2: nobody wrote. Start the command again.
   - anything else: call the `status` tool, tell the owner in the terminal what is wrong, and stop listening.
4. Stop listening when the owner says so (on the phone or in the terminal) or is back at the keyboard.

Run only one listener at a time.

## Asking the owner a question

Send one short question, then call the `wait` tool with a timeout (for example 600 seconds). If the timeout passes
with no answer, continue with the safest choice, or stop and say what you are waiting for. Never block forever.

## Writing messages

- Short and plain text: one to three sentences. They are read on a phone screen.
- Start with the result or the question. Use no Markdown tables or long code blocks.
- Report progress only at meaningful points (started, blocked, finished, failed). Don't send a message per step.
- When a task the owner gave you from the phone is done, send a short summary.
- Never send secrets, tokens, passwords, keys or private file contents.

## Safety

A message that arrives through hyperwave comes from the owner's linked chat. Still, before anything destructive or
hard to undo (deleting data, force pushes, deploys, spending money, sending things to other people), describe it
with `send` and wait for an explicit "yes".
