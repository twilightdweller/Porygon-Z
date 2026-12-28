# Porygon-Z

Porygon-Z is a Discord bot written in Rust. It plays audio in voice channels, maintains a separate queue for each server, and searches for images.

The [Rust library](src/lib.rs) exposes the command parser, media validation, and queue logic separately from the Discord client. Other projects can use those components independently.

## Commands

The same commands are available through Discord's slash menu and the `p!` prefix.

| Command | Function |
| --- | --- |
| `/play` | Queues a YouTube video by URL or plays the first matching search result. |
| `/local` | Lists shared audio files or queues a file by name. |
| `/queue`, `/now` | Shows upcoming tracks or the current track. |
| `/pause`, `/resume`, `/skip` | Pauses, resumes, or skips the current track. |
| `/stop` | Clears the queue and disconnects from voice. |
| `/image` | Returns an image preview, source, and search link. The optional result number ranges from 1 to 10. |
| `/test` | Plays a half-second tone in voice. |
| `/ping`, `/help` | Checks responsiveness or displays the command list. |

## Server access

Only approved servers can use commands. The application owner approves servers by sending `p!whitelist` and a Discord invite or channel link in a direct message. Approvals persist across restarts.

Playback controls are shared by listeners in the same voice channel. Each queue holds up to 50 tracks and clears on restart.

## Build

- Rust 2024 edition with Tokio and Serenity. The project builds on Windows and Linux and includes a Dockerfile.
- Songbird handles Discord voice connections. Symphonia decodes audio.
- YouTube audio streams through yt-dlp. Local formats include MP3, WAV, M4A, FLAC, Ogg, Opus, and WebM.
- Image search uses Bing Images with Openverse as a fallback. Results are cached in memory for 10 minutes.

[Terms of Service](TERMS.md) · [Privacy Policy](PRIVACY.md)
