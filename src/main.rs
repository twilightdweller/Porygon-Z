mod audio;
mod cards;
mod discord;
mod images;
mod ops;
mod panel;
mod player;
mod slash;
mod whitelist;
mod youtube;

use audio::Audio;
use images::Images;
use player::{Action, Inbox, Player};
use porygon_z::{Command, HELP, catalog, parse};
use serenity::{
    all::{
        ChannelId, Client, CommandInteraction, CommandType, ComponentInteraction, Context,
        CreateAllowedMentions, CreateInteractionResponse, CreateInteractionResponseMessage,
        CreateMessage, EditInteractionResponse, EventHandler, GatewayIntents, GuildId, Http,
        Interaction, InteractionContext, Message, Ready, UserId,
    },
    async_trait,
};
use songbird::{SerenityInit, Songbird};
use std::{
    collections::HashMap,
    env, fs,
    path::Path,
    process::ExitCode,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};
use tokio::sync::{Mutex, OnceCell, mpsc, oneshot};
use whitelist::{Access, Route};

struct Slot {
    tx: mpsc::Sender<Action>,
    stop: mpsc::Sender<Action>,
    revoke: oneshot::Sender<()>,
}
type Players = Arc<Mutex<HashMap<GuildId, Slot>>>;

struct Bot {
    access: Access,
    registered: OnceCell<()>,
    manager: Arc<Songbird>,
    players: Players,
    limits: Mutex<ops::Limits>,
    health: Arc<ops::Health>,
    admin: Mutex<()>,
    audio: Audio,
    cards: cards::Cards,
    images: Images,
    client: reqwest::Client,
}

