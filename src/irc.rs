//! Minimal parser for IRCv3 as sent by Twitch.

#[derive(Debug, Default, PartialEq)]
pub struct ChatMessage {
    pub id: Box<str>,
    pub login: Box<str>,
    pub deleted: bool,
    /// Mentions the logged-in user.
    pub mention: bool,
    /// Twitch GIFs: (placeholder text in the message, image URL).
    pub gifs: Vec<(Box<str>, Box<str>)>,
    /// Subscription, raid or announcement notice.
    pub event: bool,
    /// Raw "badge-info" tag, such as "subscriber/14".
    pub badge_info: Box<str>,
    /// Sent at, in Unix milliseconds (0 if unknown).
    pub time: u64,
    /// A notice from Twitch, not something a user typed.
    pub system: bool,
    /// The message carries bits.
    pub bits: bool,
    /// Sent from this app (Twitch gives no emote positions for these).
    pub own: bool,
    /// Raw "badges" tag: "set/version,set/version".
    pub badges: Box<str>,
    /// Preview of the message this one replies to.
    pub reply: Option<Box<str>>,
    /// Sent before this tab joined.
    pub historical: bool,
    pub name: Box<str>,
    pub color: Option<[u8; 3]>,
    pub text: Box<str>,
    /// Twitch emotes in this message: (name, id).
    pub emotes: Vec<(Box<str>, Box<str>)>,
}

/// Returns `Some` only for PRIVMSG.
pub fn parse_privmsg(line: &str) -> Option<ChatMessage> {
    let (tags, rest) = match line.strip_prefix('@') {
        Some(l) => l.split_once(' ')?,
        None => ("", line),
    };
    let (prefix, rest) = rest.strip_prefix(':')?.split_once(' ')?;
    let rest = rest.strip_prefix("PRIVMSG ")?;
    // The ":" is optional in IRC when the text is a single word.
    let (_channel, text) = rest.split_once(' ')?;
    let text = text.strip_prefix(':').unwrap_or(text);

    let mut name = prefix.split('!').next()?.to_string();
    let mut color = None;
    let mut gif_tag = String::new();
    let mut badges = "";
    let (mut parent_name, mut parent_body) = (String::new(), String::new());
    let mut id = "";
    let login = name.clone();
    let mut ranges = "";
    for tag in tags.split(';') {
        match tag.split_once('=') {
            Some(("display-name", v)) if !v.is_empty() => name = unescape(v),
            Some(("color", v)) => color = parse_color(v),
            Some(("emotes", v)) => ranges = v,
            Some(("gifs", v)) => gif_tag = unescape(v),
            Some(("badges", v)) => badges = v,
            Some(("reply-parent-display-name", v)) => parent_name = unescape(v),
            Some(("reply-parent-msg-body", v)) => parent_body = unescape(v),
            Some(("id", v)) => id = v,
            _ => {}
        }
    }

    // /me messages arrive wrapped in CTCP ACTION.
    let text = text
        .strip_prefix("\u{1}ACTION ")
        .map_or(text, |t| t.trim_end_matches('\u{1}'));

    // Format: id:start-end,start-end/id:start-end (character positions).
    let emotes = ranges
        .split('/')
        .filter_map(|e| {
            let (id, positions) = e.split_once(':')?;
            let (a, b) = positions.split(',').next()?.split_once('-')?;
            let (a, b): (usize, usize) = (a.parse().ok()?, b.parse().ok()?);
            let word: String = text.chars().skip(a).take(b.checked_sub(a)? + 1).collect();
            Some((word.into(), id.into()))
        })
        .collect();

    note_script(text);
    note_script(&name);

    Some(ChatMessage { id: id.into(), login: login.into(), deleted: false, mention: false, gifs: parse_gifs(&gif_tag, text), system: false, event: false, badge_info: tags.split(';').find_map(|t| t.strip_prefix("badge-info=")).unwrap_or("").into(), time: tags.split(';').find_map(|t| t.strip_prefix("tmi-sent-ts=").or_else(|| t.strip_prefix("rm-received-ts="))?.parse::<u64>().ok()).unwrap_or_else(now), bits: tags.split(';').any(|t| t.starts_with("bits=")), own: false, badges: badges.into(), reply: (!parent_name.is_empty()).then(|| preview(&parent_name, &parent_body)), historical: false, name: name.into(), color, text: text.into(), emotes })
}

