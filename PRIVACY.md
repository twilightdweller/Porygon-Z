# Porygon-Z Privacy Policy

Effective January 1, 2027

This policy covers the hosted Porygon-Z Discord bot (application ID `1168239152068837466`), operated by `@kinghaz` on Discord. If someone else hosts a copy of the code, that operator controls how their copy handles data.

## What the bot receives

**Server commands.** Discord sends the bot slash commands with their options and the user, channel and server information needed to respond. For `p!` commands, the bot checks messages from channels it can access for the prefix. It ignores webhooks and messages from bots. It does not keep a separate archive of conversations.

The bot runs commands only in approved servers. In other servers, it ignores prefix commands and responds privately to slash commands with an access notice. It does not send those requests to media providers.

**Server approvals.** Only the application owner can manage approvals or request administrative reports by direct message. The bot verifies the sender's Discord ID. For an invite, Discord resolves the code to a server ID. Approval files on Railway contain only approved server IDs. The bot keeps a recovery copy on the same disk and sends the owner a private Discord attachment containing the approved IDs on first connection and after changes. These files contain no invite codes, tokens or message text.

Approvals persist across restarts and reinstalls until revoked. Revocation removes the server ID from both active files and ends playback. Earlier private backup messages may remain in Discord until deleted. Contact the operator to request removal, including removal from older backups.

**Server and voice information.** The bot uses Discord user, server and channel IDs, server metadata and voice membership to reply, keep each server's queue separate, check who can control playback and leave an empty channel. It plays audio into voice channels. It does not record or transcribe people's voices.

**Requests and replies.** Commands may contain search terms, video links or filenames. The bot uses them to find media, manage the queue and display results. People with access to the channel may see your commands, track titles, requester identity, search links and previews. Image buttons use the requesting user's ID to limit navigation. Optional timed deletion applies to the bot's reply only and requires the bot to remain online until deletion. Avoid entering personal or confidential information.

## Where data goes

- **Discord** delivers messages, embeds, voice state and audio. Discord may fetch linked previews. Its [Privacy Policy](https://discord.com/privacy) applies to its own processing.
- **Railway** hosts this bot and processes its network traffic and operational logs.
- **YouTube** receives the video request or search terms you supply for playback. The bot streams audio through a temporary buffer.
- **[TCGdex](https://tcgdex.dev/)** receives the card name or ID needed for a search and the IDs of cards opened for details. Discord may load card artwork from TCGdex. Opening a full-size image contacts TCGdex directly.
- **Bing Images** receives image search terms when a lookup is needed. The bot can try **Openverse** if Bing cannot provide a result. Replies can include a Google Images link containing your query. Opening that link sends the query to **Google**. Opening a result takes you to the linked provider.

The bot does not add Discord user IDs to media searches. Information you put in the search itself can reach those providers. They handle requests under their own policies. The operator does not sell bot data, use it for advertising or build user profiles.

## What stays and for how long

- The bot keeps working server and voice state in memory during operation. Queues hold up to 50 items per server. The live queue includes requester IDs. Completed tracks can repeat when looping is enabled. The previous track stays available for replay during the voice session. Leaving voice clears that session. Temporary request counters use user and server IDs for 10-second limits and expire on subsequent requests or restart. Restarting the process clears its memory, including queues and search results.
- The shared image cache holds up to 64 successful searches and their results in memory. Entries expire after 10 minutes and are removed on a subsequent search, eviction or restart. The bot does not maintain a persistent search history or media archive.
- The card cache holds up to 32 search terms and their results in memory for 10 minutes. Expired entries are removed on the next card search, eviction or restart. Card buttons include the requester's Discord ID to limit browsing. The bot does not send that ID to TCGdex.
- The owner can see installed server names and IDs, approval status, bot health, provider cooldowns and up to eight recent error summaries. These summaries stay in memory until replaced or the bot restarts. Aggregate counts of track starts, playback failures, stalled streams, peak voice sessions, image cache hits and failed or skipped card requests, along with average track load time, reset on restart. These counters contain no user or server IDs. Diagnostics may include server counts, a channel ID if a reply fails, error codes, timing and transfer sizes. The bot does not write message text, search terms or playback links to its routine logs. Railway controls log retention under its hosting plan.
- Discord messages can remain visible after playback stops or the bot leaves. Deleting a command does not automatically remove the bot's reply or a queued request.

## Your choices and requests

While you are in the same voice channel as the bot, use `/stop` or `p!stop` to clear the shared queue and disconnect it. You can delete your own Discord messages or ask a moderator to remove the bot's replies. Server administrators can restrict the bot's permissions or remove it.

To ask about, access, correct or delete data the operator controls, send a Discord direct message to `@kinghaz`. Include only enough detail to locate the entry, such as a message link and approximate time. If needed, send a friend request first. Never send passwords, bot tokens or identity documents. Do not put private requests in public GitHub issues.

The operator uses the details you provide to handle your request and may ask you to confirm that the account is yours. The operator will correct or delete applicable data promptly unless retention is required by law. For data held independently by Discord or a search provider, use that provider's privacy controls.

Changes to this policy will appear here with a revised effective date. See also the [Terms of Service](TERMS.md).
