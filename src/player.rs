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
use std::{future::Future, path::Path, pin::Pin, sync::Arc, time::Duration};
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

pub struct Inbox {
    commands: mpsc::Receiver<Action>,
    stops: mpsc::Receiver<Action>,
    id: mpsc::WeakSender<Action>,
}

enum Connection {
    Joined,
    Failed,
    Cancelled(oneshot::Sender<ActionResult>),
}

impl Inbox {
    pub fn new() -> (mpsc::Sender<Action>, mpsc::Sender<Action>, Self) {
        let (tx, commands) = mpsc::channel(32);
        let (stop, stops) = mpsc::channel(4);
        let id = tx.downgrade();
        (
            tx,
            stop,
            Self {
                commands,
                stops,
                id,
            },
        )
    }

    // Discard only work already waiting at the time of an authorized stop.
    fn clear_pending(&mut self) {
        for _ in 0..self.commands.len() {
            if let Ok(action) = self.commands.try_recv() {
                let _ = action.response.send(Err("Cancelled by /stop."));
            }
        }
    }

    async fn connect(
        &mut self,
        join: impl Future<Output = bool>,
        channel: u64,
        user_channel: impl Fn(UserId) -> Option<u64>,
    ) -> Connection {
        tokio::pin!(join);
        loop {
            tokio::select! {
                biased;
                Some(stop) = self.stops.recv() => {
                    if stop.response.is_closed() { continue; }
                    if stop.panel.is_some() {
                        let _ = stop.response.send(Err("Those controls are no longer active."));
                    } else if user_channel(stop.author) != Some(channel) {
                        let _ = stop.response.send(Err("Join my voice channel to control playback."));
                    } else {
                        self.clear_pending();
                        return Connection::Cancelled(stop.response);
                    }
                }
                ok = &mut join => return if ok { Connection::Joined } else { Connection::Failed },
            }
        }
    }
}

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

const PANEL_INTERVAL: Duration = Duration::from_secs(60);
const SAMPLE_INTERVAL: Duration = Duration::from_secs(30);
const STALL_LIMIT: Duration = Duration::from_secs(120);

fn changes_panel(command: &Command) -> bool {
    matches!(
        command,
        Command::Pause | Command::Resume | Command::Loop(_) | Command::Volume(_)
    )
}

struct Progress {
    sampled: Instant,
    moved: Instant,
    position: Duration,
    received: u64,
}

impl Progress {
    fn new(now: Instant) -> Self {
        Self {
            sampled: now,
            moved: now,
            position: Duration::ZERO,
            received: 0,
        }
    }

