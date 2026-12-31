use crate::Source;

pub const HELP: &str = "Join voice, then use **/play** with a YouTube link or search.\n\
**/queue** lists tracks. **/now** shows playback progress. **/playnext** puts a request first in line.\n\
**/remove** takes a queue number. **/shuffle** mixes upcoming tracks. **/previous** replays the last track.\n\
**/loop** accepts off, track or queue. **/volume** sets 0 to 100 percent.\n\
Control playback with **/pause**, **/resume** and **/skip**. **/stop** clears the queue and leaves voice.\n\
**/local** lists shared files. Supply a filename to play one. **/test** plays a short tone.\n\
**/image** searches for a preview. Browse results 1 to 10. Set delete_after to 10-600 seconds for automatic deletion. **/ping** checks the bot.\n\
**/card** searches English Pokémon cards by name or TCGdex ID. Try **p!card Porygon-Z** or **p!card base1-4**.\n\
You can also use **p!** commands, like **p!play** or **p!image #2 red panda**.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopMode {
    Off,
    Track,
    Queue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Ping,
    Card {
        query: String,
        index: usize,
    },
    Image {
        query: String,
        index: usize,
        delete_after: Option<u64>,
    },
    PlayNext(Source),
    Previous,
    Shuffle,
    Remove(usize),
    Volume(u8),
    Loop(LoopMode),
    List,
    Add(Source),
    Queue,
    Now,
    Skip,
    Stop,
    Pause,
    Resume,
}

pub fn parse(message: &str) -> Result<Option<Command>, &'static str> {
    let Some(body) = message.strip_prefix("p!") else {
        return Ok(None);
    };
    let (name, rest) = body
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((body.trim(), ""));
    parse_command(name, rest)
}

/// Shared validation for message arguments and Discord's structured options.
pub fn parse_command(name: &str, rest: &str) -> Result<Option<Command>, &'static str> {
    let rest = rest.trim();
    if rest.chars().count() > 500 || rest.chars().any(char::is_control) {
        return Err("Use one line of up to 500 characters.");
    }
    let cmd = match name.to_ascii_lowercase().as_str() {
        "help" | "" => Command::Help,
        "ping" => Command::Ping,
        "card" | "tcg" => {
            let (index, query) = match rest.strip_prefix('#') {
                Some(s) => {
                    let (number, query) = s
                        .split_once(char::is_whitespace)
                        .ok_or("Use p!card #2 followed by the card name.")?;
                    let n = number
                        .parse::<usize>()
                        .ok()
                        .filter(|n| (1..=100).contains(n))
                        .ok_or("Choose a card result from #1 to #100.")?;
                    (n - 1, query.trim())
                }
                None => (0, rest),
            };
            if query.chars().count() > 80
                || !query.chars().any(char::is_alphanumeric)
                || query.contains(['|', '*'])
                || query.contains("://")
            {
                return Err(
                    "Enter a card name or TCGdex ID up to 80 characters, like Porygon-Z or base1-4.",
                );
            }
            Command::Card {
                query: query.to_owned(),
                index,
            }
        }
        "play" | "p" => Command::Add(Source::youtube(rest)?),
        "playnext" => Command::PlayNext(Source::youtube(rest)?),
        "previous" => Command::Previous,
        "shuffle" => Command::Shuffle,
        "remove" => Command::Remove(
            rest.parse()
                .ok()
                .filter(|n| (1..=49).contains(n))
                .ok_or("Choose an upcoming queue position from 1 to 49.")?,
        ),
        "volume" => Command::Volume(
            rest.parse()
                .ok()
                .filter(|n| *n <= 100)
                .ok_or("Choose a volume from 0 to 100.")?,
        ),
        "loop" => Command::Loop(match rest.to_ascii_lowercase().as_str() {
            "off" => LoopMode::Off,
            "track" => LoopMode::Track,
            "queue" => LoopMode::Queue,
            _ => return Err("Choose a loop mode of off, track or queue."),
        }),
        "local" if rest.is_empty() => Command::List,
        "local" => Command::Add(Source::Local(rest.to_owned())),
        "test" => Command::Add(Source::Tone),
        "queue" | "q" => Command::Queue,
        "now" | "np" => Command::Now,
        "pause" => Command::Pause,
        "resume" => Command::Resume,
        "skip" | "s" => Command::Skip,
        "stop" | "leave" | "disconnect" => Command::Stop,
        "image" | "img" | "i" => {
            let (delete_after, rest) = match rest.strip_prefix("--delete ") {
                Some(args) => {
                    let (secs, query) = args
                        .split_once(' ')
                        .ok_or("Use p!image --delete 60 cats.")?;
                    let secs = secs
                        .parse()
                        .ok()
                        .filter(|n| (10..=600).contains(n))
                        .ok_or("Choose an expiry between 10 and 600 seconds.")?;
                    (Some(secs), query.trim())
                }
                None => (None, rest),
            };
            let (index, query) = match rest.split_once(' ') {
                Some((n, q)) if n.starts_with('#') => {
                    let n = n[1..]
                        .parse::<usize>()
                        .ok()
                        .filter(|n| (1..=10).contains(n))
                        .ok_or("Choose a result from #1 to #10.")?;
                    (n - 1, q.trim())
                }
                _ => (0, rest),
            };
            if query.is_empty() || query.chars().count() > 120 {
                return Err("Enter an image search of 1 to 120 characters.");
            }
            Command::Image {
                query: query.to_owned(),
                index,
                delete_after,
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(cmd))
}

// Keep untrusted titles on one line and disable markdown links and mentions.
// The HTTP layer also disables Discord's mention parsing.
pub fn safe_text(s: &str) -> String {
    s.chars()
        .take(84)
        .map(|c| match c {
            '@' => '＠',
            '.' => '·',
            '<' | '>' | '[' | ']' | '*' | '_' | '`' | '~' | '|' | '\\' => ' ',
            c if c.is_control()
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
            {
                ' '
            }
            c => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
