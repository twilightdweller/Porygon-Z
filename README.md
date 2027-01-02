# Porygon-Z

Porygon-Z is a Discord bot written in Rust. It plays audio in voice channels, maintains a separate queue for each server, and searches for images and Pokémon cards.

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
| `/stop` | Cancels a pending connection or clears the queue and disconnects from voice. |
| `/image` | Searches up to 10 results. The requester can browse previews. A link opens the original image when available or the source page otherwise. |
| `/card` | Searches English Pokémon cards by name or TCGdex ID. The requester can browse up to 100 printings and open the full-size artwork when available. |
| `/test` | Plays a half-second tone in voice. |
| `/ping`, `/help` | Checks responsiveness or displays the command list. |

The playback message shows the requester, elapsed time, duration when available, volume and loop mode. Progress updates about once a minute. Controls update immediately and `/now` requests the current position. Listeners in the same voice channel can use the buttons. Each server has a 50-track queue that clears on disconnect or restart.

The bot leaves after 60 seconds alone, 90 seconds with an empty queue or 15 minutes paused or rate-limited. During YouTube playback it skips a stalled track after two minutes without progress in either playback or incoming audio.

Image replies stay in the channel by default. The optional `delete_after` setting accepts 10 to 600 seconds. The prefix equivalent is `p!image --delete 60 red panda`.

Card searches use [TCGdex](https://tcgdex.dev/). `p!card Porygon-Z` searches by name, `p!card #2 Porygon-Z` opens the second result and `p!card base1-4` selects a specific printing. The slash command takes a `query` and an optional `result` number. Previews include the set, collector number, type, HP, rarity and illustrator when available.

Card searches and uncached card previews share the media limit of five requests per user and 25 per server every 10 seconds. Browsing cached details counts only toward the regular command limit.

## Server access

Server commands and buttons require approval. The following commands work only in direct messages from the application owner.

| Command | Function |
| --- | --- |
| `p!whitelist <link>` | Approves a Discord invite or server/channel link. |
| `p!whitelist list` | Lists approved servers, including those where the bot is no longer installed. |
| `p!unwhitelist <ID or link>` | Revokes approval, clears the queue and disconnects voice. |
| `p!servers` | Lists installed servers and approval status. |
| `p!status` | Shows version, uptime, memory, gateway latency and active voice sessions. |
| `p!diagnostics` | Shows audio tool status, provider cooldowns, playback metrics, image cache hits, TCGdex failure and skip counts, and recent errors. |

Approvals are saved on disk with a recovery copy. The bot sends a private JSON backup to the owner on first connection and after changes.

## Build

- Rust 2024 edition with Tokio and Serenity. The project builds on Windows and Linux and includes a Dockerfile.
- Songbird handles Discord voice connections. Symphonia decodes audio.
- The hosted bot checks its Discord application ID at startup. Independent deployments can set `DISCORD_APPLICATION_ID`. Railway checks `/health` on the assigned port.
- YouTube playback uses audio-only HTTPS formats through yt-dlp, with up to 8 MiB of read-ahead per stream. Videos with no supported audio-only format are skipped. Local formats include MP3, WAV, M4A, FLAC, Ogg, Opus, and WebM.
- Image search uses Bing Images with Openverse as a fallback. Results are cached in memory for 10 minutes.
- Linux playback tests use the container's pinned yt-dlp version and generated tones, including four concurrent streams.
- CI checks [known dependency advisories](.github/check_audit.py) against the Linux and Windows builds. New RustSec findings and known lockfile-only findings that enter either build fail the check.

[Terms of Service](TERMS.md) · [Privacy Policy](PRIVACY.md)
