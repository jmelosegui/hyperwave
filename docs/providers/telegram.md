# Telegram provider

Enabled when `HYPERWAVE_TELEGRAM_TOKEN` is set.

## Create the bot

1. In Telegram, open [@BotFather](https://t.me/BotFather) and send `/newbot`.
2. Choose a display name and a username ending in `bot`.
3. Copy the token (`123456789:AA...`). Treat it like a password.
4. Make it available to hyperwave (see [setup.md](../setup.md#2-connect-a-provider)), then
   `hyperwave service install` (or `hyperwave service stop` and `start` if the daemon already runs).

## Link your chat

Open your bot and send `/start`. The first private chat that does so while nothing is linked becomes the owner
chat, and the bot answers "Linked. I will read and answer messages from this chat only."

- Messages from any other chat are dropped, never stored, and counted in `hyperwave status`.
- To link another chat: `hyperwave link telegram --reset`, then `/start` from the new chat.
- To pin the owner chat instead, set `HYPERWAVE_TELEGRAM_CHAT_ID` to your chat id; `/start` linking and `--reset` are then
  disabled.

## Behavior

- Long polling (`getUpdates`, 50 s), no webhook and no open port.
- The read position is saved only after messages are stored, so a crash never loses or duplicates a message.
  Telegram keeps undelivered messages for 24 hours, so messages sent while the computer is off arrive at the next
  start.
- Outgoing text is split into 4000-character messages, preferably at a line break.
- Photos, voice notes and other media arrive as `[photo] caption`, `[voice]` and so on (text only).
- Replies go to Telegram when it is the provider you last wrote from (or with `--provider telegram`).
- Errors: a rejected token stops the provider and shows in `status`; "another program is polling this bot"
  (HTTP 409) shows in `status` and retries every minute; network errors retry with backoff.
- Only one program can poll a bot. Do not run two hyperwave daemons (for example on two computers) with the same
  token; create one bot per computer instead.

## Privacy

The token appears only in requests to `api.telegram.org`. It is never written to the data folder or the logs, and
every log line and error is filtered for it.