/// A moderation action that hides messages.
#[derive(Debug, PartialEq)]
pub enum Deletion {
    Message(Box<str>),
    User(Box<str>),
    All,
}

impl Deletion {
    pub fn matches(&self, msg: &ChatMessage) -> bool {
        match self {
            Deletion::Message(id) => msg.id == *id,
            Deletion::User(login) => msg.login == *login,
            Deletion::All => true,
        }
    }
}

/// Parses CLEARMSG (one message) and CLEARCHAT (ban, timeout or /clear).
pub fn parse_deletion(line: &str) -> Option<Deletion> {
    let (tags, rest) = match line.strip_prefix('@') {
        Some(l) => l.split_once(' ')?,
        None => ("", line),
    };
    let (_prefix, rest) = rest.strip_prefix(':')?.split_once(' ')?;
    let (command, params) = rest.split_once(' ')?;
    match command {
        "CLEARMSG" => tags
            .split(';')
            .find_map(|t| t.strip_prefix("target-msg-id="))
            .map(|id| Deletion::Message(id.into())),
        "CLEARCHAT" => Some(match params.split_once(" :") {
            Some((_, login)) => Deletion::User(login.into()),
            None => Deletion::All,
        }),
        _ => None,
    }
}

/// Whether `text` names `user`, with or without "@".
pub fn mentions(text: &str, user: &str) -> bool {
    text.split_whitespace().any(|w| {
        w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .eq_ignore_ascii_case(user)
    })
}

pub fn preview(name: &str, body: &str) -> Box<str> {
    let short: String = body.chars().take(60).collect();
    let dots = if short.len() < body.len() { "..." } else { "" };
    format!("{name}: {short}{dots}").into()
}

