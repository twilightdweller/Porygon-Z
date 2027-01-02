use porygon_z::Command;
use serenity::all::{ConnectionStage, GuildId, ShardId, ShardManager, UserId};
use std::{
    collections::{HashMap, VecDeque},
    env,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::{sleep, timeout},
};

static ERRORS: Mutex<VecDeque<(Instant, &'static str)>> = Mutex::new(VecDeque::new());

// Only totals live here. No queries, titles, users, or per-server history.
#[derive(Default)]
pub struct Stats {
    opened: u64,
    open_ms: u128,
    failures: u64,
    stalled: u64,
    image_requests: u64,
    image_hits: u64,
    active: usize,
    peak: usize,
}

pub static STATS: LazyLock<Mutex<Stats>> = LazyLock::new(Mutex::default);

impl Stats {
    pub fn opened(&mut self, elapsed: Duration) {
        self.opened += 1;
        self.open_ms += elapsed.as_millis();
    }

    pub fn failed(&mut self, stalled: bool) {
        self.failures += 1;
        self.stalled += u64::from(stalled);
    }

    pub fn image(&mut self, hit: bool) {
        self.image_requests += 1;
        self.image_hits += u64::from(hit);
    }

    pub fn report(&self) -> String {
        let average = self
            .open_ms
            .checked_div(u128::from(self.opened))
            .map_or_else(|| "n/a".into(), |n| format!("{n} ms"));
        let rate = (self.image_hits * 100)
            .checked_div(self.image_requests)
            .map_or_else(|| "n/a".into(), |n| format!("{n}%"));
        format!(
            "Since startup\nTracks started {}  |  Mean load {average}\nPlayback failures {} ({} stalled)  |  Peak voice sessions {}\nImage cache hits {}/{} ({rate})",
            self.opened,
            self.failures,
            self.stalled,
            self.peak,
            self.image_hits,
            self.image_requests
        )
    }
}

// Also release the count when a player's task is cancelled.
pub struct Session;

impl Session {
    pub fn start() -> Self {
        let mut stats = STATS.lock().unwrap();
        stats.active += 1;
        stats.peak = stats.peak.max(stats.active);
        Self
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        STATS.lock().unwrap().active -= 1;
    }
}

// Never accept provider bodies, search terms, or formatted errors in this history.
pub fn record(reason: &'static str) {
    let mut log = ERRORS.lock().unwrap();
    if log.len() >= 8 {
        log.pop_front();
    }
    log.push_back((Instant::now(), reason));
}

pub fn recent() -> String {
    let log = ERRORS.lock().unwrap();
    if log.is_empty() {
        return "No recent errors recorded.".to_string();
    }
    log.iter()
        .rev()
        .map(|(time, error)| format!("{}s ago  {error}", time.elapsed().as_secs()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Default)]
pub struct Limits {
    users: HashMap<(GuildId, UserId), Bucket>,
    servers: HashMap<GuildId, Bucket>,
    last_sweep: Option<Instant>,
}
const WINDOW: Duration = Duration::from_secs(10);
#[derive(Clone, Copy)]
enum Cost {
    Regular,
    Media,
    Notice,
}
struct Bucket {
    start: Instant,
    total: u16,
    media: u16,
    notices: u16,
}

impl Bucket {
    fn fresh(now: Instant) -> Self {
        Self {
            start: now,
            total: 0,
            media: 0,
            notices: 0,
        }
    }
    fn permit(&mut self, cost: Cost, factor: u16, now: Instant) -> bool {
        if now.duration_since(self.start) >= WINDOW {
            *self = Self::fresh(now);
        }
        if matches!(cost, Cost::Notice) {
            if self.notices >= factor {
                return false;
            }
            self.notices += 1;
            return true;
        }
        let media = matches!(cost, Cost::Media);
        if self.total >= 12 * factor || media && self.media >= 5 * factor {
            return false;
        }
        self.total += 1;
        self.media += u16::from(media);
        true
    }
}

impl Limits {
    pub fn notice(&mut self, guild: GuildId, user: UserId) -> bool {
        self.admit(guild, user, Cost::Notice, Instant::now())
    }

    pub fn allow(&mut self, guild: GuildId, user: UserId, command: &Command) -> bool {
        if matches!(command, Command::Stop) {
            return true;
        }
        let media = matches!(
            command,
            Command::Image { .. }
                | Command::Card { .. }
                | Command::Add(_)
                | Command::PlayNext(_)
                | Command::Previous
        );
        self.allow_request(guild, user, media)
    }

    pub fn allow_request(&mut self, guild: GuildId, user: UserId, media: bool) -> bool {
        self.admit(
            guild,
            user,
            if media { Cost::Media } else { Cost::Regular },
            Instant::now(),
        )
    }

    fn admit(&mut self, guild: GuildId, user: UserId, cost: Cost, now: Instant) -> bool {
        // Reset accessed buckets exactly on expiry, sweep unused keys at most once per second.
        if self
            .last_sweep
            .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1))
        {
            self.users
                .retain(|_, b| now.duration_since(b.start) < WINDOW);
            self.servers
                .retain(|_, b| now.duration_since(b.start) < WINDOW);
            self.last_sweep = Some(now);
        }
        if self.users.len() >= 2048 && !self.users.contains_key(&(guild, user)) {
            return false;
        }
        self.users
            .entry((guild, user))
            .or_insert_with(|| Bucket::fresh(now))
            .permit(cost, 1, now)
            && self
                .servers
                .entry(guild)
                .or_insert_with(|| Bucket::fresh(now))
                .permit(cost, 5, now)
    }
}

