# Porygon-Z

Porygon-Z is a self-hosted Discord bot written in Rust. Queue YouTube videos or local audio in a voice channel, or search for images with `p!image`. Each server has its own queue. Image search uses Bing Images with Openverse as a backup and requires no API key.

If your server is approved, type `p!help` in a text channel. The hosted bot's [Terms of Service](TERMS.md) and [Privacy Policy](PRIVACY.md) describe usage and data handling. To host your own instance, follow the [Windows](#first-run-on-windows) or [Linux](#linux-vm) instructions below. You need your own Discord bot token.

## Approve a server

Installing the bot and approving a server are separate steps. Until approval, the bot ignores every command in that server. Only the Discord application owner (the team owner for a team app) can approve a server. From that account, send the bot a **direct message** with one of these formats, replacing the example link.

```text
p!whitelist https://discord.gg/INVITE_CODE
p!whitelist https://discord.com/channels/SERVER_ID/CHANNEL_ID
```

You can also copy a server invite in the `https://discord.com/invite/INVITE_CODE` format. An active invite is resolved through Discord. A copied channel link identifies the entire server, even if you copied a link to a specific message. The bot confirms the server ID privately. Try `p!ping` in that server. Anyone there with channel access can then use commands, subject to the usual voice checks.

New installations start with an empty whitelist. Keep a single process and a persistent, writable data directory. The Windows launcher uses `%LOCALAPPDATA%\Porygon-Z`. Compose mounts `.porygon-z` at `/data`. Set `PORYGON_DATA_DIR` to choose a different location. The per-application JSON file holds approved server IDs. Keep it out of Git.

To migrate a **private** bot with existing trusted servers, start the binary once with `--seed-private-servers` before its first normal run. Only a missing whitelist can be initialized this way. Return to normal startup afterward. Restarts never add servers to an existing whitelist.

## First run on Windows

Extract the entire ZIP before launching. If you're building from source, install [Rust stable for Windows MSVC](https://rustup.rs/) and Visual Studio Build Tools with Desktop development with C++ and CMake first. The first build needs internet access and may take several minutes. The launcher reuses the compiled program while the source is unchanged.

