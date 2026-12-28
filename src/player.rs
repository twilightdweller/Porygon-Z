use crate::{
    audio::{Audio, Failure, Opened},
    send_text,
    youtube::Transfer,
};
use porygon_z::{Command, Queue, Request, Source, State, local_path};
use serenity::{
    all::{ChannelId, Context, GuildId, UserId},
    async_trait,
};
use songbird::{
    Songbird,
    events::{Event, EventContext, EventData, EventHandler, TrackEvent},
    tracks::{Track, TrackHandle},
};
use std::{future::Future, path::Path, pin::Pin, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, timeout},
};

pub struct Action {
    pub command: Command,
    pub author: UserId,
    pub reply: ChannelId,
    pub response: oneshot::Sender<ActionResult>,
}

// None means loading started. The player announces the outcome in the request
// channel, even if a queued track starts after the interaction has expired.
type ActionResult = Result<Option<String>, &'static str>;

// A fresh receiver per track makes late callbacks after a skip harmless.
struct Finished(mpsc::UnboundedSender<bool>, bool);

#[async_trait]
impl EventHandler for Finished {
    async fn act(&self, _: &EventContext<'_>) -> Option<Event> {
        let _ = self.0.send(self.1);
        None
    }
}

enum Job {
    Idle,
    Opening(Pin<Box<dyn Future<Output = Opened> + Send>>),
    Live(TrackHandle, mpsc::UnboundedReceiver<bool>, Option<Transfer>),
    Limited(Instant),
}

enum Update {
    Loaded(Opened),
    Ended(bool),
}

impl Job {
    async fn wait(&mut self) -> Update {
        match self {
            Self::Opening(future) => Update::Loaded(future.await),
            Self::Live(_, events, _) => Update::Ended(events.recv().await.unwrap_or(true)),
            _ => std::future::pending().await,
        }
    }

    fn cancel(&mut self) {
        if let Self::Live(handle, ..) = self {
            let _ = handle.stop();
        }
        // Dropping the loading future also kills an outstanding yt-dlp child.
        *self = Self::Idle;
    }
}

pub struct Player {
    ctx: Context,
    guild: GuildId,
    manager: Arc<Songbird>,
    audio: Audio,
    queue: Queue,
    job: Job,
    changed: Instant,
    alone: Option<Instant>,
}

impl Player {
    pub fn new(ctx: Context, guild: GuildId, manager: Arc<Songbird>, audio: Audio) -> Self {
        Self {
            ctx,
            guild,
            manager,
            audio,
            queue: Queue::default(),
            job: Job::Idle,
            changed: Instant::now(),
            alone: None,
        }
    }

