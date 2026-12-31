use super::*;
use std::{env, io::Write, process::Command as ChildCommand};

// Encode a 45-second test signal. The output must exceed the adapter buffer.
fn fixture(container: &str, codec: &str) -> Vec<u8> {
    let mut command = ChildCommand::new(env::var_os("FFMPEG").unwrap_or_else(|| "ffmpeg".into()));
    command.args([
        "-v",
        "error",
        "-i",
        "pipe:0",
        "-af",
        "aloop=loop=89:size=24000",
        "-b:a",
        "128k",
        "-c:a",
        codec,
    ]);
    if container == "mp4" {
        command.args(["-movflags", "frag_keyframe+empty_moov"]);
    }
    let mut child = command
        .args(["-f", container, "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&tone()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(output.stdout.len() > 256 * 1024);
    output.stdout
}

fn json(data: &[u8], ext: &str, acodec: &str) -> Vec<u8> {
    serde_json::json!({
        "id":"T3stID___01","title":"Stream test","extractor":"youtube","extractor_key":"Youtube",
        "webpage_url":"https://www.youtube.com/watch?v=T3stID___01",
        "formats":[{
            "url": format!("data:audio/{ext};base64,{}", STANDARD.encode(data)),
            "protocol":"https","ext":ext,"format_id":"testing","vcodec":"none",
            "acodec":acodec, "filesize":data.len(), "abr":128
        }]
    })
    .to_string()
    .into_bytes()
}

async fn run_fixture(data: Vec<u8>, capacity: usize) -> Opened {
    let mut cmd = stream_command();
    cmd.args(["--load-info-json", "-"]).stdin(Stdio::piped());
    start(cmd, String::new(), Some(data), capacity).await
}

// Keep four independent Songbird inputs live together. Use the production
// two-start throttle, then decode all four offline as fast as the host allows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FFmpeg and yt-dlp"]
async fn simultaneous_playback() {
    use crate::audio::Audio;
    use tokio::task::JoinSet;
    const STREAMS: usize = 4;
    let data = fixture("webm", "libopus");
    let info = json(&data, "webm", "opus");
    let audio = Audio::new();
    let mut starts = JoinSet::new();
    let then = Instant::now();
    for _ in 0..STREAMS {
        let request = info.clone();
        let engine = audio.clone();
        starts.spawn(async move {
            engine
                .start(run_fixture(request, READ_AHEAD))
                .await
                .unwrap()
        });
    }
    let mut live = Vec::new();
    let mut reserved = 0;
    while let Some(result) = starts.join_next().await {
        let (input, _, transfer) = result.unwrap();
        let transfer = transfer.unwrap();
        assert_eq!(
            transfer.capacity,
            read_ahead(Some(data.len() as u64), READ_AHEAD)
        );
        reserved += transfer.capacity;
        live.push((input, transfer));
    }
    assert_eq!(live.len(), STREAMS);
    assert!(reserved < READ_AHEAD * STREAMS);
    let startup = then.elapsed();
    let mut tasks = JoinSet::new();
    let gate = Arc::new(tokio::sync::Barrier::new(STREAMS));
    for (mut input, mut transfer) in live {
        let ready = gate.clone();
        tasks.spawn(async move {
            ready.wait().await;
            let n = tokio::task::spawn_blocking(move || {
                let track = input.parsed_mut().unwrap();
                let mut frames = 0;
                while let Ok(packet) = track.format.next_packet() {
                    if packet.track_id() == track.track_id {
                        frames += track.decoder.decode(&packet).unwrap().frames();
                    }
                }
                frames
            })
            .await
            .unwrap();
            assert!(transfer.finish().await.is_none());
            (transfer.received(), n)
        });
    }
    let mut total = 0;
    while let Some(result) = tasks.join_next().await {
        let (received, frames) = result.unwrap();
        assert_eq!(received, data.len() as u64);
        assert!((2_160_000..2_164_096).contains(&frames));
        total += frames;
    }
    println!(
        "{STREAMS} simultaneous streams: {total} samples, read-ahead capacity {reserved} bytes (fixed {}), startup {startup:?}, decode and finish {:?}",
        STREAMS * READ_AHEAD,
        then.elapsed() - startup
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires FFmpeg and yt-dlp"]
async fn long_streams() {
    for (container, codec, ext, acodec) in [
        ("webm", "libopus", "webm", "opus"),
        ("mp4", "aac", "m4a", "mp4a.40.2"),
    ] {
        let data = fixture(container, codec);
        let (mut input, title, mut transfer) = run_fixture(json(&data, ext, acodec), 256 * 1024)
            .await
            .unwrap();
        assert_eq!(title, "Stream test");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let frames = tokio::task::spawn_blocking(move || {
            let parsed = input.parsed_mut().unwrap();
            let mut n = 0;
            while let Ok(p) = parsed.format.next_packet() {
                if p.track_id() == parsed.track_id {
                    n += parsed.decoder.decode(&p).unwrap().frames()
                }
            }
            n
        })
        .await
        .unwrap();
        println!("{}: {} bytes, {} decoded samples", ext, data.len(), frames);
        assert!((2_160_000..2_164_096).contains(&frames));
        assert!(transfer.as_mut().unwrap().finish().await.is_none());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires FFmpeg and yt-dlp"]
async fn skip_stops_stream() {
    let data = fixture("webm", "libopus");
    let (input, _, mut transfer) = run_fixture(json(&data, "webm", "opus"), 256 * 1024)
        .await
        .unwrap();
    let child = &mut transfer.as_mut().unwrap().child;
    assert!(child.try_wait().unwrap().is_none());
    drop(transfer);
    drop(input);
    let (mut input, _, mut transfer) = run_fixture(json(&data, "webm", "opus"), 256 * 1024)
        .await
        .unwrap();
    assert!(input.parsed_mut().is_some());
    assert!(
        transfer
            .as_mut()
            .unwrap()
            .child
            .try_wait()
            .unwrap()
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires FFmpeg and yt-dlp"]
async fn read_ahead_and_short_transfer() {
    let data = fixture("webm", "libopus");
    let expected = data.len();
    for sent in [expected, expected / 2] {
        // Advertise the same full file length for both transfers. The data:
        // downloader exits with success even if the second body is too short.
        let mut info: serde_json::Value =
            serde_json::from_slice(&json(&data[..sent], "webm", "opus")).unwrap();
        info["formats"][0]["filesize"] = expected.into();
        let (mut input, _, transfer) = run_fixture(info.to_string().into_bytes(), READ_AHEAD)
            .await
            .unwrap();
        let mut transfer = transfer.unwrap();
        // Do not consume a single packet while the downloader is running.
        // The old 256 KiB ring would leave its stdout blocked here.
        timeout(Duration::from_secs(5), transfer.child.wait())
            .await
            .unwrap()
            .unwrap();
        let frames = tokio::task::spawn_blocking(move || {
            let parsed = input.parsed_mut().unwrap();
            let mut n = 0;
            while let Ok(p) = parsed.format.next_packet() {
                if p.track_id() == parsed.track_id {
                    n += parsed.decoder.decode(&p).unwrap().frames();
                }
            }
            n
        })
        .await
        .unwrap();
        let error = transfer.finish().await;
        println!("received {sent}/{expected} bytes, decoded {frames} samples, {error:?}");
        assert_eq!(transfer.received.load(Ordering::Relaxed), sent as u64);
        if sent == expected {
            assert!(error.is_none());
            assert!((2_160_000..2_164_096).contains(&frames));
        } else {
            assert!(matches!(error, Some(Failure::Skip(TRUNCATED))));
            assert!((960_000..1_200_000).contains(&frames));
        }
    }
}
