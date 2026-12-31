use super::*;
use std::{env, fs};

fn request(name: &str) -> Request {
    Request {
        source: Source::Local(name.into()),
        reply: 1,
        requester: 5,
    }
}

fn yt(value: &str) -> String {
    match parse(&format!("p!play {value}")).unwrap().unwrap() {
        Command::Add(Source::Youtube { target, .. }) => target,
        _ => panic!("expected a YouTube request"),
    }
}

#[test]
fn ignores_other_prefixes_and_unknown_commands() {
    for s in ["!help", "P!play", "hello p!test", "p!player", "p!other"] {
        assert_eq!(parse(s), Ok(None));
    }
}

#[test]
fn parses_prefix_and_aliases() {
    for (s, command) in [
        ("p!help", Command::Help),
        ("p!PING", Command::Ping),
        ("p!  Q", Command::Queue),
        ("p!np", Command::Now),
        ("p!pause", Command::Pause),
        ("p!resume", Command::Resume),
        ("p!s", Command::Skip),
        ("p!leave", Command::Stop),
        ("p!stop", Command::Stop),
        ("p!local", Command::List),
        ("p!test", Command::Add(Source::Tone)),
        (
            "p!local rain evening.wav",
            Command::Add(Source::Local("rain evening.wav".into())),
        ),
    ] {
        assert_eq!(parse(s), Ok(Some(command)));
    }
}

#[test]
fn accepts_image_number_and_non_ascii_queries() {
    assert_eq!(
        parse("p!img #2   red panda"),
        Ok(Some(Command::Image {
            query: "red panda".into(),
            index: 1,
            delete_after: None
        }))
    );
    assert_eq!(
        parse("p!i café"),
        Ok(Some(Command::Image {
            query: "café".into(),
            index: 0,
            delete_after: None
        }))
    );
    for s in ["p!image", "p!image #11 red", "p!i #0 dog", "p!img #x bird"] {
        assert!(parse(s).is_err());
    }
}

#[test]
fn rejects_multiline_and_oversize_queries() {
    assert!(parse("p!play f\nf").is_err());
    assert!(parse(&format!("p!play {}", "w".repeat(501))).is_err());
    assert!(parse(&format!("p!img {}", "w".repeat(121))).is_err());
    assert!(parse("p!play").is_err());
}

#[test]
fn canonicalizes_one_video_and_strips_list_and_tracking() {
    for link in [
        "https://YT.be.invalid/1234567890a",
        "https://youtube.com/playlist?list=abcdefghij",
        "https://youtube.com/watch?v=1234567890!",
        "https://youtu.be/123",
    ] {
        assert!(Source::youtube(link).is_err());
    }
    for link in [
        "<https://youtu.be/Abc123_-456?si=yes>",
        "http://WWW.YouTube.com/watch?list=ignored&v=Abc123_-456#t=1",
        "youtube.com/watch?v=Abc123_-456&list=abc",
        "https://music.youtube.com/watch?v=Abc123_-456",
        "https://www.youtube-nocookie.com/embed/Abc123_-456",
        "https://m.youtube.com/shorts/Abc123_-456",
        "youtu.be/Abc123_-456",
        "https://www.youtube.com/live/Abc123_-456",
    ] {
        assert_eq!(yt(link), "https://www.youtube.com/watch?v=Abc123_-456");
    }
}

#[test]
fn rejects_arbitrary_urls_and_flags() {
    for link in [
        "file:///C:/secrets",
        "//127.0.0.1/",
        "https://127.0.0.1/test",
        "https://youtube.com.attacker.org/watch?v=Abc123_-456",
        "https://youtube.com@localhost/xyz",
        "https://localhost:9000",
        "--exec",
        "--config-locations test",
        "ftp://youtube.com/test",
        r"\\host\share",
        "data:text/plain,foo",
    ] {
        assert!(Source::youtube(link).is_err(), "accepted {link}");
    }
}

#[test]
fn preserves_plain_search_as_a_single_query() {
    assert_eq!(yt("Rain & snow; test"), "ytsearch1:Rain & snow; test");
    assert_eq!(yt("weather --exec value"), "ytsearch1:weather --exec value");
}