pub struct Health {
    started: Instant,
    pub ready: AtomicBool,
    healthy: AtomicBool,
    latency: AtomicU64,
}

impl Health {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            ready: false.into(),
            healthy: false.into(),
            latency: u64::MAX.into(),
        }
    }
    pub fn status(&self) -> String {
        let count = STATS.lock().unwrap().active;
        let secs = self.started.elapsed().as_secs();
        let latency = match self.latency.load(Relaxed) {
            u64::MAX => "waiting for heartbeat".to_string(),
            n => format!("{n} ms"),
        };
        let memory = memory_mib().map_or_else(|| "unknown".into(), |m| format!("{m} MiB"));
        format!(
            "Porygon-Z v{}  |  Uptime {}h {}m {}s\nBot memory {memory}  |  Gateway {latency}\nActive voice sessions {count}",
            env!("CARGO_PKG_VERSION"),
            secs / 3600,
            secs / 60 % 60,
            secs % 60
        )
    }

    pub async fn run(self: Arc<Self>, shards: Arc<ShardManager>) -> Result<(), &'static str> {
        // No public domain is required. Only expose a boolean to the platform.
        if let Ok(value) = env::var("PORT") {
            let port = value
                .parse::<u16>()
                .map_err(|_| "Invalid health check port.")?;
            let listener = TcpListener::bind(("0.0.0.0", port))
                .await
                .map_err(|_| "Cannot bind health check port.")?;
            let state = self.clone();
            tokio::spawn(async move { state.serve(listener).await });
        }
        tokio::spawn(async move {
            let mut disconnected = Instant::now();
            let mut restart_attempted = false;
            loop {
                let (connected, latency) = shards
                    .runners
                    .lock()
                    .await
                    .get(&ShardId(0))
                    .map_or((false, None), |s| {
                        (s.stage == ConnectionStage::Connected, s.latency)
                    });
                self.latency
                    .store(latency.map_or(u64::MAX, |d| d.as_millis() as u64), Relaxed);
                if connected && self.ready.load(Relaxed) {
                    disconnected = Instant::now();
                    restart_attempted = false;
                    self.healthy.store(true, Relaxed);
                } else {
                    // Give Serenity time to resume the session before escalating to Railway.
                    if disconnected.elapsed() >= Duration::from_secs(90) && !restart_attempted {
                        restart_attempted = true;
                        record("Discord reconnect timed out. Restarting the gateway.");
                        let _ = timeout(Duration::from_secs(15), shards.restart(ShardId(0))).await;
                    }
                    if disconnected.elapsed() >= Duration::from_secs(180) {
                        self.healthy.store(false, Relaxed);
                    }
                }
                sleep(Duration::from_secs(5)).await;
            }
        });
        Ok(())
    }

    async fn serve(&self, listener: TcpListener) {
        while let Ok((stream, _)) = listener.accept().await {
            let _ = timeout(Duration::from_secs(2), self.respond(stream)).await;
        }
    }

    async fn respond(
        &self,
        mut stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    ) -> std::io::Result<()> {
        let mut request = [0; 1024];
        let mut n = 0;
        while n < request.len() && !request[..n].contains(&b'\n') {
            let num = stream.read(&mut request[n..]).await?;
            if num == 0 {
                return Ok::<(), std::io::Error>(());
            }
            n += num;
        }
        let status = if !request[..n].starts_with(b"GET /health HTTP/") {
            "404 Not Found"
        } else if self.healthy.load(Relaxed) {
            "200 OK"
        } else {
            "503 Service Unavailable"
        };
        stream
            .write_all(
                format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await
    }
}

