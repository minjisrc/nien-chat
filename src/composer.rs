//! Login controls and message input.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use tokio::sync::mpsc::UnboundedSender;

use crate::emotes::Emotes;
use crate::net::{lock, Command, Inbox};
use crate::scrollback::Scrollback;

/// Send times, shared by all tabs: the rate limit is per account.
static SENT: Mutex<VecDeque<Instant>> = Mutex::new(VecDeque::new());

/// Emotes whose name starts with `query` (lowercase).
fn emote_matches<'a>(emotes: &'a Emotes, query: &'a str) -> impl Iterator<Item = (String, Arc<str>)> + 'a {
    let found = emotes.names.iter().filter(move |e| e.0.starts_with(query));
    found.map(|e| (e.1.clone(), e.2.clone()))
}

/// State of a Tab cycle. It stays valid while the draft is unchanged.
struct Completion {
    start: usize,
    matches: Vec<String>,
    /// Started with ":", so the matches are emotes.
    colon: bool,
    index: usize,
    result: String,
}

#[derive(Default)]
pub struct Composer {
    draft: String,
    completion: Option<Completion>,
    /// Focus the input and move the cursor to the end on the next frame.
    refocus: bool,
    /// Message being replied to: (id, preview).
    reply: Option<(Box<str>, Box<str>)>,
}

impl Composer {
    pub fn focus(&mut self) {
        self.refocus = true;
    }

    pub fn reply_to(&mut self, reply: (Box<str>, Box<str>)) {
        self.reply = Some(reply);
        self.refocus = true;
    }

    pub fn insert(&mut self, word: &str) {
        if !self.draft.is_empty() && !self.draft.ends_with(' ') {
            self.draft.push(' ');
        }
        self.draft.push_str(word);
        self.draft.push(' ');
        self.refocus = true;
    }

    fn last_word(&self) -> (usize, &str) {
        let start = self.draft.rfind(' ').map_or(0, |i| i + 1);
        (start, &self.draft[start..])
    }

    fn cycle(&self) -> Option<&Completion> {
        self.completion.as_ref().filter(|c| c.result == self.draft)
    }

    fn suggesting(&self) -> bool {
        let word = self.last_word().1;
        (word.len() > 1 && word.starts_with(':')) || self.cycle().is_some_and(|c| c.colon)
    }

    /// Space to reserve under the chat.
    pub fn height(&self) -> f32 {
        let base = if self.suggesting() { 88.0 } else { 56.0 };
        base + if self.reply.is_some() { 22.0 } else { 0.0 }
    }

    /// Completes ":emote" or a user name; repeated calls cycle through the matches.
    fn complete(&mut self, backwards: bool, emotes: &Emotes, chat: &Scrollback) {
        match &mut self.completion {
            Some(c) if c.result == self.draft => {
                let step = if backwards { c.matches.len() - 1 } else { 1 };
                c.index = (c.index + step) % c.matches.len();
            }
            _ => {
                let (start, word) = self.last_word();
                let colon = word.starts_with(':');
                let mention = word.starts_with('@');
                let query = word.trim_start_matches([':', '@']).to_lowercase();
                if query.is_empty() {
                    return;
                }
                let mut matches: Vec<String> = Vec::new();
                if colon {
                    matches = emote_matches(emotes, &query).map(|(n, _)| n).collect();
                } else {
                    // Most recent chatters first.
                    for line in chat.lines.iter().rev() {
                        let msg = &line.msg;
                        let name: &str = if msg.name.is_ascii() { &msg.name } else { &msg.login };
                        if name.to_lowercase().starts_with(&query) {
                            let name = if mention { format!("@{name}") } else { name.to_owned() };
                            if !matches.contains(&name) {
                                matches.push(name);
                            }
                        }
                    }
                }
                if matches.is_empty() {
                    return;
                }
                let result = String::new();
                self.completion = Some(Completion { start, matches, colon, index: 0, result });
            }
        }
        if let Some(c) = &mut self.completion {
            self.draft.truncate(c.start);
            self.draft.push_str(&c.matches[c.index]);
            self.draft.push(' ');
            c.result = self.draft.clone();
            self.refocus = true;
        }
    }