#[test]
fn only_shared_regular_files_are_visible() {
    let root = env::temp_dir().join(format!(
        "porygon-z-media-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("dir.wav")).unwrap();
    for name in ["ok.MP3", "flat.wav", "ignore.txt", ".hidden.wav"] {
        fs::write(root.join(name), b"").unwrap();
    }
    assert_eq!(catalog(&root), vec!["flat.wav", "ok.MP3"]);
    assert!(local_path(&root, "flat.wav").is_ok());
    for bad in [
        "../flat.wav",
        "dir.wav",
        r"..\file.mp3",
        ".hidden.wav",
        "ignore.txt",
        "bad://file.mp3",
    ] {
        assert!(local_path(&root, bad).is_err());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/passwd", root.join("link.mp3")).unwrap();
        assert!(local_path(&root, "link.mp3").is_err());
        fs::remove_file(root.join("link.mp3")).unwrap();
    }
    for name in ["ok.MP3", "flat.wav", "ignore.txt", ".hidden.wav"] {
        fs::remove_file(root.join(name)).unwrap();
    }
    fs::remove_dir(root.join("dir.wav")).unwrap();
    fs::remove_dir(root).unwrap();
}

#[test]
fn enforces_same_channel_even_during_idle_grace() {
    let mut q = Queue::default();
    assert!(q.check(None).is_err());
    q.add(11, request("a")).unwrap();
    assert_eq!(q.check(Some(11)), Ok(11));
    assert!(q.add(12, request("b")).is_err());
    q.advance();
    assert!(q.check(Some(12)).is_err());
    assert_eq!(q.state(), State::Idle);
    assert!(q.current().is_none());
}

#[test]
fn skip_during_loading_keeps_fifo() {
    let mut q = Queue::default();
    assert_eq!(q.add(11, request("first")), Ok(0));
    assert_eq!(q.add(11, request("second")), Ok(1));
    q.advance();
    assert_eq!(q.state(), State::Loading);
    assert_eq!(q.current().unwrap().source.label(), "second");
    assert!(q.pause().is_err());
    q.playing("second track".into());
    assert!(q.describe(false).contains("second track"));
    q.advance();
    assert_eq!(q.state(), State::Idle);
    assert!(!q.describe(false).contains("second"));
}

#[test]
fn pause_resume_and_append_dont_restart_audio() {
    let mut q = Queue::default();
    assert!(q.resume().is_err());
    q.add(1, request("track")).unwrap();
    q.playing("current title".to_owned());
    assert_eq!(q.pause(), Ok(()));
    q.add(1, request("later")).unwrap();
    assert_eq!(q.state(), State::Paused);
    assert!(q.pause().is_err());
    assert!(!q.describe(false).contains("later"));
    assert!(q.describe(true).contains("later"));
    assert_eq!(q.resume(), Ok(State::Playing));
    assert_eq!(q.current().unwrap().source.label(), "track");
}

#[test]
fn on_throttle_preserve_current_and_pending_requests() {
    let mut q = Queue::default();
    q.add(1, request("current")).unwrap();
    q.add(1, request("next")).unwrap();
    q.limited();
    assert_eq!(q.state(), State::Limited);
    assert!(q.describe(true).contains("p!resume"));
    assert_eq!(q.resume(), Ok(State::Loading));
    assert_eq!(q.current().unwrap().source.label(), "current");
    q.limited();
    q.advance();
    assert_eq!(q.current().unwrap().source.label(), "next");
}

#[test]
fn rate_detection_distinguishes_http_from_video_ids() {
    for detail in [
        "HTTP Error 429",
        "failed with http status code: 429",
        "Too Many Requests",
        "This client is rate-limited",
    ] {
        assert!(rate_limited(detail));
    }
    assert!(!rate_limited("HTTP Error 403 for video ID: 42912345678"));
}

#[test]
fn limits_queue_and_bounds_discord_messages() {
    let mut q = Queue::default();
    for _ in 0..50 {
        q.add(3, request(&"𝄞".repeat(100))).unwrap();
    }
    assert!(q.add(3, request("overflow")).is_err());
    assert!(q.describe(true).encode_utf16().count() < 2000);
    q.advance();
    assert!(q.add(3, request("slot")).is_ok());
}

#[test]
fn cleans_pings_and_markdown() {
    let clean = safe_text("@everyone [click](https://example.org) <@123> \n test");
    assert!(!clean.contains(['@', '[', '<', '\n', '.']));
}

#[test]
fn diagnostic_audio_is_half_a_second_and_quiet() {
    let wav = tone();
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(wav.len(), 48044);
    let frames: Vec<i16> = wav[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(i16::from_le_bytes)
        .collect();
    assert_eq!(frames.len(), 24000);
    assert!(frames.iter().any(|x| x.abs() > 2700));
    assert!(frames.iter().all(|x| x.abs() <= 2800));
    assert_eq!((frames[0], frames[23999]), (0, 0));
}

#[test]
fn queue_edits_do_not_interrupt_playback_or_cross_voice_channels() {
    let mut q = Queue::default();
    assert_eq!(q.enqueue(7, request("one"), true), Ok(0));
    q.playing("one".into());
    q.add(7, request("three")).unwrap();
    assert_eq!(q.enqueue(7, request("two"), true), Ok(1));
    assert!(q.enqueue(8, request("no"), true).is_err());
    assert!(q.remove(0).is_err());
    assert!(q.remove(3).is_err());
    assert_eq!(q.remove(1).unwrap().source.label(), "two");
    assert!(q.shuffle().is_err());
    q.add(7, request("two")).unwrap();
    q.shuffle().unwrap();
    assert_eq!(q.current().unwrap().source.label(), "one");
    assert_eq!(q.state(), State::Playing);
    let mut names: Vec<_> = (1..3)
        .map(|_| q.remove(1).unwrap().source.label().to_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["three", "two"]);
}

#[test]
fn loops_repeat_clean_ends_but_never_failed_tracks_or_skips() {
    let mut q = Queue::default();
    assert!(q.previous().is_err());
    assert!(q.set_loop(LoopMode::Queue).is_err());
    q.add(5, request("first")).unwrap();
    q.add(5, request("second")).unwrap();
    q.playing("first".into());
    q.set_loop(LoopMode::Track).unwrap();
    q.finish(true);
    assert_eq!(q.current().unwrap().source.label(), "first");
    q.playing("first".into());
    q.set_loop(LoopMode::Queue).unwrap();
    q.finish(true);
    assert_eq!(q.current().unwrap().source.label(), "second");
    q.advance();
    assert_eq!(q.current().unwrap().source.label(), "first");
    q.playing("first".into());
    q.finish(false);
    assert_eq!(q.state(), State::Idle);
    assert_eq!(q.mode(), LoopMode::Off);
    q.previous().unwrap();
    assert_eq!(q.current().unwrap().source.label(), "first");
    assert!(q.previous().is_err());
}

#[test]
fn previous_replays_the_resolved_video_and_preserves_the_interrupted_track() {
    let mut q = Queue::default();
    let url = "https://www.youtube.com/watch?v=Abc123_-456";
    q.add(
        9,
        Request {
            source: Source::youtube("first").unwrap(),
            requester: 99,
            reply: 3,
        },
    )
    .unwrap();
    q.resolved_video(url.to_string());
    q.playing("resolved".into());
    q.add(9, request("second")).unwrap();
    q.advance();
    q.playing("second".into());
    q.previous().unwrap();
    let replay = q.current().unwrap();
    assert_eq!(replay.requester, 99);
    assert!(matches!(&replay.source,Source::Youtube{target,..} if target==url));
    q.advance();
    assert_eq!(q.current().unwrap().source.label(), "second");
}

#[test]
fn new_options_are_validated() {
    for cmd in [
        "volume -1",
        "volume 101",
        "remove 0",
        "remove 50",
        "loop invalid",
        "playnext",
        "image --delete 601 dog",
        "image --delete 9 dog",
    ] {
        assert!(parse(&format!("p!{cmd}")).is_err(), "{cmd}");
    }
    assert_eq!(
        parse("p!image --delete 60 #3 red fox"),
        Ok(Some(Command::Image {
            query: "red fox".into(),
            index: 2,
            delete_after: Some(60)
        }))
    );
}
