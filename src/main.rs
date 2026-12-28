mod audio;
mod discord;
mod images;
mod player;
mod slash;
mod whitelist;
mod youtube;

use audio::Audio;
use images::Images;
use player::{Action, Player};
use porygon_z::{Command, HELP, catalog, parse};
use serenity::{
    all::{
        ChannelId, Client, CommandInteraction, CommandType, Context, CreateAllowedMentions,
        CreateEmbed, CreateInteractionResponse, CreateInteractionResponseMessage, CreateMessage,
        EditInteractionResponse, EventHandler, GatewayIntents, GuildId, Http, Interaction,
        InteractionContext, Message, Ready, UserId,
    },
    async_trait,
};
use songbird::{SerenityInit, Songbird};
use std::{
    collections::HashMap, env, fs, path::Path, process::ExitCode, sync::Arc, time::Duration,
};
use tokio::sync::{Mutex, OnceCell, mpsc, oneshot};
use whitelist::{Access, Route};

struct Bot {
    access: Access,
    registered: OnceCell<()>,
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
    let mut text = "Shared files. Use /local with the filename.\n```\n".to_owned();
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

enum Output {
    Text(String),
    Image(Box<CreateEmbed>),
    Loading,
}

impl Bot {
    async fn dispatch(
        &self,
        ctx: &Context,
        guild: GuildId,
        author: UserId,
        reply: ChannelId,
        command: Command,
    ) -> Output {
        let text = match command {
            Command::Help => HELP.to_owned(),
            Command::Ping => "Pong.".to_owned(),
            Command::List => list_files(),
            Command::Image { query, index } => {
                return Output::Image(Box::new(
                    self.images.search(&self.client, &query, index).await,
                ));
            }
            command => {
                let (response, result) = oneshot::channel();
                {
                    let mut players = self.players.lock().await;
                    players.retain(|_, tx| !tx.is_closed());
                    let tx = players.entry(guild).or_insert_with(|| {
                        let (tx, rx) = mpsc::channel(32);
                        let player = Player::new(
                            ctx.clone(),
                            guild,
                            self.manager.clone(),
                            self.audio.clone(),
                        );
                        tokio::spawn(player.run(rx));
                        tx
                    });
                    if tx
                        .try_send(Action {
                            command,
                            author,
                            reply,
                            response,
                        })
                        .is_err()
                    {
                        return Output::Text("Voice commands are busy. Try again shortly.".into());
                    }
                }
                // Never hold the player map lock across a voice connection or network request.
                let Ok(Ok(response)) = tokio::time::timeout(Duration::from_secs(75), result).await
                else {
                    return Output::Text(
                        "The voice player didn't respond. Check /queue before trying again.".into(),
                    );
                };
                match response {
                    Ok(Some(text)) => text,
                    Ok(None) => return Output::Loading,
                    Err(message) => message.into(),
                }
            }
        };
        Output::Text(text)
    }
}

async fn decline(ctx: &Context, interaction: &CommandInteraction, reason: &str) {
    let message = CreateInteractionResponseMessage::new()
        .content(reason)
        .allowed_mentions(CreateAllowedMentions::new())
        .ephemeral(true);
    if interaction
        .create_response(&ctx.http, CreateInteractionResponse::Message(message))
        .await
        .is_err()
    {
        eprintln!("Could not send a private slash command response.");
    }
}

#[async_trait]
impl EventHandler for Bot {
    async fn ready(&self, ctx: Context, ready: Ready) {
        println!(
            "Porygon-Z {} connected to Discord. Servers: {}.",
            env!("CARGO_PKG_VERSION"),
            ready.guilds.len()
        );
        if ready.guilds.is_empty() {
            println!("Install the bot in your server from the application's Installation page.");
        }
        let _ = self
            .registered
            .get_or_try_init(|| slash::register(&ctx.http))
            .await;
    }

    async fn interaction_create(&self, ctx: Context, interaction: Interaction) {
        let Interaction::Command(request) = interaction else {
            return;
        };
        if request.user.bot
            || request.guild_id.is_none()
            || request.data.kind != CommandType::ChatInput
            || request
                .context
                .is_some_and(|c| c != InteractionContext::Guild)
        {
            return;
        }
        let (guild, command) = match slash::authorize(&self.access, &request).await {
            Ok(action) => action,
            Err(err) => return decline(&ctx, &request, err).await,
        };
        // Acknowledge before doing work, including queued voice actions. Only the
        // channel ID goes to the player. Interaction tokens never enter its queue.
        let ack = if matches!(command, Command::Add(_) | Command::Help | Command::Resume) {
            request.defer_ephemeral(&ctx.http).await
        } else {
            request.defer(&ctx.http).await
        };
        if ack.is_err() {
            eprintln!("Could not acknowledge slash command. No action taken.");
            return;
        }
        let out = self
            .dispatch(&ctx, guild, request.user.id, request.channel_id, command)
            .await;
        let response =
            EditInteractionResponse::new().allowed_mentions(CreateAllowedMentions::new());
        let response = match out {
            Output::Text(text) => response.content(text),
            Output::Image(image) => response.embed(*image),
            Output::Loading => response.content("Starting playback in your voice channel."),
        };
        if request.edit_response(&ctx.http, response).await.is_err() {
            eprintln!("Could not deliver the slash command result.");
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
        let out = match parse(&msg.content) {
            Ok(None) => return,
            Err(error) => Output::Text(error.to_owned()),
            Ok(Some(command)) => {
                self.dispatch(&ctx, guild, msg.author.id, reply, command)
                    .await
            }
        };
        match out {
            Output::Text(text) => send_text(&ctx.http, reply, text).await,
            Output::Image(image) => {
                send(&ctx.http, reply, CreateMessage::new().embed(*image)).await
            }
            Output::Loading => (),
        }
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
    let api = Http::new(&token);
    let app = discord::application(&api).await?;
    let intents = discord::intents(app.flags);
    let access = Access::open(&api, app, seed).await?;
    if intents.contains(GatewayIntents::MESSAGE_CONTENT) {
        println!("Server prefix commands enabled alongside slash commands.");
    } else {
        println!("Message Content Intent unavailable. Using slash commands and owner DMs.");
    }
    if let Err(reason) = youtube::check_tools().await {
        eprintln!("{reason} Local and image commands are still available.");
    }
    let manager = Songbird::serenity();
    let handler = Bot {
        access,
        registered: OnceCell::new(),
        manager: manager.clone(),
        players: Mutex::default(),
        audio,
        images: Images::default(),
        client: http,
    };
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
