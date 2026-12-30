//! Card for a clicked user: account details, local options, moderation and messages.

use std::sync::Mutex;

use eframe::egui::{self, Color32};
use tokio::sync::mpsc::UnboundedSender;

use crate::composer::Composer;
use crate::emotes::Emotes;
use crate::net::{lock, Action, Command, Inbox};
use crate::scrollback::Scrollback;
use crate::settings::Settings;

const TIMEOUTS: [(&str, u64); 8] =
    [("1s", 1), ("30s", 30), ("1m", 60), ("5m", 300), ("30m", 1800), ("1h", 3600), ("1d", 86_400), ("1w", 604_800)];

/// Adds or removes `name` in a comma-separated list.
fn set_listed(list: &mut String, name: &str, on: bool) {
    let mut names: Vec<&str> = list.split(',').map(str::trim).filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(name)).collect();
    if on {
        names.push(name);
    }
    *list = names.join(",");
}

pub fn listed(list: &str, name: &str) -> bool {
    list.split(',').any(|n| n.trim().eq_ignore_ascii_case(name))
}

fn open_url(url: &str) {
    if let Err(e) = std::process::Command::new("xdg-open").arg(url).spawn() {
        eprintln!("could not open the browser: {e}");
    }
}

pub struct Context<'a> {
    pub channel: &'a str,
    pub inbox: &'a Mutex<Inbox>,
    pub commands: &'a UnboundedSender<Command>,
    pub scrollback: &'a Scrollback,
    pub composer: &'a mut Composer,
    pub emotes: &'a mut Emotes,
    pub settings: &'a mut Settings,
}

/// Returns false once the window is closed.
pub fn show(ctx: &egui::Context, login: &str, c: Context) -> bool {
    let (card, room, badges) = {
        let i = lock(c.inbox);
        (i.card.clone(), i.room_id.clone(), i.badges.clone())
    };
    let moderator = badges.split(',').any(|b| b.starts_with("moderator/") || b.starts_with("broadcaster/"));
    let mut open = true;
    egui::Window::new(format!("@{login}")).open(&mut open).collapsible(false).default_width(560.0).show(ctx, |ui| {
        ui.horizontal(|ui| {
            let (area, _) = ui.allocate_exact_size(egui::Vec2::splat(80.0), egui::Sense::hover());
            if let Some(Ok(card)) = &card {
                c.emotes.paint(ui, &card.avatar.as_str().into(), area);
            }
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.strong(login);
                    if ui.small_button("📋").on_hover_text("Copy name").clicked() {
                        ui.ctx().copy_text(login.to_owned());
                    }
                });
                match &card {
                    None => {
                        ui.label("Loading...");
                    }
                    Some(Err(error)) => {
                        ui.label(error);
                    }
                    Some(Ok(card)) => {
                        let followers = card.followers.map_or("unavailable".to_owned(), |f| f.to_string());
                        ui.label(format!("Followers: {followers}"));
                        ui.label(format!("Created: {}", card.created));
                        ui.horizontal(|ui| {
                            ui.weak(format!("ID: {}", card.id));
                            if ui.small_button("📋").on_hover_text("Copy ID").clicked() {
                                ui.ctx().copy_text(card.id.clone());
                            }
                        });
                    }
                }
                // If IVR is unavailable, use the badge on their latest message.
                let months = c.scrollback.lines.iter().rev().filter(|l| &*l.msg.login == login).find_map(|l| {
                    l.msg.badge_info.split(',').find_map(|b| b.strip_prefix("subscriber/").or_else(|| b.strip_prefix("founder/")))
                });
                match &card {
                    Some(Ok(crate::net::Card { subscription: Some(line), .. })) => {
                        if !line.is_empty() {
                            ui.label(line);
                        }
                    }
                    _ => {
                        if let Some(months) = months {
                            ui.label(format!("★ Subscribed for {months} months"));
                        }
                    }
                }
            });
        });
        ui.separator();

        ui.horizontal_wrapped(|ui| {
            let mut changed = false;
            let mut ignored = listed(&c.settings.ignored, login);
            if ui.checkbox(&mut ignored, "Ignore").on_hover_text("Hides their new messages in this app").changed() {
                set_listed(&mut c.settings.ignored, login, ignored);
                changed = true;
            }
            let mut quiet = listed(&c.settings.quiet, login);
            if ui.checkbox(&mut quiet, "Ignore highlights").changed() {
                set_listed(&mut c.settings.quiet, login, quiet);
                changed = true;
            }
            if ui.button("Mention").clicked() {
                c.composer.insert(&format!("@{login}"));
            }
            if ui.button("Profile").clicked() {
                open_url(&format!("https://www.twitch.tv/{login}"));
            }
            if ui.button("Usercard").clicked() {
                open_url(&format!("https://www.twitch.tv/popout/{}/viewercard/{login}", c.channel));
            }
            ui.label("Notes");
            let note = c.settings.notes.entry(login.to_owned()).or_default();
            changed |= ui.text_edit_singleline(note).changed();
            if changed {
                c.settings.save();
            }
        });

        if let Some(room) = room.as_ref().filter(|_| moderator) {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                let send = |action| {
                    let _ = c.commands.send(Command::Moderate { room: room.clone(), action });
                };
                if ui.button(egui::RichText::new("🚫 Unban").color(Color32::GREEN)).clicked() {
                    send(Action::Unban(login.to_owned()));
                }
                ui.separator();
                for (label, seconds) in TIMEOUTS {
                    if ui.button(label).on_hover_text("Timeout").clicked() {
                        send(Action::Ban { user: login.to_owned(), seconds: Some(seconds), reason: String::new() });
                    }
                }
                ui.separator();
                if ui.button(egui::RichText::new("🚫 Ban").color(Color32::LIGHT_RED)).clicked() {
                    send(Action::Ban { user: login.to_owned(), seconds: None, reason: String::new() });
                }
            });
        }

        ui.separator();
        let said: Vec<_> = c.scrollback.lines.iter().filter(|l| &*l.msg.login == login).collect();
        ui.strong(format!("Messages in #{}: {}", c.channel, said.len()));
        egui::ScrollArea::vertical().id_salt("card-messages").max_height(220.0).stick_to_bottom(true).show(ui, |ui| {
            for line in said {
                let msg = &line.msg;
                let time = crate::irc::clock(msg.time, c.settings.clock12);
                let text = egui::RichText::new(format!("{time}  {}", msg.text));
                ui.label(if msg.deleted { text.weak().strikethrough() } else { text });
            }
        });
    });
    open
}
