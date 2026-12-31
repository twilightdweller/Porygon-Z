use crate::{LoopMode, Source, safe_text};
use rand::seq::SliceRandom;
use std::collections::VecDeque;

const CAPACITY: usize = 50;

#[derive(Clone, Debug)]
pub struct Request {
    pub source: Source,
    pub reply: u64,
    pub requester: u64,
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
    previous: Option<Request>,
    repeat: Option<LoopMode>,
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
        self.enqueue(voice, request, false)
    }

    pub fn enqueue(
        &mut self,
        voice: u64,
        request: Request,
        next: bool,
    ) -> Result<usize, &'static str> {
        self.check(Some(voice))?;
        if self.entries.len() >= CAPACITY {
            return Err("Queue full. The limit is 50 tracks.");
        }
        self.voice = Some(voice);
        let position = if next {
            self.entries.len().min(1)
        } else {
            self.entries.len()
        };
        self.entries.insert(position, request);
        if self.entries.len() == 1 {
            self.state = State::Loading;
        }
        Ok(position)
    }

    pub fn remove(&mut self, position: usize) -> Result<Request, &'static str> {
        if position == 0 {
            return Err("Use /skip to skip the current track.");
        }
        self.entries
            .remove(position)
            .ok_or("There is no upcoming track at that position.")
    }

    pub fn shuffle(&mut self) -> Result<(), &'static str> {
        if self.entries.len() < 3 {
            return Err("Queue at least two upcoming tracks to shuffle.");
        }
        self.entries.make_contiguous()[1..].shuffle(&mut rand::rng());
        Ok(())
    }

    pub fn set_loop(&mut self, mode: LoopMode) -> Result<(), &'static str> {
        if self.entries.is_empty() {
            return Err("The queue is empty.");
        }
        self.repeat = Some(mode);
        Ok(())
    }

    pub fn mode(&self) -> LoopMode {
        self.repeat.unwrap_or(LoopMode::Off)
    }

    pub fn previous(&mut self) -> Result<(), &'static str> {
        if self.entries.len() >= CAPACITY {
            return Err("Queue full. Remove one upcoming track first.");
        }
        let item = self
            .previous
            .take()
            .ok_or("There is no previous track in this session.")?;
        self.entries.push_front(item);
        self.current_title = None;
        self.state = State::Loading;
        Ok(())
    }

    // Replay the resolved video, even if a search later returns a different first hit.
    pub fn resolved_video(&mut self, url: String) {
        if let Some(Request {
            source: Source::Youtube { target, .. },
            ..
        }) = self.entries.front_mut()
        {
            *target = url;
        }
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
        self.finish(false);
    }

    // Only a clean end can repeat. Skips and failures must escape either loop mode.
    pub fn finish(&mut self, completed: bool) {
        if let Some(item) = self.entries.pop_front()
            && self.current_title.is_some()
        {
            self.previous = Some(item.clone());
            if completed {
                match self.mode() {
                    LoopMode::Track => self.entries.push_front(item),
                    LoopMode::Queue => self.entries.push_back(item),
                    LoopMode::Off => (),
                }
            }
        }
        if self.entries.is_empty() {
            self.repeat = None;
        }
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
