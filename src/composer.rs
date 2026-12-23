//! Login controls and message input.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use eframe::egui;
use tokio::sync::mpsc::UnboundedSender;

use crate::emotes::Emotes;
use crate::net::{lock, Command, Inbox};
use crate::scrollback::Scrollback;

/// State of a Tab cycle. It stays valid while the draft is unchanged.
struct Completion {
    start: usize,
    matches: Vec<String>,
    index: usize,
    result: String,
}

#[derive(Default)]
pub struct Composer {
    draft: String,
    sent: VecDeque<Instant>,
    completion: Option<Completion>,
    /// Focus the input and move the cursor to the end on the next frame.
    refocus: bool,
}

impl Composer {
    pub fn insert(&mut self, word: &str) {
        if !self.draft.is_empty() && !self.draft.ends_with(' ') {
            self.draft.push(' ');
        }
        self.draft.push_str(word);
        self.draft.push(' ');
        self.refocus = true;
    }

    /// Completes the last word; repeated calls cycle through the matches.
    fn complete(&mut self, backwards: bool, emotes: &Emotes, chat: &Scrollback) {
        match &mut self.completion {
            Some(c) if c.result == self.draft => {
                let step = if backwards { c.matches.len() - 1 } else { 1 };
                c.index = (c.index + step) % c.matches.len();
            }
            _ => {
                let start = self.draft.rfind(' ').map_or(0, |i| i + 1);
                let word = &self.draft[start..];
                let mention = word.starts_with('@');
                let query = word.trim_start_matches('@').to_lowercase();
                if word.is_empty() {
                    return;
                }
                let mut matches: Vec<String> = Vec::new();
                if !mention {
                    let found = emotes.names.iter().filter(|e| e.0.starts_with(&query));
                    matches.extend(found.map(|e| e.1.clone()));
                }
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
                if matches.is_empty() {
                    return;
                }
                self.completion = Some(Completion { start, matches, index: 0, result: String::new() });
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

    pub fn show(&mut self, ui: &mut egui::Ui, inbox: &Mutex<Inbox>, commands: &UnboundedSender<Command>,
        emotes: &Emotes,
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
        while self.sent.front().is_some_and(|t| t.elapsed() > window) {
            self.sent.pop_front();
        }
        let problem = if (text.starts_with('/') && !text.starts_with("/me ")) || text.starts_with('.') {
            "Only the /me command is supported."
        } else if self.sent.len() >= 20 {
            "Too fast: wait a few seconds."
        } else {
            self.sent.push_back(Instant::now());
            let _ = commands.send(Command::Send(text));
            self.draft.clear();
            ""
        };
        lock(inbox).notice = problem.into();
    }
}