#[cfg(target_os = "linux")]
fn memory_mib() -> Option<u64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find(|v| v.starts_with("VmRSS:"))?
        .split_whitespace()
        .nth(1)?
        .parse::<u64>()
        .ok()
        .map(|kb| kb / 1024)
}

#[cfg(windows)]
fn memory_mib() -> Option<u64> {
    use windows_sys::Win32::System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    // Both handles and the correctly sized output buffer belong to this process.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    (ok != 0).then_some(counters.WorkingSetSize as u64 / 1048576)
}
#[cfg(not(any(windows, target_os = "linux")))]
fn memory_mib() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notices_have_separate_user_and_server_limits_and_expire_between_sweeps() {
        let mut limits = Limits::default();
        let guild = GuildId::new(1);
        let now = Instant::now();
        let user = UserId::new(1);
        for id in 1..=5 {
            assert!(limits.admit(guild, UserId::new(id), Cost::Notice, now));
            assert!(!limits.admit(guild, UserId::new(id), Cost::Notice, now));
        }
        assert!(!limits.admit(guild, UserId::new(6), Cost::Notice, now));
        for _ in 0..5 {
            assert!(limits.admit(guild, user, Cost::Media, now));
        }
        let near = now + WINDOW - Duration::from_millis(5);
        assert!(!limits.admit(guild, user, Cost::Media, near));
        assert!(limits.admit(guild, user, Cost::Media, now + WINDOW));
        assert_eq!(limits.last_sweep, Some(near));
        assert!(limits.admit(guild, user, Cost::Notice, now + WINDOW));
        assert!(limits.admit(
            guild,
            user,
            Cost::Regular,
            now + WINDOW + Duration::from_secs(1)
        ));
        assert_eq!(limits.users.len(), 1);
    }

    #[test]
    fn telemetry_uses_aggregate_counts_and_handles_no_activity() {
        let mut stats = Stats::default();
        assert!(stats.report().contains("0/0 (n/a)"));
        stats.image(false);
        stats.image(true);
        stats.opened(Duration::from_millis(1500));
        stats.opened(Duration::from_millis(500));
        stats.failed(true);
        stats.failed(false);
        let report = stats.report();
        assert!(report.contains("Mean load 1000 ms"));
        assert!(report.contains("1/2 (50%)"));
        assert!(report.contains("2 (1 stalled)"));
    }

    #[test]
    fn limits_are_local_and_stop_always_works() {
        let mut limits = Limits::default();
        let guild = GuildId::new(1);
        let user = UserId::new(2);
        for _ in 0..5 {
            assert!(limits.allow(guild, user, &Command::Previous));
        }
        assert!(!limits.allow(guild, user, &Command::Previous));
        assert!(limits.allow(guild, user, &Command::Pause));
        assert!(limits.allow(guild, UserId::new(4), &Command::Previous));
        assert!(limits.allow(GuildId::new(3), user, &Command::Previous));
        for _ in 0..20 {
            limits.allow(guild, user, &Command::Queue);
        }
        assert!(limits.allow(guild, user, &Command::Stop));
    }

    #[tokio::test]
    async fn readiness_returns_only_status() {
        let health = Health::new();
        for (ready, path, code) in [
            (false, "health", 503),
            (true, "health", 200),
            (true, "private", 404),
        ] {
            health.healthy.store(ready, Relaxed);
            let (mut conn, server) = tokio::io::duplex(2048);
            conn.write_all(format!("GET /{path} HTTP/1.1\r\n\r\n").as_bytes())
                .await
                .unwrap();
            health.respond(server).await.unwrap();
            let mut response = String::new();
            conn.read_to_string(&mut response).await.unwrap();
            assert!(response.starts_with(&format!("HTTP/1.1 {code} ")));
            assert!(response.ends_with("\r\n\r\n"));
        }
    }
}