/// Set once Chinese, Japanese or Korean text shows up.
pub static NEEDS_CJK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn note_script(text: &str) {
    let cjk = |c| matches!(c, '\u{1100}'..='\u{11FF}' | '\u{2E80}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7AF}' | '\u{F900}'..='\u{FAFF}' | '\u{FF00}'..='\u{FFEF}');
    if text.chars().any(cjk) {
        NEEDS_CJK.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn local(ms: u64) -> libc::tm {
    let seconds = (ms / 1000) as libc::time_t;
    // SAFETY: both pointers are valid for the duration of the call.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&seconds, &mut tm);
        tm
    }
}

pub fn clock(ms: u64, twelve: bool) -> String {
    let t = local(ms);
    if twelve {
        let half = if t.tm_hour < 12 { "AM" } else { "PM" };
        return format!("{}:{:02} {half}", (t.tm_hour + 11) % 12 + 1, t.tm_min);
    }
    format!("{:02}:{:02}", t.tm_hour, t.tm_min)
}

/// The line shown at the top of a chat.
pub fn today() -> ChatMessage {
    const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let t = local(now());
    let text = format!("{}, {} {} {}", DAYS[t.tm_wday as usize % 7], t.tm_mday, MONTHS[t.tm_mon as usize % 12], t.tm_year + 1900);
    ChatMessage { name: "".into(), time: 0, ..system(text) }
}

/// Connection notices: never counted as new messages or mentions.
pub fn status(text: String) -> ChatMessage {
    ChatMessage { historical: true, ..system(text) }
}

pub fn system(text: String) -> ChatMessage {
    ChatMessage {
        name: "Twitch".into(),
        color: Some([145, 70, 255]),
        text: text.into(),
        system: true,
        time: now(),
        ..Default::default()
    }
}

/// Subscriptions, gifts, raids and announcements.
pub fn parse_usernotice(line: &str) -> Option<ChatMessage> {
    let (tags, rest) = line.strip_prefix('@')?.split_once(' ')?;
    let rest = rest.strip_prefix(":tmi.twitch.tv USERNOTICE ")?;
    let tag = |key: &str| tags.split(';').find_map(|t| t.strip_prefix(key)).map(unescape);
    let mut text = tag("system-msg=").unwrap_or_default();
    if let Some((_, said)) = rest.split_once(" :") {
        if text.is_empty() {
            let who = tag("display-name=").unwrap_or_default();
            text = format!("Announcement from {who}");
        }
        text = format!("{text}: {said}");
    }
    (!text.is_empty()).then(|| ChatMessage { event: true, ..system(text) })
}

/// Human-readable line for a moderation action.
pub fn describe(deletion: &Deletion, tags: &str) -> String {
    let tag = |key: &str| tags.trim_start_matches('@').split(';').find_map(|t| t.strip_prefix(key));
    match deletion {
        Deletion::User(login) => match tag("ban-duration=") {
            Some(seconds) => format!("{login} was timed out for {seconds} s."),
            None => format!("{login} was banned."),
        },
        Deletion::Message(_) => {
            format!("A message from {} was deleted.", tag("login=").unwrap_or("a user"))
        }
        Deletion::All => "The chat was cleared by a moderator.".into(),
    }
}

/// Format: start-end|id|url, comma separated. URLs may contain commas themselves.
fn parse_gifs(tag: &str, text: &str) -> Vec<(Box<str>, Box<str>)> {
    let range = |part: &str| -> Option<(usize, usize)> {
        let (a, b) = part.split_once('|')?.0.split_once('-')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    };
    let mut entries: Vec<String> = Vec::new();
    for part in tag.split(',') {
        match entries.last_mut() {
            Some(last) if range(part).is_none() => {
                last.push(',');
                last.push_str(part);
            }
            _ => entries.push(part.to_owned()),
        }
    }
    entries
        .iter()
        .filter_map(|entry| {
            let (start, end) = range(entry)?;
            let url = entry.splitn(3, '|').nth(2)?;
            // Only GIPHY over HTTPS, which is what Twitch sends.
            let host = url.strip_prefix("https://")?.split('/').next()?;
            if host != "giphy.com" && !host.ends_with(".giphy.com") {
                return None;
            }
            let alt: String = text.chars().skip(start).take(end.checked_sub(start)? + 1).collect();
            (!alt.is_empty()).then(|| (alt.into(), format!("{url}#gif").into()))
        })
        .collect()
}

fn parse_color(v: &str) -> Option<[u8; 3]> {
    let hex = v.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(hex, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some(':') => out.push(';'),
            Some('r') => out.push('\r'),
            Some('n') => out.push('\n'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tags_and_text() {
        let m = parse_privmsg(
            "@color=#FF0000;display-name=Ana :ana!ana@ana.tmi.twitch.tv PRIVMSG #x :hello :) world",
        )
        .unwrap();
        assert_eq!(&*m.name, "Ana");
        assert_eq!(m.color, Some([255, 0, 0]));
        assert_eq!(&*m.text, "hello :) world");
    }

    #[test]
    fn parses_gifs() {
        let m = parse_privmsg(
            "@gifs=0-8|abc|https://media.giphy.com/a,b.gif :a!a@a PRIVMSG #x :[Hi GIF!]",
        )
        .unwrap();
        assert_eq!(&*m.gifs[0].0, "[Hi GIF!]");
        assert_eq!(&*m.gifs[0].1, "https://media.giphy.com/a,b.gif#gif");
    }

    #[test]
    fn detects_mentions() {
        assert!(mentions("hi @Ana, ok?", "ana"));
        assert!(!mentions("banana", "ana"));
    }

    #[test]
    fn parses_moderation() {
        assert_eq!(
            parse_deletion("@target-msg-id=abc :tmi.twitch.tv CLEARMSG #x :bad"),
            Some(Deletion::Message("abc".into()))
        );
        assert_eq!(
            parse_deletion("@ban-duration=60 :tmi.twitch.tv CLEARCHAT #x :ana"),
            Some(Deletion::User("ana".into()))
        );
        assert_eq!(parse_deletion(":tmi.twitch.tv CLEARCHAT #x"), Some(Deletion::All));
        assert_eq!(parse_deletion(":a!a@a PRIVMSG #x :CLEARCHAT #x"), None);
    }

    #[test]
    fn ignores_other_commands() {
        assert!(parse_privmsg("PING :tmi.twitch.tv").is_none());
    }
}
