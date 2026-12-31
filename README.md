# Porygon-Z

Porygon-Z is a Discord bot written in Rust. It plays audio in voice channels, maintains a separate queue for each server, and searches for images.

The [Rust library](src/lib.rs) exposes the command parser, media validation, and queue logic separately from the Discord client. Other projects can use those components independently.

## Commands

The same commands are available through Discord's slash menu and the `p!` prefix.

| Command | Function |
| --- | --- |
| `/play` | Queues a YouTube video by URL or plays the first matching search result. |
| `/playnext` | Inserts a YouTube request ahead of upcoming tracks, or plays it immediately when idle. |
| `/local` | Lists shared audio files or queues a file by name. |
| `/queue`, `/now` | Shows upcoming tracks or the current track. |
| `/remove`, `/shuffle` | Removes an upcoming track by number or shuffles upcoming tracks. |
| `/previous` | Replays the last track and keeps the interrupted track next in line. |
| `/loop` | Repeats a track or the queue. Modes are `off`, `track` and `queue`. |
| `/volume` | Sets playback volume from 0 to 100% for the current voice session. |
| `/pause`, `/resume`, `/skip` | Pauses, resumes, or skips the current track. |
| `/stop` | Clears the queue and disconnects from voice. |
| `/image` | Searches up to 10 results. The requester can browse previews. A link opens the original image when available or the source page otherwise. |
| `/test` | Plays a half-second tone in voice. |
| `/ping`, `/help` | Checks responsiveness or displays the command list. |

The playback message shows the requester, elapsed time, duration when available, volume and loop mode. Listeners in the same voice channel can use its playback buttons. Each server has a 50-track queue that clears on disconnect or restart.

Image replies stay in the channel by default. The optional `delete_after` setting accepts 10 to 600 seconds. The prefix equivalent is `p!image --delete 60 red panda`.

## Server access

Server commands and buttons require approval. The following commands work only in direct messages from the application owner.

| Command | Function |
| --- | --- |
| `p!whitelist <link>` | Approves a Discord invite or server/channel link. |
| `p!whitelist list` | Lists approved servers, including those where the bot is no longer installed. |
| `p!unwhitelist <ID or link>` | Revokes approval, clears the queue and disconnects voice. |
| `p!servers` | Lists installed servers and approval status. |
| `p!status` | Shows version, uptime, memory, gateway latency and active voice sessions. |
| `p!diagnostics` | Reports audio tool availability, provider cooldowns and recent errors. |

Approvals are saved on disk with a recovery copy. The bot sends a private JSON backup to the owner on first connection and after changes.

## Build

- Rust 2024 edition with Tokio and Serenity. The project builds on Windows and Linux and includes a Dockerfile.
- Songbird handles Discord voice connections. Symphonia decodes audio.
- The hosted bot checks its Discord application ID at startup. Independent deployments can set `DISCORD_APPLICATION_ID`. Railway checks `/health` on the assigned port.
- YouTube audio streams through yt-dlp. The container and Linux playback tests use the same pinned version. Local formats include MP3, WAV, M4A, FLAC, Ogg, Opus, and WebM.
- Image search uses Bing Images with Openverse as a fallback. Results are cached in memory for 10 minutes.

[Terms of Service](TERMS.md) · [Privacy Policy](PRIVACY.md)