async fn send(http: &Http, channel: ChannelId, message: CreateMessage) {
    let msg = message.allowed_mentions(CreateAllowedMentions::new());
    if channel.send_message(http, msg).await.is_err() {
        ops::record("Cannot send a Discord message.");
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
    Notice(&'static str),
    Preview(Box<images::Page>, Option<u64>),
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
        panel: Option<u64>,
    ) -> Output {
        if !self.limits.lock().await.allow(guild, author, &command) {
            return Output::Notice("Please wait a few seconds before sending another request.");
        }
        let text = match command {
            Command::Help => HELP.to_owned(),
            Command::Ping => "Pong.".to_owned(),
            Command::List => list_files(),
            Command::Card { query, index } => {
                let page = self.cards.search(&self.client, &query, index, author).await;
                if self.access.approved_server(Some(guild)).await.is_none() {
                    return Output::Text("Access revoked.".into());
                }
                return match page {
                    Ok(page) => Output::Preview(Box::new(page), None),
                    Err(reason) => Output::Notice(reason),
                };
            }
            Command::Image {
                query,
                index,
                delete_after,
            } => {
                let page = self
                    .images
                    .search(&self.client, &query, index, author)
                    .await;
                if self.access.approved_server(Some(guild)).await.is_none() {
                    return Output::Text("Access revoked.".into());
                }
                return Output::Preview(Box::new(page), delete_after);
            }
            command => {
                let (response, result) = oneshot::channel();
                {
                    let mut players = self.players.lock().await;
                    if self.access.approved_server(Some(guild)).await.is_none() {
                        return Output::Text("Access revoked.".into());
                    }
                    if players.get(&guild).is_some_and(|slot| slot.tx.is_closed()) {
                        players.remove(&guild);
                    }
                    if panel.is_some() && !players.contains_key(&guild) {
                        return Output::Text("Those controls are no longer active.".into());
                    }
                    if command == Command::Stop && !players.contains_key(&guild) {
                        return Output::Notice("I'm not in voice.");
                    }
                    let slot = players.entry(guild).or_insert_with(|| {
                        let (tx, stop, inbox) = Inbox::new();
                        let (revoke, signal) = oneshot::channel();
                        let player = Player::new(
                            ctx.clone(),
                            guild,
                            self.manager.clone(),
                            self.audio.clone(),
                        );
                        tokio::spawn(player.run(inbox, signal, self.players.clone()));
                        Slot { tx, stop, revoke }
                    });
                    let sender = if command == Command::Stop {
                        &slot.stop
                    } else {
                        &slot.tx
                    };
                    if sender
                        .try_send(Action {
                            command,
                            author,
                            reply,
                            response,
                            panel,
                        })
                        .is_err()
                    {
                        return Output::Notice("Voice commands are busy. Try again shortly.");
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
                    Err(message) => return Output::Notice(message),
                }
            }
        };
        Output::Text(text)
    }
}

impl Bot {
    async fn deliver_backup(&self, http: &Http) {
        let _guard = self.admin.lock().await;
        if let Err(reason) = self.access.backup(http).await {
            ops::record(reason);
            eprintln!("{reason}");
        }
    }

    async fn admin_command(&self, ctx: &Context, reply: ChannelId, action: Route<'_>) {
        let update = matches!(action, Route::Approve(_) | Route::Revoke(_));
        // Only serialize approval changes with backup delivery. A slow diagnostics
        // probe or a long server list must not delay a revocation.
        let guard = if update {
            Some(self.admin.lock().await)
        } else {
            None
        };
        let mut response = match action {
            Route::Approve(link) => self.access.approve(&ctx.http, link).await,
            Route::Revoke(link) => match Access::resolve(&ctx.http, link, true).await {
                Err(reason) => reason.into(),
                Ok(guild) => match self.access.change(guild, false).await {
                    Err(reason) => reason.into(),
                    Ok(false) => format!("Server {guild} was not approved."),
                    Ok(true) => {
                        let slot = self.players.lock().await.remove(&guild);
                        if let Some(slot) = slot {
                            let _ = slot.revoke.send(());
                            let _ = tokio::time::timeout(Duration::from_secs(10), slot.tx.closed())
                                .await;
                        }
                        format!("Revoked access for server {guild}.")
                    }
                },
            },
            Route::Whitelist | Route::Servers => {
                let approved = self.access.snapshot().await;
                let all = matches!(action, Route::Servers);
                let mut ids = if all {
                    ctx.cache.guilds()
                } else {
                    approved.iter().copied().collect()
                };
                ids.sort_unstable();
                let heading = if all {
                    "Installed servers"
                } else {
                    "Approved servers"
                };
                let mut chunk = format!("{heading} ({})", ids.len());
                for id in ids {
                    let name = ctx
                        .cache
                        .guild(id)
                        .map(|g| porygon_z::safe_text(&g.name))
                        .unwrap_or_else(|| "Not in cache".into());
                    let flag = if approved.contains(&id) {
                        "approved"
                    } else {
                        "not approved"
                    };
                    if chunk.encode_utf16().count() > 1700 {
                        send_text(&ctx.http, reply, chunk).await;
                        chunk = String::new();
                    }
                    chunk.push_str(&format!("\n{name}  {id}  ({flag})"));
                }
                chunk
            }
            Route::Status => self.health.status(),
            Route::Diagnostics => {
                let tools = if youtube::check_tools().await.is_ok() {
                    "available"
                } else {
                    "unavailable"
                };
                let audio = self.audio.cooldown_seconds().await;
                let images = self.images.diagnostics().await;
                let cards = self.cards.diagnostics().await;
                let stats = ops::STATS.lock().unwrap().report();
                format!(
                    "YouTube tools {tools}\nProvider cooldowns in seconds\nYouTube {audio}  ·  {images}  ·  {cards}\n{stats}\n{}",
                    ops::recent()
                )
            }
            _ => return,
        };
        if update && let Err(reason) = self.access.backup(&ctx.http).await {
            ops::record(reason);
            response.push_str(&format!("\n{reason}"));
        }
        drop(guard);
        send_text(&ctx.http, reply, response).await;
    }

    async fn click(&self, ctx: &Context, button: ComponentInteraction) {
        if button.user.bot || button.message.author.id != ctx.cache.current_user().id {
            return;
        }
        let user = button.user.id;
        let key = button.data.custom_id.as_str();
        let private = |text: &str| {
            CreateInteractionResponse::Message(
                CreateInteractionResponseMessage::new()
                    .content(text)
                    .ephemeral(true)
                    .allowed_mentions(CreateAllowedMentions::new()),
            )
        };
        let Some(guild) = self.access.approved_server(button.guild_id).await else {
            let _ = button
                .create_response(&ctx.http, private("This server is not approved."))
                .await;
            return;
        };
        let response = if key.starts_with("card:") {
            let selection = self.cards.select(key, user).await;
            let needs_fetch = selection.as_ref().is_ok_and(cards::Selection::needs_fetch);
            if !self
                .limits
                .lock()
                .await
                .allow_request(guild, user, needs_fetch)
            {
                private("Please wait a few seconds before browsing again.")
            } else {
                match selection {
                    Err(reason) => private(reason),
                    Ok(selected) => {
                        if button.defer(&ctx.http).await.is_err() {
                            return;
                        }
                        let page = self.cards.page(&self.client, selected).await;
                        if self.access.approved_server(Some(guild)).await.is_none() {
                            return;
                        }
                        let edit = EditInteractionResponse::new()
                            .embed(page.embed)
                            .components(page.buttons)
                            .allowed_mentions(CreateAllowedMentions::new());
                        if button.edit_response(&ctx.http, edit).await.is_err() {
                            ops::record("Could not update a card preview.");
                        }
                        return;
                    }
                }
            }
        } else if key.starts_with("image:") {
            if !self.limits.lock().await.allow_request(guild, user, false) {
                private("Please wait a few seconds before browsing again.")
            } else {
                match self.images.navigate(key, user).await {
                    Ok(page) => CreateInteractionResponse::UpdateMessage(
                        CreateInteractionResponseMessage::new()
                            .embed(page.embed)
                            .components(page.buttons)
                            .allowed_mentions(CreateAllowedMentions::new()),
                    ),
                    Err(reason) => private(reason),
                }
            }
        } else if let Some((id, command)) = panel::parse(key) {
            if button.defer_ephemeral(&ctx.http).await.is_err() {
                return;
            }
            let result = self
                .dispatch(ctx, guild, user, button.channel_id, command, Some(id))
                .await;
            let text = match result {
                Output::Text(text) => text,
                Output::Notice(reason) => reason.into(),
                _ => "Starting playback.".to_owned(),
            };
            let _ = button
                .edit_response(
                    &ctx.http,
                    EditInteractionResponse::new()
                        .content(text)
                        .allowed_mentions(CreateAllowedMentions::new()),
                )
                .await;
            return;
        } else {
            private("These controls have expired.")
        };
        if button.create_response(&ctx.http, response).await.is_err() {
            ops::record("Could not respond to a button.");
        }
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
        self.health.ready.store(true, Relaxed);
        self.deliver_backup(&ctx.http).await;
        let _ = self
            .registered
            .get_or_try_init(|| slash::register(&ctx.http))
            .await;
    }

    async fn interaction_create(&self, ctx: Context, interaction: Interaction) {
        let request = match interaction {
            Interaction::Command(request) => request,
            Interaction::Component(button) => return self.click(&ctx, button).await,
            _ => return,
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
        let ack = if matches!(
            command,
            Command::Add(_)
                | Command::PlayNext(_)
                | Command::Previous
                | Command::Help
                | Command::Resume
        ) {
            request.defer_ephemeral(&ctx.http).await
        } else {
            request.defer(&ctx.http).await
        };
        if ack.is_err() {
            eprintln!("Could not acknowledge slash command. No action taken.");
            return;
        }
        let out = self
            .dispatch(
                &ctx,
                guild,
                request.user.id,
                request.channel_id,
                command,
                None,
            )
            .await;
        let response =
            EditInteractionResponse::new().allowed_mentions(CreateAllowedMentions::new());
        let mut expiry = None;
        let response = match out {
            Output::Text(text) => response.content(text),
            Output::Notice(reason) => response.content(reason),
            Output::Preview(page, delete_after) => {
                expiry = delete_after;
                response.embed(page.embed).components(page.buttons)
            }
            Output::Loading => response.content("Starting playback in your voice channel."),
        };
        if request.edit_response(&ctx.http, response).await.is_err() {
            ops::record("Could not deliver the slash command result.");
        } else if let Some(seconds) = expiry {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(seconds)).await;
                if request.delete_response(&ctx.http).await.is_err() {
                    ops::record("Could not delete a timed image reply.");
                }
            });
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
            Route::Server(id) => id,
            admin => return self.admin_command(&ctx, reply, admin).await,
        };
        let out = match parse(&msg.content) {
            Ok(None) => return,
            Err(error) => Output::Notice(error),
            Ok(Some(command)) => {
                self.dispatch(&ctx, guild, msg.author.id, reply, command, None)
                    .await
            }
        };
        match out {
            Output::Notice(reason) => {
                if self.limits.lock().await.notice(guild, msg.author.id) {
                    send_text(&ctx.http, reply, reason).await;
                }
            }
            Output::Text(text) => send_text(&ctx.http, reply, text).await,
            Output::Preview(page, delete_after) => {
                let request = CreateMessage::new()
                    .embed(page.embed)
                    .components(page.buttons)
                    .allowed_mentions(CreateAllowedMentions::new());
                match reply.send_message(&ctx.http, request).await {
                    Ok(sent) => {
                        if let Some(seconds) = delete_after {
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_secs(seconds)).await;
                                if sent.delete(&ctx.http).await.is_err() {
                                    ops::record("Could not delete a timed image reply.");
                                }
                            });
                        }
                    }
                    Err(_) => ops::record("Could not post image preview."),
                }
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
            " (Discord voice, image and card search)"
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
    let health = Arc::new(ops::Health::new());
    let handler = Bot {
        access,
        registered: OnceCell::new(),
        manager: manager.clone(),
        players: Arc::default(),
        health: health.clone(),
        admin: Mutex::new(()),
        limits: Mutex::default(),
        audio,
        cards: cards::Cards::default(),
        images: Images::default(),
        client: http,
    };
    let mut client = Client::builder(token, intents)
        .event_handler(handler)
        .register_songbird_with(manager)
        .await
        .map_err(discord::reason)?;
    let shards = client.shard_manager.clone();
    health.run(shards.clone()).await?;
    tokio::spawn(async move {
        if shutdown().await.is_ok() {
            shards.shutdown_all().await;
        }
    });
    client.start().await.map_err(discord::reason)
}

async fn shutdown() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {res=tokio::signal::ctrl_c()=>res,_=term.recv()=>Ok(())}
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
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
