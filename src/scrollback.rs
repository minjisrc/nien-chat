use std::collections::VecDeque;

use crate::irc::ChatMessage;

pub struct Line {
    pub msg: ChatMessage,
    /// Unique within this buffer, used for selection.
    pub seq: u64,
    /// Measured height; `None` until the layout is computed.
    pub height: Option<f32>,
}

/// Fixed-size ring buffer of messages.
pub struct Scrollback {
    pub lines: VecDeque<Line>,
    limit: usize,
    next: u64,
}

impl Scrollback {
    pub fn new(limit: usize) -> Self {
        Self { lines: VecDeque::with_capacity(limit), limit, next: 0 }
    }

    /// Adds a message and returns the height removed from the top.
    pub fn push(&mut self, msg: ChatMessage) -> f32 {
        let mut removed = 0.0;
        if self.lines.len() >= self.limit {
            removed = self.lines.pop_front().and_then(|l| l.height).unwrap_or(0.0);
        }
        self.next += 1;
        self.lines.push_back(Line { msg, height: None, seq: self.next });
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_exceeds_limit() {
        let mut s = Scrollback::new(3);
        for i in 0..10 {
            let text = i.to_string().into();
            s.push(ChatMessage { name: "a".into(), text, ..Default::default() });
        }
        assert_eq!(s.lines.len(), 3);
        assert_eq!(&*s.lines[0].msg.text, "7");
    }
}
