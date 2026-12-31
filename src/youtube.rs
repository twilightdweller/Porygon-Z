//! Keep stream selection and the media request in one yt-dlp process.
//! Only its audio bytes cross into Songbird. Never relay raw stderr or signed URLs.
use crate::audio::{Failure, Opened, prepare};
use base64::{Engine, engine::general_purpose::STANDARD};
use porygon_z::{rate_limited, tone, video_id};
use serenity::async_trait;
use songbird::input::{AsyncAdapterStream, AsyncMediaSource, AudioStream, Input, LiveInput};
use std::{
    io::{self, SeekFrom},
    pin::Pin,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncSeek, AsyncWriteExt, BufReader, ReadBuf},
    process::{Child, Command},
    sync::oneshot,
    task::JoinHandle,
    time::{Instant, timeout},
};

#[cfg(test)]
#[path = "stream_tests.rs"]
mod offline_media;

// Drain the downloader independently of the voice clock. At 160 kbit/s this
// lets about seven minutes of compressed audio arrive before backpressure.
const READ_AHEAD: usize = 8 * 1024 * 1024;
const MIN_READ_AHEAD: usize = 256 * 1024;
const MAX_LINE: usize = 16 * 1024;
const AUDIO_FORMAT: &str =
    "bestaudio[ext=webm][acodec=opus][protocol=https]/bestaudio[protocol=https]";

fn read_ahead(expected: Option<u64>, ceiling: usize) -> usize {
    // Keep room for a final adapter chunk. Unknown and long tracks keep the
    // full window to avoid keeping a slow download open longer than necessary.
    expected
        .and_then(|size| usize::try_from(size).ok())
        .map_or(ceiling, |n| {
            n.saturating_add(32 * 1024).max(MIN_READ_AHEAD).min(ceiling)
        })
}

