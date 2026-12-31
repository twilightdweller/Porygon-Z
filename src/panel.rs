use porygon_z::Command;
use serenity::all::{
    ButtonStyle, ChannelId, CreateActionRow, CreateAllowedMentions, CreateButton, CreateMessage,
    EditMessage, Http,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

pub fn parse(key: &str) -> Option<(u64, Command)> {
    let (id, op) = key.strip_prefix("voice:")?.split_once(':')?;
    let cmd = match op {
        "previous" => Command::Previous,
        "pause" => Command::Pause,
        "resume" => Command::Resume,
        "skip" => Command::Skip,
        "stop" => Command::Stop,
        "queue" => Command::Queue,
        _ => return None,
    };
    Some((id.parse().ok()?, cmd))
}

fn controls(id: u64, paused: bool) -> Vec<CreateActionRow> {
    let button = |op: &str, label: &str| {
        CreateButton::new(format!("voice:{id}:{op}"))
            .label(label)
            .style(ButtonStyle::Secondary)
    };
    vec![CreateActionRow::Buttons(vec![
        button("previous", "Previous"),
        if paused {
            button("resume", "Resume")
        } else {
            button("pause", "Pause")
        }
        .style(ButtonStyle::Primary),
        button("skip", "Skip"),
        button("queue", "Queue"),
        button("stop", "Stop").style(ButtonStyle::Danger),
    ])]
}

fn clock(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

pub fn progress(elapsed: Duration, duration: Option<Duration>) -> String {
    let Some(total) = duration.filter(|d| !d.is_zero()) else {
        return format!("{} elapsed", clock(elapsed.as_secs()));
    };
    let elapsed = elapsed.min(total);
    let filled = (elapsed.as_secs_f64() / total.as_secs_f64() * 14.0).floor() as usize;
    format!(
        "{}  {}{}  {}",
        clock(elapsed.as_secs()),
        "━".repeat(filled),
        "─".repeat(14 - filled),
        clock(total.as_secs_f64().ceil() as u64)
    )
}

// Each track owns one live message. Dropping its sender retires the buttons.
// A slow Discord edit never stalls the player or queues up missed progress frames.
pub struct Panel {
    pub id: u64,
    tx: watch::Sender<(String, bool)>,
}

impl Panel {
    pub fn open(api: Arc<Http>, channel: ChannelId, content: String) -> Self {
        let id = rand::random();
        let (tx, mut rx) = watch::channel((content.clone(), false));
        tokio::spawn(async move {
            let message = CreateMessage::new()
                .content(content)
                .components(controls(id, false))
                .allowed_mentions(CreateAllowedMentions::new());
            let Ok(mut message) = channel.send_message(&api, message).await else {
                crate::ops::record("Could not post playback controls.");
                return;
            };
            while rx.changed().await.is_ok() {
                let (body, paused) = rx.borrow_and_update().clone();
                let edit = EditMessage::new()
                    .content(body)
                    .components(controls(id, paused))
                    .allowed_mentions(CreateAllowedMentions::new());
                if message.edit(&api, edit).await.is_err() {
                    crate::ops::record("Could not refresh playback controls.");
                    return;
                }
            }
            let _ = message
                .edit(
                    &api,
                    EditMessage::new()
                        .components(vec![])
                        .content("Playback ended."),
                )
                .await;
        });
        Self { id, tx }
    }

    pub fn refresh(&self, body: String, paused: bool) {
        self.tx.send_if_modified(|state| {
            if state.0 == body && state.1 == paused {
                return false;
            }
            *state = (body, paused);
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn buttons_route_only_known_operations_and_duration_is_bounded() {
        for paused in [true, false] {
            let row = serde_json::json!(controls(9, paused));
            let buttons = row[0]["components"].as_array().unwrap();
            assert_eq!(buttons.len(), 5);
            for button in buttons {
                assert_eq!(parse(button["custom_id"].as_str().unwrap()).unwrap().0, 9);
            }
        }
        assert_eq!(parse("voice:9:whitelist"), None);
        assert!(
            progress(Duration::from_secs(999), Some(Duration::from_secs(60))).starts_with("1:00")
        );
        assert_eq!(progress(Duration::from_secs(3601), None), "1:00:01 elapsed");
    }
}