    // A full read-ahead buffer stops the downloader during normal playback.
    // Only abandon a stream when neither playback nor input has advanced.
    fn stalled(&mut self, now: Instant, position: Option<Duration>, received: u64) -> bool {
        self.sampled = now;
        if received > self.received || position.is_some_and(|p| p > self.position) {
            self.moved = now;
        }
        self.received = received;
        if let Some(p) = position {
            self.position = p;
        }
        now.duration_since(self.moved) >= STALL_LIMIT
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
    session: Option<ops::Session>,
    refreshed: Instant,
    progress: Progress,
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
            session: None,
            volume: 100,
            duration: None,
            panel: None,
            refreshed: Instant::now(),
            progress: Progress::new(Instant::now()),
        }
    }

    pub async fn run(
        mut self,
        mut inbox: Inbox,
        mut revoke: oneshot::Receiver<()>,
        players: Players,
    ) {
        tokio::select! {
            biased;
            _=&mut revoke=>{self.leave().await;}
            _=self.process(&mut inbox,players)=>{}
        }
    }

    async fn process(&mut self, inbox: &mut Inbox, players: Players) {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let action = tokio::select! {
                biased;
                Some(stop) = inbox.stops.recv() => stop,
                update = self.job.wait() => { self.update(update).await; continue; },
                _ = tick.tick() => {
                    if self.queue.voice().is_some(){
                        if self.should_leave(){self.leave().await}
                        else {self.maintain().await}
                    } else if self.changed.elapsed().as_secs()>=120{
                        // Admission and retirement use the same lock. Never drop an accepted command.
                        let mut slots=players.lock().await;
                        if inbox.commands.is_empty() && inbox.stops.is_empty() &&
                           slots.get(&self.guild).is_some_and(|slot|inbox.id.upgrade().is_some_and(|tx|tx.same_channel(&slot.tx))){
                            slots.remove(&self.guild);
                            return;
                        }
                    }
                    continue;
                }
                item = inbox.commands.recv() => match item {
                    Some(action) => action,
                    None => { self.leave().await; break; }
                },
            };
            if action.response.is_closed() {
                continue;
            }
            if action.panel.is_some() && action.panel != self.panel.as_ref().map(|p| p.id) {
                let _ = action
                    .response
                    .send(Err("Those controls are no longer active."));
                continue;
            }
            let refresh = changes_panel(&action.command);
            let result = self
                .execute(action.command, action.author, action.reply, inbox)
                .await;
            let changed = refresh && result.is_ok();
            let _ = action.response.send(result);
            if changed && self.panel.is_some() {
                let position = self.position().await;
                self.refresh(position);
            }
        }
    }

    fn notify(&self, reply: ChannelId, text: impl Into<String>) {
        let http = self.ctx.http.clone();
        let message = text.into();
        tokio::spawn(async move { send_text(&http, reply, message).await });
    }

    fn user_channel(ctx: &Context, id: GuildId, user: UserId) -> Option<u64> {
        let guild = ctx.cache.guild(id)?;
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
        inbox: &mut Inbox,
    ) -> ActionResult {
        let channel = self
            .queue
            .check(Self::user_channel(&self.ctx, self.guild, author))?;
        let next = matches!(command, Command::PlayNext(_));
        let message = match command {
            Command::Add(source) | Command::PlayNext(source) => {
                if let Source::Local(name) = &source {
                    local_path(Path::new("media"), name)?;
                }
                if self.queue.voice().is_none() {
                    let connected = inbox
                        .connect(
                            async {
                                timeout(Duration::from_secs(25), async {
                                    let Ok(call) = self
                                        .manager
                                        .join(self.guild, ChannelId::new(channel))
                                        .await
                                    else {
                                        return false;
                                    };
                                    let _ = call.lock().await.deafen(true).await;
                                    true
                                })
                                .await
                                .unwrap_or(false)
                            },
                            channel,
                            |user| Self::user_channel(&self.ctx, self.guild, user),
                        )
                        .await;
                    match connected {
                        Connection::Cancelled(response) => {
                            self.leave().await;
                            let _ =
                                response.send(Ok(Some("Cancelled the voice connection.".into())));
                            return Err("Voice connection cancelled.");
                        }
                        Connection::Failed => {
                            ops::STATS.lock().unwrap().failed(false);
                            self.leave().await;
                            return Err(
                                "Could not join voice. Check Connect, Speak and the host's UDP access.",
                            );
                        }
                        Connection::Joined => {}
                    }
                    if Self::user_channel(&self.ctx, self.guild, author) != Some(channel) {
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
                self.session.get_or_insert_with(ops::Session::start);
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
                self.progress = Progress::new(self.changed);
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
                inbox.clear_pending();
                self.leave().await;
                "Cleared the queue and left voice.".into()
            }
            _ => return Err("Use /help to see the commands."),
        };
        Ok(Some(message))
    }

    async fn position(&mut self) -> Option<Duration> {
        let Job::Live(handle, ..) = &self.job else {
            return None;
        };
        timeout(Duration::from_millis(250), handle.get_info())
            .await
            .ok()?
            .ok()
            .map(|info| info.position)
    }

    async fn describe(&mut self, all: bool) -> String {
        let position = self.position().await;
        self.description(all, position)
    }

    fn description(&self, all: bool, position: Option<Duration>) -> String {
        let mut text = self.queue.describe(all);
        if let Some(entry) = self.queue.current() {
            if let Some(position) = position {
                text.push_str(&format!("\n{}", panel::progress(position, self.duration)));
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

    async fn maintain(&mut self) {
        if self.queue.state() != State::Playing {
            return;
        }
        let refresh = self.refreshed.elapsed() >= PANEL_INTERVAL;
        let sample = matches!(&self.job, Job::Live(_, _, Some(_)))
            && self.progress.sampled.elapsed() >= SAMPLE_INTERVAL;
        if !sample && !refresh {
            return;
        }
        let position = self.position().await;
        if sample
            && let Job::Live(_, _, Some(stream)) = &self.job
            && self
                .progress
                .stalled(Instant::now(), position, stream.received())
        {
            let reason = "The audio stream stalled. Moving to the next track.";
            ops::record(reason);
            ops::STATS.lock().unwrap().failed(true);
            if let Some(item) = self.queue.current() {
                self.notify(ChannelId::new(item.reply), reason);
            }
            self.advance();
            return;
        }
        if refresh && position.is_some() {
            self.refresh(position);
        }
    }

    fn refresh(&mut self, position: Option<Duration>) {
        if let Some(panel) = &self.panel {
            panel.refresh(
                self.description(false, position),
                self.queue.state() == State::Paused,
            );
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
                ops::STATS.lock().unwrap().opened(self.changed.elapsed());
                self.changed = Instant::now();
                self.progress = Progress::new(self.changed);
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
                ops::STATS.lock().unwrap().failed(false);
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
                if failed || failure.is_some() {
                    ops::STATS.lock().unwrap().failed(false);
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
        self.session = None;
        self.queue = Queue::default();
        self.alone = None;
        let _ = timeout(Duration::from_secs(8), self.manager.remove(self.guild)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(user: u64, panel: Option<u64>) -> (Action, oneshot::Receiver<ActionResult>) {
        let (response, result) = oneshot::channel();
        (
            Action {
                author: UserId::new(user),
                reply: ChannelId::new(10),
                command: Command::Stop,
                panel,
                response,
            },
            result,
        )
    }

    #[tokio::test]
    async fn stop_interrupts_a_stalled_join_even_with_a_full_inbox() {
        let (tx, stop, mut inbox) = Inbox::new();
        let mut pending = Vec::new();
        for _ in 0..tx.capacity() {
            let (mut a, result) = action(1, None);
            a.command = Command::Add(Source::Tone);
            tx.try_send(a).unwrap();
            pending.push(result);
        }
        assert_eq!(tx.capacity(), 0);
        let (started, wait) = oneshot::channel();
        let join = async {
            started.send(()).unwrap();
            std::future::pending::<bool>().await
        };
        let (cancel, ack) = action(1, None);
        let scenario = async {
            tokio::join!(inbox.connect(join, 7, |_| Some(7)), async {
                wait.await.unwrap();
                stop.try_send(cancel).unwrap();
            })
        };
        let (Connection::Cancelled(reply), ()) =
            timeout(Duration::from_secs(1), scenario).await.unwrap()
        else {
            panic!("stop did not cancel join")
        };
        reply.send(Ok(None)).unwrap();
        assert!(ack.await.unwrap().is_ok());
        assert_eq!(tx.capacity(), 32);
        for result in pending {
            assert_eq!(result.await.unwrap(), Err("Cancelled by /stop."));
        }
    }

    #[tokio::test]
    async fn invalid_stops_cannot_cancel_a_connection() {
        let (_tx, stop, mut inbox) = Inbox::new();
        let (stale, stale_reply) = action(1, Some(90));
        let (outside, outside_reply) = action(2, None);
        let (abandoned, closed) = action(1, None);
        drop(closed);
        for a in [stale, outside, abandoned] {
            stop.try_send(a).unwrap();
        }
        let result = inbox
            .connect(async { true }, 7, |u| {
                Some(if u.get() == 1 { 7 } else { 8 })
            })
            .await;
        assert!(matches!(result, Connection::Joined));
        assert!(stale_reply.await.unwrap().is_err());
        assert!(outside_reply.await.unwrap().is_err());
    }

    #[test]
    fn progress_survives_read_ahead_and_transient_timeouts() {
        let start = Instant::now();
        let mut watch = Progress::new(start);
        for i in 1..=10 {
            let elapsed = SAMPLE_INTERVAL * i;
            assert!(!watch.stalled(start + elapsed, Some(elapsed), 100));
        }
        let last = start + SAMPLE_INTERVAL * 10;
        assert!(!watch.stalled(last + SAMPLE_INTERVAL, None, 100));
        assert!(!watch.stalled(last + STALL_LIMIT, None, 101));
        assert!(!watch.stalled(last + STALL_LIMIT * 2 - Duration::from_secs(1), None, 101));
        assert!(watch.stalled(last + STALL_LIMIT * 2, None, 101));
        let resumed = last + Duration::from_secs(700);
        let mut watch = Progress::new(resumed);
        assert!(!watch.stalled(resumed + SAMPLE_INTERVAL, None, 101));
    }

    #[test]
    fn progress_reads_and_queue_edits_do_not_trigger_panel_requests() {
        for cmd in [
            Command::Now,
            Command::Queue,
            Command::Shuffle,
            Command::Add(Source::Tone),
        ] {
            assert!(!changes_panel(&cmd));
        }
        for cmd in [
            Command::Pause,
            Command::Resume,
            Command::Volume(50),
            Command::Loop(porygon_z::LoopMode::Track),
        ] {
            assert!(changes_panel(&cmd));
        }
        assert_eq!(PANEL_INTERVAL.as_secs(), 60);
    }
}