const TOOL_ENV: &[&str] = &[
    "PATH",
    "TEMP",
    "TMP",
    "TMPDIR",
    "SystemRoot",
    "WINDIR",
    "PATHEXT",
    "HOME",
    "LANG",
    "LC_ALL",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

fn tool(exe: &str) -> Command {
    let mut cmd = Command::new(exe);
    cmd.kill_on_drop(true).stdin(Stdio::null()).env_clear();
    for &key in TOOL_ENV {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd
}

fn resolver() -> Command {
    let mut cmd = tool("yt-dlp");
    cmd.args(["--ignore-config", "--no-plugin-dirs", "--no-cache-dir"]);
    cmd
}

async fn version(mut command: Command) -> Option<String> {
    timeout(Duration::from_secs(5), async {
        let mut child = command
            .arg("--version")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut bytes = Vec::new();
        child
            .stdout
            .take()?
            .take(4097)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        if bytes.len() > 4096 || !child.wait().await.ok()?.success() {
            return None;
        }
        String::from_utf8(bytes)
            .ok()
            .filter(|s| !s.trim().is_empty())
    })
    .await
    .ok()
    .flatten()
}

pub async fn check_tools() -> Result<(), &'static str> {
    if version(resolver()).await.is_none() {
        return Err("yt-dlp is unavailable. Run setup or install yt-dlp with its default extras.");
    }
    for (exe, minimum) in [("deno", (2, 3)), ("node", (22, 0))] {
        if let Some(version) = version(tool(exe)).await {
            let mut numbers = version
                .trim_start_matches("deno ")
                .trim_start_matches('v')
                .split('.');
            let mut next = || {
                numbers
                    .next()
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(0)
            };
            if (next(), next()) >= minimum {
                return Ok(());
            }
        }
    }
    Err("Install Deno 2.3+ or Node.js 22+ for YouTube support.")
}

fn stream_command() -> Command {
    let mut cmd = resolver();
    cmd.args([
        "--no-playlist",
        "--no-progress",
        "--js-runtimes",
        "node",
        "--retries",
        "3",
        "--retry-sleep",
        "http:exp=1:4",
        "--fragment-retries",
        "0",
        "--extractor-retries",
        "0",
        "--socket-timeout",
        "25",
        "--encoding",
        "utf-8",
        "--buffer-size",
        "32K",
        "--no-resize-buffer",
        "--downloader",
        "native",
        "--no-simulate",
        "-f",
        AUDIO_FORMAT,
        "--print",
        "before_dl:PZD:%(duration)s:%(id)s",
        "--print",
        "before_dl:PZB:%(filesize)s",
        "--print",
        "before_dl:PZ:%(title)j",
        "--output",
        "-",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    cmd
}

// The player owns this handle during playback. Dropping a loading or active track
// terminates the child, including while the decoder is blocked waiting for bytes.
pub struct Transfer {
    pub duration: Option<Duration>,
    pub video: Option<String>,
    child: Box<Child>,
    report: JoinHandle<Report>,
    received: Arc<AtomicU64>,
    started: Instant,
    diagnostic: bool,
    #[cfg(test)]
    capacity: usize,
}

const TRUNCATED: &str =
    "The audio transfer stopped early. The connection closed before the track finished.";
const UNRECOGNIZED: &str = "The audio downloader failed. The host console has a playback report.";

#[derive(Default)]
struct Report {
    expected: Option<u64>,
    failure: Option<Failure>,
    status: Option<u16>,
    os_error: Option<u32>,
    selected: bool,
}

impl Report {
    fn error(&mut self, line: &str) {
        let lower = line.to_ascii_lowercase();
        let code = |prefix: &str| -> Option<u32> {
            let (_, after) = lower.split_once(prefix)?;
            after
                .split(|c: char| !c.is_ascii_digit())
                .next()?
                .parse()
                .ok()
        };
        self.status = code("http error ")
            .or_else(|| code("status code: "))
            .filter(|n| (400..600).contains(n))
            .map(|n| n as u16)
            .or(self.status);
        self.os_error = code("[winerror ")
            .or_else(|| code("[errno "))
            .or(self.os_error);
        let failure = classify(&lower);
        // A final generic "giving up" line must not bury the original cause.
        if !matches!(self.failure, Some(Failure::Wait(_)))
            && (self.failure.is_none() || !matches!(failure, Failure::Skip(UNRECOGNIZED)))
        {
            self.failure = Some(failure);
        }
    }

    fn result(&self, received: u64, failed: bool) -> Option<Failure> {
        if let Some(failure) = self.failure
            && !matches!(failure, Failure::Skip(UNRECOGNIZED))
        {
            return Some(failure);
        }
        if self.expected.is_some_and(|n| received < n) {
            return Some(Failure::Skip(TRUNCATED));
        }
        if self.expected.is_some_and(|n| received > n) {
            return Some(Failure::Skip(
                "The audio transfer returned more data than expected.",
            ));
        }
        self.failure
            .or_else(|| failed.then_some(Failure::Skip(UNRECOGNIZED)))
    }

    fn summary(&self, error: Failure, bytes: u64, seconds: u64, exit: Option<i32>) -> String {
        let reason = match error {
            Failure::Skip(s) => s,
            Failure::Wait(_) => "YouTube rate limit.",
        };
        let stage = if bytes > 0 {
            "stream"
        } else if self.selected {
            "download"
        } else {
            "lookup"
        };
        format!(
            "Porygon-Z {} | {stage} | {seconds}s | received {bytes} of {} bytes | exit {} | HTTP {} | OS {}\n{reason}",
            env!("CARGO_PKG_VERSION"),
            self.expected.map_or_else(|| "?".into(), |n| n.to_string()),
            exit.map_or_else(|| "?".into(), |n| n.to_string()),
            self.status.map_or_else(|| "-".into(), |n| n.to_string()),
            self.os_error.map_or_else(|| "-".into(), |n| n.to_string()),
        )
    }
}

impl Transfer {
    pub fn received(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    pub async fn finish(&mut self) -> Option<Failure> {
        let status = timeout(Duration::from_secs(1), self.child.wait())
            .await
            .ok()
            .and_then(Result::ok);
        let report = timeout(Duration::from_millis(500), &mut self.report)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let received = self.received.load(Ordering::Relaxed);
        let failure = report.result(received, status.is_none_or(|s| !s.success()))?;
        if !self.diagnostic {
            // Only fixed messages and counters leave this module. Do not log
            // user searches, video titles, signed stream URLs or raw stderr.
            let line = report.summary(
                failure,
                received,
                self.started.elapsed().as_secs(),
                status.and_then(|s| s.code()),
            );
            eprintln!("{line}");
            #[cfg(windows)]
            let _ = std::fs::write("playback.log", &line);
        }
        Some(failure)
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        self.report.abort();
    }
}

fn classify(line: &str) -> Failure {
    if rate_limited(line) {
        return Failure::Wait(Instant::now() + Duration::from_secs(60));
    }
    let lower = line.to_ascii_lowercase();
    Failure::Skip(
        if lower.contains("sign in") || lower.contains("login required") {
            "YouTube requires sign-in for this request."
        } else if lower.contains("http error 403") || lower.contains("status code: 403") {
            "YouTube refused the stream (HTTP 403). Check the video's availability or update yt-dlp."
        } else if lower.contains("requested format") || lower.contains("no video formats") {
            "YouTube returned no supported audio format for this video."
        } else if lower.contains("private video")
            || lower.contains("video unavailable")
            || lower.contains("not available in your country")
        {
            "This video is private, unavailable or region restricted."
        } else if lower.contains("bytes read") && lower.contains("expected")
            || lower.contains("incompleteread")
            || lower.contains("content too short")
            || lower.contains("unexpected eof")
            || lower.contains("no data blocks")
            || lower.contains("did not get any data")
        {
            TRUNCATED
        } else if lower.contains("broken pipe")
            || lower.contains("winerror 109")
            || lower.contains("unable to write data")
        {
            "The audio pipe closed while the downloader was still writing."
        } else if lower.contains("connection reset")
            || lower.contains("connection aborted")
            || lower.contains("forcibly closed")
            || lower.contains("remote end closed")
            || lower.contains("winerror 10054")
            || lower.contains("winerror 10053")
        {
            "The connection to the audio server dropped during playback."
        } else if lower.contains("http error 5") {
            "The YouTube audio server returned a server error."
        } else if lower.contains("certificate verify failed")
            || lower.contains("certificate_verify_failed")
        {
            "Could not verify the audio server's TLS certificate. Check the host's clock and network."
        } else if lower.contains("timed out") || lower.contains("timeout") {
            "YouTube timed out while serving the audio."
        } else if lower.contains("resolve")
            || lower.contains("getaddrinfo")
            || lower.contains("connection refused")
            || lower.contains("winerror 10013")
        {
            "The bot could not connect to YouTube. Check the host's network."
        } else if lower.contains("challenge") || lower.contains("javascript runtime") {
            "YouTube playback needs a working JavaScript runtime. Run Check.cmd."
        } else {
            UNRECOGNIZED
        },
    )
}

type TrackInfo = (String, Option<Duration>, Option<String>, Option<u64>);

// Always drain stderr, including oversized and malformed lines. Truncating
// a line into multiple records could accidentally reinterpret its suffix.
async fn next_record<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    bytes: &mut Vec<u8>,
) -> io::Result<bool> {
    bytes.clear();
    let mut oversized = false;
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            return Ok(!oversized && !bytes.is_empty());
        }
        let end = buf.iter().position(|&b| b == b'\n');
        let n = end.unwrap_or(buf.len());
        oversized |= bytes.len() + n > MAX_LINE;
        if !oversized {
            bytes.extend_from_slice(&buf[..n]);
        }
        reader.consume(n + usize::from(end.is_some()));
        if end.is_some() {
            if !oversized {
                return Ok(true);
            }
            oversized = false;
            bytes.clear();
        }
    }
}

async fn read_messages(
    stderr: impl AsyncRead + Unpin,
    title: oneshot::Sender<TrackInfo>,
) -> Report {
    let mut reader = BufReader::new(stderr);
    let mut bytes = Vec::with_capacity(512);
    let mut title = Some(title);
    let mut duration = None;
    let mut video = None;
    let mut report = Report::default();
    while let Ok(true) = next_record(&mut reader, &mut bytes).await {
        let Ok(line) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let line = line.trim_end_matches('\r');
        if let Some(raw) = line.strip_prefix("PZD:") {
            if let Some((seconds, id)) = raw.split_once(':') {
                duration = seconds
                    .parse()
                    .ok()
                    .and_then(|v| Duration::try_from_secs_f64(v).ok())
                    .filter(|d| !d.is_zero());
                let url = format!("https://www.youtube.com/watch?v={id}");
                if allowed(&url) {
                    video = Some(url);
                }
            }
        } else if let Some(raw) = line.strip_prefix("PZB:") {
            report.expected = raw.trim().parse().ok().filter(|n| *n > 0);
        } else if let Some(raw) = line.strip_prefix("PZ:") {
            report.selected = true;
            if let Ok(text) = serde_json::from_str::<String>(raw)
                && let Some(tx) = title.take()
            {
                let _ = tx.send((text, duration, video.take(), report.expected));
            }
        } else if line.starts_with("ERROR:") {
            report.error(line);
        }
    }
    report
}

// Songbird bridges the asynchronous, non-seekable pipe to its synchronous
// demuxer with a bounded buffer. A paused track applies backpressure to yt-dlp.
struct Pipe<R>(R, Arc<AtomicU64>);

impl<R: AsyncRead + Unpin> AsyncRead for Pipe<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let initial = buf.filled().len();
        let result = Pin::new(&mut self.0).poll_read(cx, buf);
        self.1
            .fetch_add((buf.filled().len() - initial) as u64, Ordering::Relaxed);
        result
    }
}