    pub async fn run(mut self, mut commands: mpsc::Receiver<Action>) {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                action = commands.recv() => {
                    let Some(action) = action else { self.leave().await; break };
                    if !action.response.is_closed() {
                        let result = self.execute(action.command, action.author, action.reply).await;
                        let _ = action.response.send(result);
                    }
                }
                update = self.job.wait() => self.update(update).await,
                _ = tick.tick(), if self.queue.voice().is_some() => {
                    if self.should_leave() { self.leave().await }
                }
            }
        }
    }

    fn notify(&self, reply: ChannelId, text: impl Into<String>) {
        let http = self.ctx.http.clone();
        let message = text.into();
        tokio::spawn(async move { send_text(&http, reply, message).await });
    }

    fn user_channel(&self, user: UserId) -> Option<u64> {
        let guild = self.ctx.cache.guild(self.guild)?;
        guild.voice_states.get(&user)?.channel_id.map(|id| id.get())
    }

    fn should_leave(&mut self) -> bool {
        let Some(voice) = self.queue.voice() else {
            return false;
        };
        let idle = self.changed.elapsed().as_secs();
        match self.queue.state() {
            State::Idle if idle >= 90 => return true,
            State::Paused | State::Limited if idle >= 900 => return true,
            _ => {}
        }
        let me = self.ctx.cache.current_user().id;
        let Some(guild) = self.ctx.cache.guild(self.guild) else {
            return false;
        };
        let channel = Some(ChannelId::new(voice));
        if guild.voice_states.get(&me).and_then(|v| v.channel_id) != channel {
            return idle > 5;
        }
        let humans = guild.voice_states.values().any(|v| {
            v.channel_id == channel
                && v.user_id != me
                && !v.member.as_ref().is_some_and(|m| m.user.bot)
        });
        if humans {
            self.alone = None;
            return false;
        }
        self.alone
            .get_or_insert_with(Instant::now)
            .elapsed()
            .as_secs()
            >= 60
    }

    async fn execute(
        &mut self,
        command: Command,
        author: UserId,
        reply: ChannelId,
    ) -> ActionResult {
        let channel = self.queue.check(self.user_channel(author))?;
        let message = match command {
            Command::Add(source) => {
                if let Source::Local(name) = &source {
                    local_path(Path::new("media"), name)?;
                }
                if self.queue.voice().is_none() {
                    let join = self.manager.join(self.guild, ChannelId::new(channel));
                    let Ok(Ok(call)) = timeout(Duration::from_secs(25), join).await else {
                        self.leave().await;
                        return Err(
                            "Could not join voice. Check Connect, Speak and the host's UDP access.",
                        );
                    };
                    let _ = call.lock().await.deafen(true).await;
                    if self.user_channel(author) != Some(channel) {
                        self.leave().await;
                        return Err(
                            "You changed voice channels while I was connecting. Try again.",
                        );
                    }
                }
                let position = self.queue.add(
                    channel,
                    Request {
                        source,
                        reply: reply.get(),
                    },
                )?;
                if position == 0 {
                    self.load_front();
                    return Ok(None);
                }
                format!("Queued at position {position}.")
            }
            Command::Queue | Command::Now => self.queue.describe(command == Command::Queue),
            Command::Pause => {
                let Job::Live(handle, ..) = &self.job else {
                    return Err("Nothing is playing.");
                };
                self.queue.pause()?;
                if handle.pause().is_err() {
                    self.advance();
                    return Err("That track already ended.");
                }
                self.changed = Instant::now();
                "Paused.".into()
            }
            Command::Resume => {
                if let Job::Limited(until) = &self.job
                    && *until > Instant::now()
                {
                    return Ok(Some(format!(
                        "Try again in {} seconds.",
                        until.duration_since(Instant::now()).as_secs() + 1
                    )));
                }
                if self.queue.resume()? == State::Loading {
                    self.load_front();
                    return Ok(None);
                }
                let Job::Live(handle, ..) = &self.job else {
                    return Err("Nothing is paused.");
                };
                if handle.play().is_err() {
                    self.advance();
                    return Err("That track already ended.");
                }
                self.changed = Instant::now();
                "Resumed.".into()
            }
            Command::Skip => {
                if self.queue.current().is_none() {
                    return Err("The queue is empty.");
                }
                self.advance();
                "Skipped.".into()
            }
            Command::Stop => {
                if self.queue.voice().is_none() {
                    return Err("I'm not in voice.");
                }
                self.leave().await;
                "Cleared the queue and left voice.".into()
            }
            _ => return Err("Use /help to see the commands."),
        };
        Ok(Some(message))
    }

    fn load_front(&mut self) {
        self.changed = Instant::now();
        if let Some(item) = self.queue.current() {
            self.job = Job::Opening(Box::pin(self.audio.clone().open(item.source.clone())));
        }
    }

    fn advance(&mut self) {
        self.job.cancel();
        self.queue.advance();
        self.load_front();
    }

    async fn update(&mut self, update: Update) {
        let Some(item) = self.queue.current() else {
            return;
        };
        let reply = ChannelId::new(item.reply);
        match update {
            Update::Loaded(Ok((input, title, transfer))) => {
                let Some(call) = self.manager.get(self.guild) else {
                    self.leave().await;
                    return;
                };
                let mut track = Track::new(input);
                let (tx, rx) = mpsc::unbounded_channel();
                for (event, failed) in [(TrackEvent::End, false), (TrackEvent::Error, true)] {
                    track.events.add_event(
                        EventData::new(Event::Track(event), Finished(tx.clone(), failed)),
                        Duration::ZERO,
                    );
                }
                let mut call = call.lock().await;
                if call.current_channel() != self.queue.voice().map(|id| ChannelId::new(id).into())
                {
                    drop(call);
                    self.leave().await;
                    return;
                }
                self.job = Job::Live(call.play_only(track), rx, transfer);
                self.changed = Instant::now();
                self.queue.playing(title);
                self.notify(reply, self.queue.describe(false));
            }
            Update::Loaded(Err(Failure::Wait(deadline))) => {
                self.job = Job::Limited(deadline);
                self.queue.limited();
                self.changed = Instant::now();
                self.notify(reply, "YouTube is limiting requests. The queue is paused. Use /resume in a minute or /skip.");
            }
            Update::Loaded(Err(Failure::Skip(reason))) => {
                self.notify(reply, reason);
                self.advance();
            }
            Update::Ended(failed) => {
                let failure = match &mut self.job {
                    Job::Live(_, _, Some(transfer)) => transfer.finish().await,
                    _ => None,
                };
                if let Some(Failure::Wait(deadline)) = failure {
                    self.audio.limit_until(deadline).await;
                    self.job = Job::Limited(deadline);
                    self.queue.limited();
                    self.changed = Instant::now();
                    self.notify(reply, "YouTube paused the stream due to a rate limit. Use /resume in a minute to restart the track or /skip.");
                    return;
                }
                if let Some(Failure::Skip(reason)) = failure {
                    self.notify(reply, reason);
                } else if failed {
                    self.notify(reply, "The audio stream failed. Moving to the next track.");
                }
                self.advance();
            }
        }
    }

    async fn leave(&mut self) {
        self.job.cancel();
        self.queue = Queue::default();
        self.alone = None;
        let _ = timeout(Duration::from_secs(8), self.manager.remove(self.guild)).await;
    }
}