1. Open **Check.cmd**. It runs the Rust tests and builds the release executable if needed. It installs missing Windows x64 builds of yt-dlp and Deno in `tools` and checks their SHA-256 digests against GitHub's release metadata. It passes a generated tone through yt-dlp and Songbird and checks all 24,000 decoded samples. The log is in `build.log`. This step needs no Discord credentials.
2. In the [Discord Developer Portal](https://discord.com/developers/applications/), create or open an application named **Porygon-Z**. The launcher checks the application name when saving a token. Under **Bot**, enable **Message Content Intent** and save. If the bot is already in your server, keep that installation. Otherwise use **Installation** to install it as a server bot.
3. Give the bot **View Channel**, **Send Messages**, **Embed Links**, **Connect** and **Speak** in the relevant channels. Use a regular voice channel for the first test.
4. Before changing an existing bot's token, stop the old process using that application. **Reset Token invalidates the old credential.** Only reset the token on the application you mean to switch. Keep the new token private.
5. Double-click **Start.cmd**. Enter the raw bot token at the hidden local prompt. Discord must confirm the application name before the launcher saves a newly entered token. If Discord reports that Message Content Intent is disabled, the launcher tells you where to enable it. A failed check leaves any saved credential unchanged.
6. Leave the window open. When the console shows `Ready for p!help`, [approve your server](#approve-a-server) and try the commands below. Ctrl+C stops the bot.

The launcher stores the credential encrypted for your Windows account at `%LOCALAPPDATA%\Porygon-Z\bot.dpapi`, outside this repository. Run `Start.cmd -NewToken` to replace the saved credential. `Start.cmd -Update` refreshes yt-dlp and Deno and runs a check without logging in. An existing `DISCORD_TOKEN_FILE` or `DISCORD_TOKEN` environment variable takes precedence over a saved token.

## Verify in Discord

| Command | Expected result |
| --- | --- |
| `p!ping` | Replies with Pong in a server text channel. |
| `p!image red panda` | Shows an image preview, its source and a link to the same search on Google Images. |
| `p!image #2 red panda` | Shows another result from the same search. Choose #1 through #10. |
| `p!test` | Joins your voice channel and plays a quiet half-second tone. |
| `p!local` | Lists the audio files shared from the media folder. |
| `p!local rain.wav` | Plays a shared file by its exact filename. |
| `p!play <YouTube link or search words>` | Queues one video. A search selects the first result. |
| `p!queue`, `p!now` | Shows the upcoming tracks or current title. |
| `p!pause`, `p!resume`, `p!skip` | Controls playback. Skip also cancels a pending lookup. |
| `p!stop` | Clears the queue and leaves voice. |
| `p!help` | Shows a short command reference. |

Aliases include `p!p`, `p!q`, `p!np`, `p!s`, `p!img`, `p!i` and `p!leave`. Anyone in the same voice channel can control that server's queue. Commands from bots and webhooks are ignored. Only the owner's whitelist command works in DMs.

## Playback and search limits

- Each server has one in-memory queue of at most 50 tracks, including the current track. Restarting clears it. The bot leaves after 90 seconds idle, 60 seconds without listeners, or 15 minutes paused.
- Use only material you have permission to access and share. A single yt-dlp process selects the stream and sends audio directly to Songbird through a bounded pipe. Skipping a track or leaving voice stops that process. No account cookies, ad blocker, proxy rotation or server-side media archive are configured. The bot adds no advertising. YouTube may impose restrictions, block a host, change stream formats or throttle requests. See [YouTube's terms](https://www.youtube.com/static?template=terms).
- A detected YouTube rate limit pauses the queue and keeps the current item. Wait at least a minute, then use `p!resume` to restart it, or skip the item. Local files do not depend on YouTube. A video link with a playlist parameter plays just the video. Whole playlists, authenticated content and continuous live streams are outside this version.
- Image searches first go to the public Bing Images results page with strict filtering requested. Its HTML format can change, and some networks may be blocked. If no usable previews come back, the bot tries Openverse and accepts only results marked non-mature. Filters can miss mislabeled images. Check the source before reusing an image.
- Results are cached in memory for ten minutes. Each provider has a separate cooldown. Every response includes a Google Images link for the query, even when both providers are unavailable. The bot builds this link locally.
- Search words go to the relevant provider. The bot only lists files directly under `media`. Do not put private files there. It has no command to read arbitrary paths or fetch arbitrary media URLs.

## Linux VM

Complete steps 2 through 4 of the [Discord setup](#first-run-on-windows) first. Use a regular login with Docker Engine and the Compose plugin. Copy the source folder to the VM without local credentials, media you don't intend to share, Windows executables, or build output. The Dockerfile targets the host CPU and includes the Linux audio tools. It is designed for x86-64 and ARM64. A source build takes more memory than running the bot.

```bash
bash vm.sh check
bash vm.sh
bash vm.sh logs
```

The first command builds and tests without a token. The second prompts locally and starts the container with automatic restarts. The last command follows logs. Ctrl+C stops following logs and leaves the bot running. Use `bash vm.sh stop`, `bash vm.sh token` or `bash vm.sh update` to stop, change the token or rebuild with refreshed dependencies.

The VM helper validates a new token with Discord before replacing a saved one. The token is stored in a private, unencrypted file called `discord.token` with mode 600. Compose mounts it read-only. It is excluded from Git and the Docker build. Keep one running instance per bot token. The host needs outbound HTTPS, WebSocket connections, and two-way UDP through its firewall or NAT for Discord voice. No public web port is needed.

## Troubleshooting

- **No command response**. Confirm the bot is online, the server is [approved](#approve-a-server), Message Content Intent is enabled, and the bot can view and send messages in that server channel.
- **No sound**. Join voice first, check Connect and Speak, then run `p!test`. If the tone works, the voice connection works. Try a local file to isolate an upstream playback issue.
- **Playback starts and cuts out**. Check the version printed when the bot connects. From 0.2.2, the player can buffer up to 8 MiB per active YouTube track and lets yt-dlp retry transient download failures up to three times. If the transfer fails, the console and, on Windows, `playback.log` report the stage, elapsed time, bytes received, expected size when known, and any recognized HTTP or operating system error code. The log holds the last failed transfer only. It omits video titles, links and credentials.
- **YouTube alone fails**. Run `Check.cmd` and check the version in `build.log`. Close older consoles with Ctrl+C and reopen `Start.cmd` to load the new build. An HTTP 403 means the provider refused access. Sign-in and regional restrictions can also prevent playback. If the format is unavailable, try `Start.cmd -Update`. A passing offline check cannot confirm that a particular video or hosting IP works.
- **Image errors**. Check Embed Links. The preview identifies which provider supplied it. If a query only returns a Google Images link, click the title to view results in a browser. A search may return fewer than ten previews.
- **Returning to Red**. Stop Porygon-Z and use Red's own setup to configure the current token if the two bots share an application. Resetting a token cannot restore the previous value.

## Reporting a problem

[Open an issue](https://github.com/twilightdweller/Porygon-Z/issues/new) with the version shown at startup, your operating system, the command you tried, and what happened. For voice issues, include whether `p!test` worked. Share only the relevant error text. Remove personal details, private links, and server identifiers. Never post a bot token or credential file.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --release --locked
cargo build --release --locked
```

The release binary accepts `--check` without credentials. With a token supplied through the environment or file, `--verify-app` performs a read-only application check without joining a server or starting the bot.

For the optional audio tests, set `FFMPEG` to a local FFmpeg executable, put yt-dlp on your PATH and run `cargo test --release --locked -- --ignored --nocapture`. This checks six container and codec combinations, two 45-second streams through the live pipe code, stopping and reopening a stream, and detecting a transfer that ends halfway through the file. All audio is generated locally. FFmpeg is unnecessary for normal playback.

The included GitHub Actions workflow runs Rust checks on Windows and Linux and builds a Linux container when pushed to a repository. It does not publish anything or use a Discord token.
