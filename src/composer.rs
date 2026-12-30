//! Login controls and message input.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use tokio::sync::mpsc::UnboundedSender;

use crate::emotes::Emotes;
use crate::net::{lock, Action, Command, Inbox};
use crate::scrollback::Scrollback;

pub enum Request {
    Join(String),
    Close,
    ClearLocal,
}

const HELP: &str = "/me text · /join channel · /close · /clearlocal · /ban user [reason] · /timeout user [seconds] [reason] · /unban user · /clear";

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
    pub picker_open: bool,
    pub icon: String,
    /// Sent messages, recalled with the up arrow.
    pub history: Vec<String>,
    pub cursor: usize,
    pub toggle_picker: bool,
    /// Highlighted entry of the "@" list.
    mention: usize,
    /// A command the app itself has to carry out.
    pub request: Option<Request>,
    /// Height used in the last frame.
    measured: f32,
    /// Message being replied to: (id, preview).
    reply: Option<(Box<str>, Box<str>)>,
}

impl Composer {
    pub fn with_history(history: Vec<String>) -> Self {
        Self { cursor: history.len(), history, ..Default::default() }
    }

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
        self.measured.max(24.0) + 6.0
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
                    if !mention {
                        matches = emote_matches(emotes, &query).map(|(n, _)| n).collect();
                    }
                    // Then the most recent chatters.
                    for line in chat.lines.iter().rev().filter(|l| !l.msg.login.is_empty()) {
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
                let size = egui::vec2(emotes.width(url, 24.0), 24.0);
                let (area, _) = ui.allocate_exact_size(size, egui::Sense::hover());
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

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        inbox: &Mutex<Inbox>,
        commands: &UnboundedSender<Command>,
        emotes: &mut Emotes,
        chat: &Scrollback,
    ) {
        let top = ui.cursor().top();
        self.body(ui, inbox, commands, emotes, chat);
        let measured = ui.cursor().top() - top;
        if (measured - self.measured).abs() > 0.5 {
            self.measured = measured;
            ui.ctx().request_repaint();
        }
    }

    /// Recent chatters matching the "@..." being typed, newest first.
    fn mentions(&self, chat: &Scrollback) -> Vec<String> {
        let Some(query) = self.last_word().1.strip_prefix('@') else { return Vec::new() };
        let query = query.to_lowercase();
        let mut found: Vec<String> = Vec::new();
        for line in chat.lines.iter().rev().filter(|l| !l.msg.login.is_empty()) {
            let msg = &line.msg;
            let name: &str = if msg.name.is_ascii() { &msg.name } else { &msg.login };
            if name.to_lowercase().starts_with(&query) && !found.iter().any(|f| f == name) {
                found.push(name.to_owned());
                if found.len() == 8 {
                    break;
                }
            }
        }
        found
    }

    fn insert_mention(&mut self, name: &str) {
        let start = self.last_word().0;
        self.draft.truncate(start);
        self.draft.push_str(&format!("@{name} "));
        self.mention = 0;
        self.refocus = true;
    }

    fn picker_button(&mut self, ui: &mut egui::Ui, emotes: &mut Emotes) {
        if !self.icon.is_empty() {
            let url: Arc<str> = self.icon.as_str().into();
            let size = egui::vec2(emotes.width(&url, 24.0).min(40.0), 24.0);
            let (area, response) = ui.allocate_exact_size(size, egui::Sense::click());
            emotes.paint(ui, &url, area);
            if response.on_hover_text("Emote picker (Ctrl+E)").clicked() {
                self.toggle_picker = true;
            }
            return;
        }
        let button = ui.selectable_label(self.picker_open, "😀");
        if button.on_hover_text("Emote picker (Ctrl+E)").clicked() {
            self.toggle_picker = true;
        }
    }