impl<R: Unpin> AsyncSeek for Pipe<R> {
    fn start_seek(self: Pin<&mut Self>, _: SeekFrom) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn poll_complete(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Poll::Ready(Err(io::ErrorKind::Unsupported.into()))
    }
}

#[async_trait]
impl<R: AsyncRead + Send + Sync + Unpin> AsyncMediaSource for Pipe<R> {
    fn is_seekable(&self) -> bool {
        false
    }
    async fn byte_len(&self) -> Option<u64> {
        None
    }
}

fn allowed(target: &str) -> bool {
    if target.chars().any(char::is_control) {
        return false;
    }
    if let Some(query) = target.strip_prefix("ytsearch1:") {
        return !query.trim().is_empty() && query.chars().count() <= 500 && !query.contains("://");
    }
    video_id(target).is_some_and(|id| target == format!("https://www.youtube.com/watch?v={id}"))
}

pub async fn open(target: &str, fallback: String) -> Opened {
    if !allowed(target) {
        return Err(Failure::Skip("Use a YouTube link or search words."));
    }
    let mut cmd = stream_command();
    cmd.args(["--", target]);
    start(cmd, fallback, None, READ_AHEAD).await
}

async fn start(
    mut cmd: Command,
    fallback: String,
    fixture: Option<Vec<u8>>,
    capacity: usize,
) -> Opened {
    let missing = Failure::Skip("Could not launch yt-dlp. Run Check.cmd.");
    let mut child = cmd.spawn().map_err(|_| missing)?;
    let stdout = child.stdout.take().ok_or(missing)?;
    let stderr = child.stderr.take().ok_or(missing)?;
    let (tx, rx) = oneshot::channel();
    let mut transfer = Transfer {
        duration: None,
        video: None,
        child: Box::new(child),
        report: tokio::spawn(read_messages(stderr, tx)),
        received: Arc::new(AtomicU64::new(0)),
        started: Instant::now(),
        diagnostic: fixture.is_some(),
        #[cfg(test)]
        capacity,
    };
    if let Some(data) = fixture {
        let mut stdin = transfer.child.stdin.take().ok_or(missing)?;
        stdin.write_all(&data).await.map_err(|_| missing)?;
    }
    let mut stdout = BufReader::new(stdout);
    // Keep the first bytes intact. Distinguish upstream refusal from codec errors.
    match timeout(Duration::from_secs(40), stdout.fill_buf()).await {
        Ok(Ok(buf)) if !buf.is_empty() => {}
        Err(_) => {
            return Err(Failure::Skip(
                "YouTube did not start sending audio within 40 seconds.",
            ));
        }
        _ => {
            return Err(transfer
                .finish()
                .await
                .unwrap_or(Failure::Skip("YouTube returned no audio for that video.")));
        }
    }
    let (title, duration, video, expected) = timeout(Duration::from_millis(250), rx)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or((fallback, None, None, None));
    let capacity = read_ahead(expected, capacity);
    #[cfg(test)]
    {
        transfer.capacity = capacity;
    }
    let stream =
        AsyncAdapterStream::new(Box::new(Pipe(stdout, transfer.received.clone())), capacity);
    let source = Input::Live(
        LiveInput::Raw(AudioStream {
            input: Box::new(stream),
        }),
        None,
    );
    let input = match prepare(source).await {
        Ok(input) => input,
        Err(err) => return Err(transfer.finish().await.unwrap_or(err)),
    };
    transfer.duration = duration;
    transfer.video = video;
    Ok((input, title, Some(Box::new(transfer))))
}

