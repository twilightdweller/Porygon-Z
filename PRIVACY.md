# Porygon-Z Privacy Policy

Effective December 28, 2026

This policy covers the hosted Porygon-Z Discord bot (application ID `1168239152068837466`), operated by `@kinghaz` on Discord. If someone else hosts a copy of the code, that operator controls how their copy handles data.

## What the bot receives

**Server commands.** Discord sends the bot slash commands with their options and the user, channel and server information needed to respond. For `p!` commands, the bot checks messages from channels it can access for the prefix. It ignores webhooks and messages from bots. It does not keep a separate archive of conversations.

The bot runs commands only in approved servers. In other servers, it ignores prefix commands and responds privately to slash commands with an access notice. It does not send those requests to media providers.

**Server approvals.** Discord delivers direct messages to the bot. Only the application owner's `p!whitelist` command is processed in DMs. The bot checks the sender's Discord ID and uses the supplied server link or asks Discord to resolve an invite code. Only the approved server ID goes into the persistent whitelist on Railway. The bot does not save invite codes or DM contents in that file. Server IDs stay on the list for as long as the server is approved, including across restarts and reinstalls. Contact the operator to request removal.

**Server and voice information.** The bot uses Discord user, server and channel IDs, server metadata and voice membership to reply, keep each server's queue separate, check who can control playback and leave an empty channel. It plays audio into voice channels. It does not record or transcribe people's voices.

**Requests and replies.** Commands may contain search terms, video links or filenames. The bot uses them to find media, manage the queue and display results. People with access to the channel may see your commands, track titles, search links and previews. Avoid entering personal or confidential information.

## Where data goes

- **Discord** delivers messages, embeds, voice state and audio. Discord may fetch linked previews. Its [Privacy Policy](https://discord.com/privacy) applies to its own processing.
- **Railway** hosts this bot and processes its network traffic and operational logs.
- **YouTube** receives the video request or search terms you supply for playback. The bot streams audio through a temporary buffer.
- **Bing Images** receives image search terms when a lookup is needed. The bot can try **Openverse** if Bing cannot provide a result. Replies can include a Google Images link containing your query. Opening that link sends the query to **Google**. Opening a result takes you to the linked provider.

The bot does not add Discord user IDs to media searches. Information you put in the search itself can reach those providers. They handle requests under their own policies. The operator does not sell bot data, use it for advertising or build user profiles.

## What stays and for how long

- The bot keeps working server and voice state in memory during operation. Queues hold up to 50 items per server. Items leave the queue when played, skipped or cleared. Restarting the process clears its memory, including queues and search results.
- The shared image cache holds up to 64 successful searches and their results in memory. Entries expire after 10 minutes and are removed on a subsequent search, eviction or restart. The bot does not maintain a persistent search history or media archive.
- Diagnostics may include server counts, a channel ID if a reply fails, error codes, timing and transfer sizes. The bot does not write message text, search terms or playback links to its routine logs. Railway controls log retention under its hosting plan.
- Discord messages can remain visible after playback stops or the bot leaves. Deleting a command does not automatically remove the bot's reply or a queued request.

## Your choices and requests

While you are in the same voice channel as the bot, use `/stop` or `p!stop` to clear the shared queue and disconnect it. You can delete your own Discord messages or ask a moderator to remove the bot's replies. Server administrators can restrict the bot's permissions or remove it.

To ask about, access, correct or delete data the operator controls, send a Discord direct message to `@kinghaz`. Include only enough detail to locate the entry, such as a message link and approximate time. If needed, send a friend request first. Never send passwords, bot tokens or identity documents. Do not put private requests in public GitHub issues.

The operator uses the details you provide to handle your request and may ask you to confirm that the account is yours. The operator will correct or delete applicable data promptly unless retention is required by law. For data held independently by Discord or a search provider, use that provider's privacy controls.

Changes to this policy will appear here with a revised effective date. See also the [Terms of Service](TERMS.md).
