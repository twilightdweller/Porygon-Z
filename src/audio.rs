use crate::youtube::{self, Transfer};
use porygon_z::{Source, local_path, tone};
use songbird::input::{
    File, Input, MakePlayableError,
    codecs::{get_codec_registry, get_probe},
};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{
    sync::Mutex,
    time::{Instant, timeout},
};

#[derive(Clone)]
pub struct Audio {
    // Serialize stream startup across servers but allow concurrent playback.
    cooldown: Arc<Mutex<Instant>>,
}

#[derive(Debug, Copy, Clone)]
pub enum Failure {
    Wait(Instant),
    Skip(&'static str),
}

pub type Opened = Result<(Input, String, Option<Transfer>), Failure>;

impl Audio {
    pub fn new() -> Self {
        Self {
            cooldown: Arc::new(Mutex::new(Instant::now())),
        }
    }

    pub async fn open(self, source: Source) -> Opened {
        match source {
            Source::Tone => Ok((prepare(tone().into()).await?, "Voice test".to_owned(), None)),
            Source::Local(name) => {
                let file = local_path(Path::new("media"), &name).map_err(Failure::Skip)?;
                Ok((prepare(File::new(file).into()).await?, name, None))
            }
            Source::Youtube { target, label } => {
                let mut until = self.cooldown.lock().await;
                if *until > Instant::now() {
                    return Err(Failure::Wait(*until));
                }
                let result = youtube::open(&target, label).await;
                if let Err(Failure::Wait(deadline)) = result {
                    *until = deadline;
                }
                result
            }
        }
    }

    pub async fn limit_until(&self, deadline: Instant) {
        let mut current = self.cooldown.lock().await;
        *current = deadline.max(*current);
    }
}

pub async fn prepare(input: Input) -> Result<Input, Failure> {
    match timeout(
        Duration::from_secs(20),
        input.make_playable_async(get_codec_registry(), get_probe()),
    )
    .await
    {
        Ok(Ok(input)) => Ok(input),
        Ok(Err(MakePlayableError::Parse(_))) => Err(Failure::Skip(
            "The audio arrived, but Songbird could not decode its format.",
        )),
        Ok(Err(MakePlayableError::Create(_))) => Err(Failure::Skip(
            "The audio source could not be opened for reading.",
        )),
        Ok(Err(_)) => Err(Failure::Skip("The audio decoder failed to start.")),
        Err(_) => Err(Failure::Skip(
            "The audio decoder timed out while opening the stream.",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn songbird_decodes_tone_and_round_trips_25_opus_frames() {
        use songbird::driver::opus::{Application, Channels, Decoder, Encoder};
        use symphonia::core::audio::SampleBuffer;

        let Ok((mut input, _, _)) = Audio::new().open(Source::Tone).await else {
            panic!("could not open diagnostic audio");
        };
        let parsed = input.parsed_mut().unwrap();
        let mut samples = Vec::new();
        while let Ok(packet) = parsed.format.next_packet() {
            let decoded = parsed.decoder.decode(&packet).unwrap();
            assert_eq!(decoded.spec().rate, 48_000);
            let mut buf = SampleBuffer::<i16>::new(decoded.capacity() as u64, *decoded.spec());
            buf.copy_interleaved_ref(decoded);
            samples.extend_from_slice(buf.samples());
        }
        assert_eq!(samples.len(), 24_000);
        let mut encoder = Encoder::new(48_000, Channels::Mono, Application::Audio).unwrap();
        let mut decoder = Decoder::new(48_000, Channels::Mono).unwrap();
        for frame in samples.as_chunks::<960>().0 {
            let mut packet = [0; 4096];
            let size = encoder.encode(frame, &mut packet).unwrap();
            let mut pcm = [0i16; 960];
            assert_eq!(
                decoder.decode(&packet[..size], &mut pcm, false).unwrap(),
                960
            );
            assert!(pcm.iter().any(|v| v.unsigned_abs() > 500));
        }
    }

    #[tokio::test]
    async fn throttling_prevents_more_lookups_but_allows_local_audio() {
        let audio = Audio::new();
        *audio.cooldown.lock().await = Instant::now() + Duration::from_secs(30);
        let source = Source::youtube("sample search").unwrap();
        assert!(matches!(
            audio.clone().open(source).await,
            Err(Failure::Wait(_))
        ));
        assert!(audio.open(Source::Tone).await.is_ok());
    }
}
