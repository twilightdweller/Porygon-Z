use porygon_z::Command;
use serenity::all::{ConnectionStage, GuildId, ShardId, ShardManager, UserId};
use std::{
    collections::{HashMap, VecDeque},
    env,
    sync::{
        Arc, Mutex,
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
}
struct Bucket {
    start: Instant,
    total: u16,
    media: u16,
}

impl Bucket {
    fn fresh(now: Instant) -> Self {
        Self {
            start: now,
            total: 0,
            media: 0,
        }
    }
    fn permit(&mut self, media: bool, factor: u16) -> bool {
        if self.total >= 12 * factor || media && self.media >= 5 * factor {
            return false;
        }
        self.total += 1;
        self.media += u16::from(media);
        true
    }
}

impl Limits {
    pub fn allow(&mut self, guild: GuildId, user: UserId, command: &Command) -> bool {
        if matches!(command, Command::Stop) {
            return true;
        }
        let active = |b: &Bucket| b.start.elapsed() < Duration::from_secs(10);
        self.users.retain(|_, b| active(b));
        self.servers.retain(|_, b| active(b));
        if self.users.len() >= 2048 && !self.users.contains_key(&(guild, user)) {
            return false;
        }
        let media = matches!(
            command,
            Command::Image { .. } | Command::Add(_) | Command::PlayNext(_) | Command::Previous
        );
        let now = Instant::now();
        self.users
            .entry((guild, user))
            .or_insert_with(|| Bucket::fresh(now))
            .permit(media, 1)
            && self
                .servers
                .entry(guild)
                .or_insert_with(|| Bucket::fresh(now))
                .permit(media, 5)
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
    pub fn status(&self, count: usize) -> String {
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