    fn body(&mut self, ui: &mut egui::Ui, inbox: &Mutex<Inbox>, commands: &UnboundedSender<Command>,
        emotes: &mut Emotes,
        chat: &Scrollback,
    ) {
        let (user, notice) = {
            let i = lock(inbox);
            (i.user.clone(), i.notice.clone())
        };
        // The command list goes away once the box is emptied.
        if self.draft.is_empty() && notice == HELP {
            lock(inbox).notice.clear();
        } else if !notice.is_empty() {
            ui.label(&notice);
        }
        let Some(user) = user else {
            ui.horizontal(|ui| {
                self.picker_button(ui, emotes);
                ui.weak("Log in from Settings (⚙) to chat.");
            });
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
        let users = self.mentions(chat);
        self.mention = self.mention.min(users.len().saturating_sub(1));
        for (n, name) in users.iter().enumerate() {
            if ui.selectable_label(n == self.mention, format!("@{name}")).clicked() {
                self.insert_mention(name);
            }
        }
        // Keys for the list are taken before history and Tab completion.
        if !users.is_empty() && ui.memory(|m| m.has_focus(egui::Id::new("composer"))) {
            let (up, down, tab) = ui.input_mut(|i| {
                (
                    i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Tab),
                )
            });
            if up {
                self.mention = self.mention.saturating_sub(1);
            }
            if down {
                self.mention = (self.mention + 1).min(users.len() - 1);
            }
            if tab {
                self.insert_mention(&users[self.mention]);
            }
        }
        ui.horizontal(|ui| {
            let badges = lock(inbox).badges.clone();
            for badge in badges.split(',') {
                let role = badge.split('/').next().unwrap_or("");
                if !["broadcaster", "moderator", "vip", "subscriber", "founder"].contains(&role) {
                    continue;
                }
                if let Some(url) = emotes.badge_url(badge) {
                    let (area, response) = ui.allocate_exact_size(egui::Vec2::splat(18.0), egui::Sense::hover());
                    emotes.paint(ui, &url, area);
                    response.on_hover_text(format!("Your role: {role}"));
                } else {
                    ui.weak(role);
                }
            }
            if ui.memory(|m| m.has_focus(egui::Id::new("composer"))) {
                let up = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp));
                let down = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown));
                if (up || down) && !self.history.is_empty() {
                    self.cursor = if up { self.cursor.saturating_sub(1) } else { self.cursor + 1 };
                    self.cursor = self.cursor.min(self.history.len());
                    self.draft = self.history.get(self.cursor).cloned().unwrap_or_default();
                    self.refocus = true;
                }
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
            // Ctrl+Enter sends and keeps the text. Key auto-repeat is ignored.
            if ui.memory(|m| m.has_focus(id)) {
                let repeated = ui.input(|i| {
                    i.events.iter().any(|e| {
                        matches!(e, egui::Event::Key { key: egui::Key::Enter, repeat: true, .. })
                    })
                });
                let send = ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
                if send && !repeated {
                    self.submit(inbox, commands, true);
                }
            }
            crate::irc::note_script(&self.draft);
            let boxed = egui::Frame::NONE
                .fill(ui.visuals().extreme_bg_color)
                .corner_radius(10)
                .inner_margin(egui::Margin::symmetric(12, 10));
            let response = boxed
                .show(ui, |ui| {
                    let size = egui::vec2(ui.available_width(), 24.0);
                    let layout = egui::Layout::left_to_right(egui::Align::Center);
                    ui.allocate_ui_with_layout(size, layout, |ui| {
                        self.picker_button(ui, emotes);
                        let input = egui::TextEdit::singleline(&mut self.draft)
                            .id(id)
                            .lock_focus(true)
                            .char_limit(500)
                            .frame(egui::Frame::NONE)
                            .desired_width(f32::INFINITY)
                            .hint_text(format!("Send a message as {user}"));
                        ui.add(input)
                    })
                    .inner
                })
                .inner;
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                self.submit(inbox, commands, false);
                response.request_focus();
            }
        });
    }

    /// Returns what to tell the user.
    fn command(&mut self, text: &str, inbox: &Mutex<Inbox>, commands: &UnboundedSender<Command>) -> String {
        let mut words = text.split_whitespace();
        let name = words.next().unwrap_or("");
        let user = words.next().unwrap_or("").trim_start_matches(['@', '#']).to_ascii_lowercase();
        let rest: Vec<&str> = words.collect();
        let action = match name {
            "/clear" => Some(Action::Clear),
            "/ban" if !user.is_empty() => Some(Action::Ban { user: user.clone(), seconds: None, reason: rest.join(" ") }),
            "/timeout" if !user.is_empty() => {
                let seconds = rest.first().and_then(|s| s.parse::<u64>().ok());
                let reason = rest.iter().skip(usize::from(seconds.is_some())).copied().collect::<Vec<_>>().join(" ");
                Some(Action::Ban { user: user.clone(), seconds: Some(seconds.unwrap_or(600)), reason })
            }
            "/unban" | "/untimeout" if !user.is_empty() => Some(Action::Unban(user.clone())),
            _ => None,
        };
        let request = match name {
            "/join" if !user.is_empty() => Some(Request::Join(user)),
            "/close" => Some(Request::Close),
            "/clearlocal" => Some(Request::ClearLocal),
            _ => None,
        };
        if let Some(action) = action {
            let Some(room) = lock(inbox).room_id.clone() else { return "Not connected yet.".into() };
            let _ = commands.send(Command::Moderate { room, action });
        } else if request.is_some() {
            self.request = request;
        } else {
            return HELP.into();
        }
        self.draft.clear();
        String::new()
    }

    fn submit(&mut self, inbox: &Mutex<Inbox>, commands: &UnboundedSender<Command>, keep: bool) {
        // Line breaks would let a paste inject extra IRC commands.
        let text = self.draft.replace(['\r', '\n'], " ").trim().to_owned();
        if text.is_empty() {
            return;
        }
        if (text.starts_with('/') && !text.starts_with("/me ")) || text.starts_with('.') {
            let notice = self.command(&text, inbox, commands);
            lock(inbox).notice = notice;
            return;
        }
        let window = Duration::from_secs(30);
        let mut sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
        while sent.front().is_some_and(|t| t.elapsed() > window) {
            sent.pop_front();
        }
        let problem = if sent.len() >= 20 {
            "Too fast: wait a few seconds."
        } else {
            sent.push_back(Instant::now());
            self.history.push(text.clone());
            if self.history.len() > 50 {
                self.history.remove(0);
            }
            self.cursor = self.history.len();
            let _ = commands.send(Command::Send { text, reply: self.reply.clone() });
            if !keep {
                self.draft.clear();
                self.reply = None;
            }
            ""
        };
        lock(inbox).notice = problem.into();
    }
}

/// Login controls, shown inside the settings panel.
pub fn account(ui: &mut egui::Ui, inbox: &Mutex<Inbox>, commands: &UnboundedSender<Command>) {
    let (user, device, notice) = {
        let i = lock(inbox);
        (i.user.clone(), i.device.clone(), i.notice.clone())
    };
    ui.horizontal(|ui| {
        if let Some((url, code)) = device {
            ui.label(format!("Code: {code}"));
            if !url.is_empty() && ui.button("Copy activation link").clicked() {
                ui.ctx().copy_text(url);
            }
        } else if let Some(user) = user {
            ui.label(format!("Logged in as {user}"));
            if ui.button("Log out").clicked() {
                let _ = commands.send(Command::Logout);
            }
        } else if ui.button("Log in with Twitch").clicked() {
            let _ = commands.send(Command::Login);
        }
    });
    if !notice.is_empty() {
        ui.label(notice);
    }
}
