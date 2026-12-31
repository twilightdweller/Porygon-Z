use crate::{
    Players,
    audio::{Audio, Failure, Opened},
    ops,
    panel::{self, Panel},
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
use std::{
    future::Future,
    path::Path,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, timeout},
};

pub struct Action {
    pub command: Command,
    pub panel: Option<u64>,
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
    Live(
        TrackHandle,
        mpsc::UnboundedReceiver<bool>,
        Option<Box<Transfer>>,
    ),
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
    panel: Option<Panel>,
    duration: Option<Duration>,
    volume: u8,
    active: Arc<AtomicBool>,
    refreshed: Instant,
}

impl Player {
    pub fn new(
        ctx: Context,
        guild: GuildId,
        manager: Arc<Songbird>,
        audio: Audio,
        active: Arc<AtomicBool>,
    ) -> Self {
        Self {
            ctx,
            guild,
            manager,
            audio,
            queue: Queue::default(),
            job: Job::Idle,
            changed: Instant::now(),
            alone: None,
            active,
            volume: 100,
            duration: None,
            panel: None,
            refreshed: Instant::now(),
        }
    }

    pub async fn run(
        mut self,
        mut commands: mpsc::Receiver<Action>,
        mut revoke: oneshot::Receiver<()>,
        players: Players,
    ) {
        tokio::select! {
            biased;
            _=&mut revoke=>{self.leave().await;}
            _=self.process(&mut commands,players)=>{}
        }
    }

