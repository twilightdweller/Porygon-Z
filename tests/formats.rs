//! Optional media compatibility test. No network or copyrighted fixtures.
//! Set FFMPEG to an ffmpeg executable, then run cargo test --test formats -- --ignored.
use songbird::input::{
    Input,
    codecs::{get_codec_registry, get_probe},
};
use std::{
    env,
    io::Write,
    process::{Command, Stdio},
};

#[tokio::test]
#[ignore = "requires a separate FFmpeg installation to generate fixtures"]
async fn songbird_decodes_local_and_youtube_container_formats() {
    let ffmpeg = env::var_os("FFMPEG").unwrap_or_else(|| "ffmpeg".into());
    for (container, codec) in [
        ("webm", "libopus"),
        ("mp4", "aac"),
        ("ogg", "libvorbis"),
        ("ogg", "libopus"),
        ("flac", "flac"),
        ("mp3", "libmp3lame"),
    ] {
        let mut encoder = Command::new(&ffmpeg);
        encoder.args(["-v", "error", "-i", "pipe:0", "-c:a", codec]);
        if container == "mp4" {
            encoder.args(["-movflags", "frag_keyframe+empty_moov"]);
        }
        let mut child = encoder
            .args(["-f", container, "pipe:1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&porygon_z::tone())
            .unwrap();
        let fixture = child.wait_with_output().unwrap();
        assert!(fixture.status.success(), "FFmpeg could not encode {codec}");
        let mut input = Input::from(fixture.stdout)
            .make_playable_async(get_codec_registry(), get_probe())
            .await
            .unwrap();
        let track = input.parsed_mut().unwrap();
        let mut frames = 0;
        while let Ok(packet) = track.format.next_packet() {
            if packet.track_id() == track.track_id {
                frames += track.decoder.decode(&packet).unwrap().frames();
            }
        }
        println!("{codec} in {container} decoded {frames} samples");
        assert!(frames >= 22000, "short decode for {container} / {codec}");
    }
}
