mod audio;
mod discord;
mod images;
mod player;
mod whitelist;
mod youtube;

use audio::Audio;
use images::Images;
use player::{Action, Player};
use porygon_z::{Command, HELP, catalog, parse};
use serenity::{
    all::{
        ChannelId, Client, Context, CreateAllowedMentions, CreateMessage, EventHandler,
        GatewayIntents, GuildId, Http, Message, Ready,
    },
    async_trait,
};
use songbird::{SerenityInit, Songbird};
use std::{
    collections::HashMap, env, fs, path::Path, process::ExitCode, sync::Arc, time::Duration,
};
use tokio::sync::{Mutex, mpsc};
use whitelist::{Access, Route};

struct Bot {
    access: Access,
    manager: Arc<Songbird>,
    players: Mutex<HashMap<GuildId, mpsc::Sender<Action>>>,
    audio: Audio,
    images: Images,
    client: reqwest::Client,
}

async fn send(http: &Http, channel: ChannelId, message: CreateMessage) {
    let msg = message.allowed_mentions(CreateAllowedMentions::new());
    if channel.send_message(http, msg).await.is_err() {
        eprintln!("Cannot send to channel {channel}. Check Send Messages and Embed Links.");
    }
}

async fn send_text(http: &Http, channel: ChannelId, message: impl Into<String>) {
    send(http, channel, CreateMessage::new().content(message)).await;
}

fn list_files() -> String {
    let names = catalog(Path::new("media"));
    if names.is_empty() {
        return "No files shared yet. Add audio to the bot's media folder.".to_owned();
    }
    let mut text = "Shared files. Use p!local followed by the filename.\n```\n".to_owned();
    for name in names {
        if text.len() + name.len() >= 1900 {
            text.push_str("...\n");
            break;
        }
        text.push_str(&name.replace('`', "'"));
        text.push('\n');
    }
    text.push_str("```");
    text
}

#[async_trait]
impl EventHandler for Bot {
    async fn ready(&self, _: Context, ready: Ready) {
        println!(
            "Porygon-Z {} connected to Discord. Servers: {}. Ready for p!help.",
            env!("CARGO_PKG_VERSION"),
            ready.guilds.len()
        );
        if ready.guilds.is_empty() {
            println!("Install the bot in your server from the application's Installation page.");
        }
    }

    async fn message(&self, ctx: Context, msg: Message) {
        if msg.author.bot || msg.webhook_id.is_some() {
            return;
        }
        let reply = msg.channel_id;
        // Authorize before parsing, fetching media, joining voice or reporting an error.
        let guild = match self
            .access
            .route(msg.guild_id, msg.author.id, &msg.content)
            .await
        {
            Route::Ignore => return,
            Route::Approve(link) => {
                let response = self.access.approve(&ctx.http, link).await;
                send_text(&ctx.http, reply, response).await;
                return;
            }
            Route::Server(id) => id,
        };
        let result = match parse(&msg.content) {
            Ok(None) => return,
            Err(error) => error.to_owned(),
            Ok(Some(Command::Help)) => HELP.to_owned(),
            Ok(Some(Command::Ping)) => "Pong.".to_owned(),
            Ok(Some(Command::List)) => list_files(),
            Ok(Some(Command::Image { query, index })) => {
                let embed = self.images.search(&self.client, &query, index).await;
                send(&ctx.http, reply, CreateMessage::new().embed(embed)).await;
                return;
            }
            Ok(Some(command)) => {
                let mut players = self.players.lock().await;
                players.retain(|_, tx| !tx.is_closed());
                let tx = players.entry(guild).or_insert_with(|| {
                    let (tx, rx) = mpsc::channel(32);
                    let player =
                        Player::new(ctx.clone(), guild, self.manager.clone(), self.audio.clone());
                    tokio::spawn(player.run(rx));
                    tx
                });
                if tx
                    .try_send(Action {
                        command,
                        author: msg.author.id,
                        reply,
                    })
                    .is_ok()
                {
                    return;
                }
                "Voice commands are busy. Try again shortly.".to_owned()
            }
        };
        send_text(&ctx.http, reply, result).await;
    }
}

fn token() -> Result<String, &'static str> {
    let raw = match env::var_os("DISCORD_TOKEN_FILE") {
        Some(path) => fs::read_to_string(path).map_err(|_| "Cannot read DISCORD_TOKEN_FILE.")?,
        None => {
            env::var("DISCORD_TOKEN").map_err(|_| "Use Start.cmd or supply DISCORD_TOKEN_FILE.")?
        }
    };
    let value = raw.trim();
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        return Err("Enter a Discord bot token without a Bot prefix.");
    }
    Ok(value.to_owned())
}

async fn run() -> Result<(), &'static str> {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .read_timeout(Duration::from_secs(20))
        .user_agent(concat!(
            "Porygon-Z/",
            env!("CARGO_PKG_VERSION"),
            " (Discord voice and image search)"
        ))
        .build()
        .map_err(|_| "Could not initialize HTTPS.")?;
    let audio = Audio::new();
    let mode = env::args().nth(1);
    if mode.as_deref() == Some("--verify-app") {
        return discord::verify(&token()?).await;
    }
    if mode.as_deref() == Some("--check") {
        audio
            .open(porygon_z::Source::Tone)
            .await
            .map_err(|_| "The Songbird audio test failed.")?;
        println!(
            "Porygon-Z {} opened the Songbird diagnostic tone.",
            env!("CARGO_PKG_VERSION")
        );
        youtube::check_tools().await?;
        youtube::check_stream().await?;
        println!(
            "yt-dlp streamed the test tone into Songbird. All 24,000 samples decoded offline."
        );
        return Ok(());
    }
    let seed = mode.as_deref() == Some("--seed-private-servers");
    if mode.is_some() && !seed {
        return Err("Supported options are --check, --verify-app and --seed-private-servers.");
    }
    let token = token()?;
    let access = Access::open(&Http::new(&token), seed).await?;
    if let Err(reason) = youtube::check_tools().await {
        eprintln!("{reason} Local and image commands are still available.");
    }
    let manager = Songbird::serenity();
    let handler = Bot {
        access,
        manager: manager.clone(),
        players: Mutex::default(),
        audio,
        images: Images::default(),
        client: http,
    };
    let intents = GatewayIntents::GUILDS
        | GatewayIntents::GUILD_VOICE_STATES
        | GatewayIntents::GUILD_MESSAGES
        | GatewayIntents::DIRECT_MESSAGES
        | GatewayIntents::MESSAGE_CONTENT;
    let mut client = Client::builder(token, intents)
        .event_handler(handler)
        .register_songbird_with(manager)
        .await
        .map_err(discord::reason)?;
    let shards = client.shard_manager.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            shards.shutdown_all().await;
        }
    });
    client.start().await.map_err(discord::reason)
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("{reason}");
            ExitCode::FAILURE
        }
    }
}