    async fn process(&mut self, commands: &mut mpsc::Receiver<Action>, players: Players) {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                action = commands.recv() => {
                    let Some(action) = action else { self.leave().await; break };
                    if !action.response.is_closed() {
                        let result=if action.panel.is_some() && action.panel!=self.panel.as_ref().map(|p|p.id){
                            Err("Those controls are no longer active.")
                        }else{self.execute(action.command,action.author,action.reply).await};
                        self.refresh().await;
                        let _ = action.response.send(result);
                    }
                }
                update = self.job.wait() => self.update(update).await,
                _ = tick.tick() => {
                    if self.queue.voice().is_some(){
                        if self.should_leave(){self.leave().await}
                        else if self.refreshed.elapsed().as_secs()>=15 {self.refresh().await}
                    } else if self.changed.elapsed().as_secs()>=120{
                        // Admission and retirement use the same lock. Never drop an accepted command.
                        let mut slots=players.lock().await;
                        if commands.is_empty() && slots.get(&self.guild).is_some_and(|slot|Arc::ptr_eq(&slot.active,&self.active)){
                            slots.remove(&self.guild);
                            return;
                        }
                    }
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
        let next = matches!(command, Command::PlayNext(_));
        let message = match command {
            Command::Add(source) | Command::PlayNext(source) => {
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
                let position = self.queue.enqueue(
                    channel,
                    Request {
                        source,
                        reply: reply.get(),
                        requester: author.get(),
                    },
                    next,
                )?;
                self.active.store(true, Relaxed);
                if position == 0 {
                    self.load_front();
                    return Ok(None);
                }
                format!("Queued at position {position}.")
            }
            Command::Queue | Command::Now => self.describe(command == Command::Queue).await,
            Command::Remove(position) => {
                let entry = self.queue.remove(position)?;
                format!(
                    "Removed #{position}  {}",
                    porygon_z::safe_text(entry.source.label())
                )
            }
            Command::Shuffle => {
                self.queue.shuffle()?;
                "Shuffled upcoming tracks.".into()
            }
            Command::Previous => {
                self.queue.previous()?;
                self.cancel();
                self.load_front();
                return Ok(None);
            }
            Command::Loop(mode) => {
                self.queue.set_loop(mode)?;
                format!("Loop mode set to {mode:?}.")
            }
            Command::Volume(percent) => {
                if self.queue.voice().is_none() {
                    return Err("Start playback first.");
                }
                if let Job::Live(handle, ..) = &self.job {
                    handle
                        .set_volume(f32::from(percent) / 100.0)
                        .map_err(|_| "That track already ended.")?;
                }
                self.volume = percent;
                format!("Volume set to {percent}%.")
            }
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

    async fn describe(&mut self, all: bool) -> String {
        let mut text = self.queue.describe(all);
        if let Some(entry) = self.queue.current() {
            if let Job::Live(handle, ..) = &self.job
                && let Ok(Ok(info)) = timeout(Duration::from_millis(250), handle.get_info()).await
            {
                text.push_str(&format!(
                    "\n{}",
                    panel::progress(info.position, self.duration)
                ));
            }
            text.push_str(&format!(
                "\nRequested by <@{}>  ·  Volume {}%  ·  Loop {:?}",
                entry.requester,
                self.volume,
                self.queue.mode()
            ));
        }
        text
    }

    async fn refresh(&mut self) {
        if self.panel.is_some() {
            let body = self.describe(false).await;
            if let Some(panel) = &self.panel {
                panel.refresh(body, self.queue.state() == State::Paused);
            }
        }
        self.refreshed = Instant::now();
    }

    fn cancel(&mut self) {
        self.job.cancel();
        self.panel = None;
        self.duration = None;
    }

    fn load_front(&mut self) {
        self.changed = Instant::now();
        if let Some(item) = self.queue.current() {
            self.job = Job::Opening(Box::pin(self.audio.clone().open(item.source.clone())));
        }
    }

    fn advance(&mut self) {
        self.cancel();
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
                self.duration = transfer.as_ref().and_then(|t| t.duration).or_else(|| {
                    let codec = &input.parsed()?.format.default_track()?.codec_params;
                    let time = codec.time_base?.calc_time(codec.n_frames?);
                    Duration::try_from_secs_f64(time.seconds as f64 + time.frac).ok()
                });
                if let Some(video) = transfer.as_ref().and_then(|t| t.video.clone()) {
                    self.queue.resolved_video(video);
                }
                let mut track = Track::new(input).volume(f32::from(self.volume) / 100.0);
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
                drop(call);
                self.panel = Some(Panel::open(
                    self.ctx.http.clone(),
                    reply,
                    self.describe(false).await,
                ));
                self.refreshed = Instant::now();
            }
            Update::Loaded(Err(Failure::Wait(deadline))) => {
                ops::record("YouTube startup rate limited.");
                self.job = Job::Limited(deadline);
                self.queue.limited();
                self.changed = Instant::now();
                self.notify(reply, "YouTube is limiting requests. The queue is paused. Use /resume in a minute or /skip.");
            }
            Update::Loaded(Err(Failure::Skip(reason))) => {
                ops::record(reason);
                self.notify(reply, reason);
                self.advance();
            }
            Update::Ended(failed) => {
                self.panel = None;
                let failure = match &mut self.job {
                    Job::Live(_, _, Some(transfer)) => transfer.finish().await,
                    _ => None,
                };
                if let Some(Failure::Wait(deadline)) = failure {
                    ops::record("YouTube stream rate limited.");
                    self.audio.limit_until(deadline).await;
                    self.job = Job::Limited(deadline);
                    self.queue.limited();
                    self.changed = Instant::now();
                    self.notify(reply, "YouTube paused the stream due to a rate limit. Use /resume in a minute to restart the track or /skip.");
                    return;
                }
                if let Some(Failure::Skip(reason)) = failure {
                    ops::record(reason);
                    self.notify(reply, reason);
                } else if failed {
                    ops::record("Playback failed.");
                    self.notify(reply, "The audio stream failed. Moving to the next track.");
                }
                self.cancel();
                self.queue.finish(!failed && failure.is_none());
                self.load_front();
            }
        }
    }

    async fn leave(&mut self) {
        self.cancel();
        self.volume = 100;
        self.changed = Instant::now();
        self.active.store(false, Relaxed);
        self.queue = Queue::default();
        self.alone = None;
        let _ = timeout(Duration::from_secs(8), self.manager.remove(self.guild)).await;
    }
}