// An inline generated tone exercises the same CLI, pipes and demuxer without
// requesting any network resource. Only this check accepts in-memory fixtures.
pub async fn check_stream() -> Result<(), &'static str> {
    let wav = tone();
    let fixture = serde_json::json!({
        "id": "T3stID___01", "title": "Porygon-Z diagnostic", "extractor": "youtube", "extractor_key": "Youtube",
        "webpage_url":"https://www.youtube.com/watch?v=T3stID___01",
        "formats": [{
            "url": format!("data:audio/wav;base64,{}", STANDARD.encode(&wav)),
            "protocol":"https", "ext":"wav", "format_id":"test", "vcodec":"none",
            "acodec":"pcm_s16le", "filesize":wav.len(), "abr":768
        }]
    });
    let mut cmd = stream_command();
    cmd.args(["--load-info-json", "-"]).stdin(Stdio::piped());
    let err = "The offline yt-dlp audio pipe test failed. Check the playback tools.";
    let (mut input, title, mut transfer) = start(
        cmd,
        String::new(),
        Some(fixture.to_string().into_bytes()),
        READ_AHEAD,
    )
    .await
    .map_err(|_| err)?;
    if title != "Porygon-Z diagnostic" {
        return Err(err);
    }
    let count = tokio::task::spawn_blocking(move || {
        let track = input.parsed_mut().ok_or(err)?;
        let mut n = 0;
        while let Ok(packet) = track.format.next_packet() {
            n += track.decoder.decode(&packet).map_err(|_| err)?.frames();
        }
        Ok::<_, &'static str>(n)
    })
    .await
    .map_err(|_| err)??;
    if count != 24_000 || transfer.as_mut().ok_or(err)?.finish().await.is_some() {
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_tools_inherit_only_runtime_settings() {
        for cmd in [resolver(), tool("node"), tool("deno")] {
            let vars: Vec<_> = cmd
                .as_std()
                .get_envs()
                .filter(|(_, v)| v.is_some())
                .map(|(key, _)| key.to_string_lossy().to_ascii_uppercase())
                .collect();
            assert!(vars.iter().any(|key| key == "PATH"));
            assert!(vars.iter().all(|key| {
                TOOL_ENV
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(key))
            }));
            assert!(
                !vars
                    .iter()
                    .any(|key| key.starts_with("DISCORD_") || key.starts_with("RAILWAY_"))
            );
        }
    }

    #[test]
    fn limits_buffer_capacity_and_never_requests_a_video_format() {
        assert_eq!(read_ahead(None, READ_AHEAD), READ_AHEAD);
        assert_eq!(read_ahead(Some(u64::MAX), READ_AHEAD), READ_AHEAD);
        assert_eq!(read_ahead(Some(48_044), READ_AHEAD), MIN_READ_AHEAD);
        assert_eq!(read_ahead(Some(800_000), READ_AHEAD), 832_768);
        assert_eq!(read_ahead(Some(800_000), MIN_READ_AHEAD), MIN_READ_AHEAD);
        assert!(
            AUDIO_FORMAT
                .split('/')
                .all(|s| s.starts_with("bestaudio[") && s.contains("[protocol=https]"))
        );
    }

    #[tokio::test]
    async fn stderr_skips_whole_oversize_and_invalid_lines_and_keeps_draining() {
        let mut input = b"ERROR: HTTP Error 429".to_vec();
        input.extend(vec![b'x'; MAX_LINE * 5]);
        input.extend_from_slice(
            b"PZ:\"bad\"\n\xff\nPZB:987654\r\nPZ:\"valid\"\r\nERROR: HTTP Error 403",
        );
        let (tx, rx) = oneshot::channel();
        let report = read_messages(input.as_slice(), tx).await;
        let (title, _, _, bytes) = rx.await.unwrap();
        assert_eq!(title, "valid");
        assert_eq!(bytes, Some(987654));
        assert_eq!(report.status, Some(403));
        assert!(matches!(report.failure, Some(Failure::Skip(_))));
    }

    #[test]
    fn accepts_only_canonical_video_or_single_search() {
        assert!(allowed("https://www.youtube.com/watch?v=T3stID___01"));
        assert!(allowed("ytsearch1:rain sounds"));
        for bad in [
            "file:///etc/passwd",
            "data:audio/wav;base64,AA",
            "https://localhost",
            "https://www.youtube.com/watch?v=T3stID___01&x=y",
            "--exec",
            "ytsearch1:https://127.0.0.1",
            "ytsearch1:",
        ] {
            assert!(!allowed(bad));
        }
    }

    #[test]
    fn errors_are_actionable_without_revealing_signed_urls() {
        assert!(matches!(
            classify("ERROR: HTTP Error 429"),
            Failure::Wait(_)
        ));
        for (message, hint) in [
            ("HTTP Error 403: Forbidden", "403"),
            ("Sign in to confirm", "sign-in"),
            ("Requested format is not available", "format"),
            ("The read operation timed out", "timed out"),
            ("Private video", "private"),
        ] {
            let detail = format!("ERROR: {message} https://example.invalid/v?secret=x");
            let Failure::Skip(text) = classify(&detail) else {
                panic!()
            };
            assert!(text.contains(hint));
            assert!(!text.contains("secret"));
        }
    }

    #[tokio::test]
    async fn playback_metadata_uses_only_a_canonical_video_and_valid_duration() {
        let (tx, rx) = oneshot::channel();
        let source = b"PZD:125.5:Abc123_-456\nPZ:\"Title\"\n";
        read_messages(&source[..], tx).await;
        let (title, duration, url, _) = rx.await.unwrap();
        assert_eq!(title, "Title");
        assert_eq!(duration, Some(Duration::from_millis(125500)));
        assert_eq!(
            url.as_deref(),
            Some("https://www.youtube.com/watch?v=Abc123_-456")
        );
        let (tx, rx) = oneshot::channel();
        read_messages(&b"PZD:NaN:invalid\nPZ:\"Live\"\n"[..], tx).await;
        assert_eq!(rx.await.unwrap(), ("Live".to_owned(), None, None, None));
    }

    #[tokio::test]
    async fn incomplete_read_preserves_the_first_error_and_removes_private_data() {
        let text = b"PZ:\"private song\"\r\nPZB:4100000\r\nERROR: \r[download] Got error: 310000 bytes read, 3790000 more expected. https://example.invalid/watch?sig=secret\nERROR: Giving up\n";
        let (tx, rx) = oneshot::channel();
        let report = read_messages(&text[..], tx).await;
        assert_eq!(rx.await.unwrap().0, "private song");
        assert_eq!(report.expected, Some(4100000));
        let failure = report.result(310000, true).unwrap();
        assert!(matches!(failure, Failure::Skip(TRUNCATED)));
        let message = report.summary(failure, 310000, 17, Some(1));
        assert!(message.contains("received 310000 of 4100000 bytes"));
        assert!(
            !message.contains("secret")
                && !message.contains("private")
                && !message.contains("https")
        );
    }

    #[tokio::test]
    async fn reports_failed_transfers_and_keeps_rate_limits_distinct() {
        for (detail, expected) in [
            (
                "[WinError 10054] An existing connection was forcibly closed",
                "OS 10054",
            ),
            ("HTTP Error 503: Service Unavailable", "HTTP 503"),
            ("[Errno 32] Broken pipe", "OS 32"),
            ("HTTP Error 403: Forbidden", "HTTP 403"),
        ] {
            let mut report = Report::default();
            report.error(detail);
            let error = report.result(74, true).unwrap();
            let text = report.summary(error, 74, 1, Some(1));
            assert!(text.contains(expected));
            assert!(!text.contains(UNRECOGNIZED));
        }
        let (tx, _) = oneshot::channel();
        let report = read_messages(
            &b"PZB:900\nERROR: HTTP Error 429\nERROR: 74 bytes read, 826 more expected\n"[..],
            tx,
        )
        .await;
        assert!(matches!(report.result(74, true), Some(Failure::Wait(_))));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn paused_producer_resumes_without_losing_or_duplicating_bytes() {
        let (mut producer, reader) = tokio::io::duplex(4096);
        let bytes = Arc::new(AtomicU64::new(0));
        let pipe = Pipe(reader, bytes.clone());
        let mut adapter = AsyncAdapterStream::new(Box::new(pipe), READ_AHEAD);
        let frames = 32;
        let payload = tone().repeat(frames);
        let expected = payload.clone();
        let consumer = tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let mut result = Vec::new();
            adapter.read_to_end(&mut result).unwrap();
            result
        });
        producer.write_all(&payload[..310013]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!consumer.is_finished());
        producer.write_all(&payload[310013..]).await.unwrap();
        drop(producer);
        let result = timeout(Duration::from_secs(4), consumer)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(bytes.load(Ordering::Relaxed), expected.len() as u64);
        assert!(result == expected);
    }
}
