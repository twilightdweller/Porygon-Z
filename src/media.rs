use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Youtube { target: String, label: String },
    Local(String),
    Tone,
}

impl Source {
    pub fn youtube(raw: &str) -> Result<Self, &'static str> {
        let raw = raw.trim();
        let raw = raw
            .strip_prefix('<')
            .and_then(|s| s.strip_suffix('>'))
            .unwrap_or(raw);
        if raw.is_empty() || raw.starts_with('-') || raw.chars().any(char::is_control) {
            return Err("Try p!play followed by a YouTube link or search.");
        }
        let lower = raw.to_ascii_lowercase();
        let url = lower
            .strip_prefix("https://")
            .or_else(|| lower.strip_prefix("http://"))
            .unwrap_or(&lower);
        let (host, _) = url.split_once('/').unwrap_or((url, ""));
        let known = matches!(
            host,
            "youtube.com"
                | "www.youtube.com"
                | "m.youtube.com"
                | "music.youtube.com"
                | "youtu.be"
                | "www.youtu.be"
                | "www.youtube-nocookie.com"
        );
        let target = if known {
            // Reconstruct a canonical single-video URL. Never forward a user URL as-is.
            let id = video_id(raw)
                .ok_or("Use a single YouTube video link. Playlists aren't supported.")?;
            format!("https://www.youtube.com/watch?v={id}")
        } else {
            if raw.contains("://")
                || raw.starts_with(['/', '\\'])
                || lower.starts_with("www.")
                || lower.starts_with("file:")
                || lower.starts_with("data:")
                || lower.starts_with("ytsearch:")
            {
                return Err("Use a YouTube link or search words.");
            }
            format!("ytsearch1:{raw}")
        };
        Ok(Self::Youtube {
            target,
            label: raw.to_owned(),
        })
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Youtube { label, .. } | Self::Local(label) => label,
            Self::Tone => "Voice test",
        }
    }
}

pub fn video_id(raw: &str) -> Option<&str> {
    let clean = raw.split_once('#').map_or(raw, |(v, _)| v);
    let clean = clean.split_once("://").map_or(clean, |(_, v)| v);
    let (host, path) = clean.split_once('/')?;
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let path = path.trim_end_matches('/');
    let id = match host.to_ascii_lowercase().as_str() {
        "youtu.be" | "www.youtu.be" => path,
        "youtube.com"
        | "www.youtube.com"
        | "m.youtube.com"
        | "music.youtube.com"
        | "www.youtube-nocookie.com" => {
            if path == "watch" {
                query.split('&').find_map(|p| p.strip_prefix("v="))?
            } else {
                let (kind, id) = path.split_once('/')?;
                if !matches!(kind, "shorts" | "embed" | "live") {
                    return None;
                }
                id
            }
        }
        _ => return None,
    };
    (id.len() == 11
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'))
    .then_some(id)
}

pub fn rate_limited(detail: &str) -> bool {
    let s = detail.to_ascii_lowercase();
    [
        "http error 429",
        "status code: 429",
        "too many requests",
        "rate-limited",
        "rate limited",
    ]
    .iter()
    .any(|v| s.contains(v))
}

// Only enumerate direct children. A command never supplies a filesystem path.
pub fn catalog(root: &Path) -> Vec<String> {
    let Ok(entries) = root.read_dir() else {
        return vec![];
    };
    let mut names = Vec::new();
    for item in entries.flatten() {
        if !item.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.')
            || name.contains(['/', '\\', ':'])
            || name.chars().any(char::is_control)
        {
            continue;
        }
        let Some((_, ext)) = name.rsplit_once('.') else {
            continue;
        };
        if matches!(
            ext.to_ascii_lowercase().as_str(),
            "mp3" | "wav" | "m4a" | "flac" | "ogg" | "opus" | "webm"
        ) {
            names.push(name);
        }
    }
    names.sort();
    names
}

pub fn local_path(root: &Path, name: &str) -> Result<PathBuf, &'static str> {
    let missing = "No such shared file. Use p!local for the list.";
    let root = root.canonicalize().map_err(|_| missing)?;
    let file = catalog(&root)
        .into_iter()
        .find(|item| item == name)
        .ok_or(missing)?;
    let path = root.join(file).canonicalize().map_err(|_| missing)?;
    if path.parent() != Some(&root) || !path.is_file() {
        return Err(missing);
    }
    Ok(path)
}

/// A half-second diagnostic tone with short fades, as a mono 48 kHz PCM WAV.
pub fn tone() -> Vec<u8> {
    let mut wav = Vec::with_capacity(48044);
    wav.extend(b"RIFF");
    wav.extend(48036u32.to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(48000u32.to_le_bytes());
    wav.extend(96000u32.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(48000u32.to_le_bytes());
    for sample in 0..24000 {
        let fade = sample.min(23999 - sample).min(480) as f32 / 480.;
        let phase = sample as f32 * 520. * std::f32::consts::TAU / 48000.;
        wav.extend(((phase.sin() * 2800. * fade) as i16).to_le_bytes());
    }
    wav
}