    /// Row of emote thumbnails for the ":" being typed.
    fn suggestions(&mut self, ui: &mut egui::Ui, emotes: &mut Emotes) {
        if !self.suggesting() {
            return;
        }
        let (start, query, current) = match self.cycle() {
            Some(c) => {
                let typed = c.matches[c.index].clone();
                (c.start, None, Some(typed))
            }
            None => {
                let (start, word) = self.last_word();
                (start, Some(word[1..].to_lowercase()), None)
            }
        };
        let list: Vec<(String, Arc<str>)> = match (&query, self.cycle()) {
            (Some(q), _) => emote_matches(emotes, q).take(6).collect(),
            (None, Some(c)) => c
                .matches
                .iter()
                .skip(c.index / 6 * 6)
                .take(6)
                .filter_map(|m| emotes.names.iter().find(|e| &e.1 == m))
                .map(|e| (e.1.clone(), e.2.clone()))
                .collect(),
            _ => Vec::new(),
        };
        let mut chosen = None;
        ui.horizontal(|ui| {
            for (name, url) in &list {
                let (area, _) = ui.allocate_exact_size(egui::Vec2::splat(24.0), egui::Sense::hover());
                emotes.paint(ui, url, area);
                if ui.selectable_label(current.as_ref() == Some(name), name).clicked() {
                    chosen = Some(name.clone());
                }
            }
            if list.is_empty() {
                ui.label("No matching emotes.");
            }
        });
        if let Some(name) = chosen {
            self.draft.truncate(start);
            self.draft.push_str(&name);
            self.draft.push(' ');
            self.completion = None;
            self.refocus = true;
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, inbox: &Mutex<Inbox>, commands: &UnboundedSender<Command>,
        emotes: &mut Emotes,
        chat: &Scrollback,
    ) {
        let (user, device, notice) = {
            let i = lock(inbox);
            (i.user.clone(), i.device.clone(), i.notice.clone())
        };
        if !notice.is_empty() {
            ui.label(&notice);
        }
        if let Some((url, code)) = device {
            ui.horizontal(|ui| {
                ui.label(format!("Code: {code}"));
                if !url.is_empty() && ui.button("Copy activation link").clicked() {
                    ui.ctx().copy_text(url);
                }
            });
            return;
        }
        let Some(user) = user else {
            if ui.button("Log in with Twitch").clicked() {
                let _ = commands.send(Command::Login);
            }
            return;
        };

        if let Some((_, preview)) = &self.reply {
            let mut cancel = false;
            ui.horizontal(|ui| {
                cancel = ui.small_button("×").clicked();
                ui.label(format!("Replying to {preview}"));
            });
            if cancel {
                self.reply = None;
            }
        }
        self.suggestions(ui, emotes);
        ui.horizontal(|ui| {
            if ui.button("Log out").clicked() {
                let _ = commands.send(Command::Logout);
            }
            // Tab must be handled before the text field sees it.
            let id = egui::Id::new("composer");
            if ui.memory(|m| m.has_focus(id)) {
                let back = ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab));
                let next = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab));
                if back || next {
                    self.complete(back, emotes, chat);
                }
            }
            if std::mem::take(&mut self.refocus) {
                ui.memory_mut(|m| m.request_focus(id));
                ui.input_mut(|i| {
                    i.events.push(egui::Event::Key {
                        key: egui::Key::End,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    })
                });
            }
            let input = egui::TextEdit::singleline(&mut self.draft)
                .id(id)
                .lock_focus(true)
                .char_limit(500)
                .desired_width(f32::INFINITY)
                .hint_text(format!("Send a message as {user}"));
            let response = ui.add(input);
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                self.submit(inbox, commands);
                response.request_focus();
            }
        });
    }

    fn submit(&mut self, inbox: &Mutex<Inbox>, commands: &UnboundedSender<Command>) {
        // Line breaks would let a paste inject extra IRC commands.
        let text = self.draft.replace(['\r', '\n'], " ").trim().to_owned();
        if text.is_empty() {
            return;
        }
        let window = Duration::from_secs(30);
        let mut sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
        while sent.front().is_some_and(|t| t.elapsed() > window) {
            sent.pop_front();
        }
        let problem = if (text.starts_with('/') && !text.starts_with("/me ")) || text.starts_with('.') {
            "Only the /me command is supported."
        } else if sent.len() >= 20 {
            "Too fast: wait a few seconds."
        } else {
            sent.push_back(Instant::now());
            let _ = commands.send(Command::Send { text, reply: self.reply.take() });
            self.draft.clear();
            ""
        };
        lock(inbox).notice = problem.into();
    }
}
