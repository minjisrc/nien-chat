//! Minimal parser for IRCv3 as sent by Twitch.

#[derive(Debug, Default, PartialEq)]
pub struct ChatMessage {
    pub id: Box<str>,
    pub login: Box<str>,
    pub deleted: bool,
    /// Mentions the logged-in user.
    pub mention: bool,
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
    let (_channel, text) = rest.split_once(" :")?;

    let mut name = prefix.split('!').next()?.to_string();
    let mut color = None;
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

    Some(ChatMessage { id: id.into(), login: login.into(), deleted: false, mention: false, badges: badges.into(), reply: (!parent_name.is_empty()).then(|| preview(&parent_name, &parent_body)), historical: false, name: name.into(), color, text: text.into(), emotes })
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
