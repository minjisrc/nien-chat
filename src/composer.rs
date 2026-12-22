//! Login controls and message input.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use eframe::egui;
use tokio::sync::mpsc::UnboundedSender;

use crate::net::{lock, Command, Inbox};

#[derive(Default)]
pub struct Composer {
    draft: String,
    sent: VecDeque<Instant>,
}

impl Composer {
    pub fn insert(&mut self, word: &str) {
        if !self.draft.is_empty() && !self.draft.ends_with(' ') {
            self.draft.push(' ');
        }
        self.draft.push_str(word);
        self.draft.push(' ');
    }

    pub fn show(&mut self, ui: &mut egui::Ui, inbox: &Mutex<Inbox>, commands: &UnboundedSender<Command>) {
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
            let input = egui::TextEdit::singleline(&mut self.draft)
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
