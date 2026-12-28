use crate::{Source, safe_text};
use std::collections::VecDeque;

const CAPACITY: usize = 50;

#[derive(Clone, Debug)]
pub struct Request {
    pub source: Source,
    pub reply: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Idle,
    Loading,
    Playing,
    Paused,
    Limited,
}

/// The first entry stays in the queue until completion or an explicit skip.
/// The voice channel stays reserved through the short idle grace period.
#[derive(Debug, Default)]
pub struct Queue {
    voice: Option<u64>,
    entries: VecDeque<Request>,
    current_title: Option<String>,
    state: State,
}

impl Queue {
    pub fn voice(&self) -> Option<u64> {
        self.voice
    }
    pub fn state(&self) -> State {
        self.state
    }
    pub fn current(&self) -> Option<&Request> {
        self.entries.front()
    }

    pub fn check(&self, channel: Option<u64>) -> Result<u64, &'static str> {
        let channel = channel.ok_or("Join a voice channel first.")?;
        if self.voice.is_some_and(|v| v != channel) {
            return Err("Join my voice channel to control playback.");
        }
        Ok(channel)
    }

    pub fn add(&mut self, voice: u64, request: Request) -> Result<usize, &'static str> {
        self.check(Some(voice))?;
        if self.entries.len() >= CAPACITY {
            return Err("Queue full. The limit is 50 tracks.");
        }
        self.voice = Some(voice);
        self.entries.push_back(request);
        if self.entries.len() == 1 {
            self.state = State::Loading;
        }
        Ok(self.entries.len() - 1)
    }

    pub fn playing(&mut self, title: String) {
        self.current_title = Some(title);
        self.state = State::Playing;
    }

    pub fn limited(&mut self) {
        self.state = State::Limited;
    }

    pub fn pause(&mut self) -> Result<(), &'static str> {
        if self.state() != State::Playing {
            return Err("Nothing is playing.");
        }
        self.state = State::Paused;
        Ok(())
    }

    pub fn resume(&mut self) -> Result<State, &'static str> {
        let next = match self.state() {
            State::Paused => State::Playing,
            State::Limited => State::Loading,
            _ => return Err("Nothing is paused."),
        };
        self.state = next;
        Ok(next)
    }

    pub fn advance(&mut self) {
        self.entries.pop_front();
        self.current_title = None;
        self.state = if self.entries.is_empty() {
            State::Idle
        } else {
            State::Loading
        };
    }

    pub fn describe(&self, show_all: bool) -> String {
        let Some(item) = self.current() else {
            return "The queue is empty.".into();
        };
        let status = match self.state() {
            State::Loading => "Loading",
            State::Paused => "Paused",
            State::Limited => "Waiting for /resume or p!resume",
            _ => "Playing",
        };
        let mut output = format!(
            "**{status}**  {}",
            safe_text(self.current_title.as_deref().unwrap_or(item.source.label()))
        );
        if show_all {
            for (i, entry) in self.entries.iter().enumerate().skip(1).take(8) {
                output.push_str(&format!("\n{i}. {}", safe_text(entry.source.label())));
            }
            if self.entries.len() > 9 {
                output.push_str(&format!("\nAnd {} more.", self.entries.len() - 9));
            }
        }
        output
    }
}
