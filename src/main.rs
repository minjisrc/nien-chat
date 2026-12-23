mod auth;
mod chat_view;
mod composer;
mod emotes;
mod media;
mod irc;
mod net;
mod picker;
mod scrollback;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;

struct Tab {
    channel: String,
    inbox: Arc<Mutex<net::Inbox>>,
    commands: tokio::sync::mpsc::UnboundedSender<net::Command>,
    _alive: tokio::sync::oneshot::Sender<()>,
    scrollback: scrollback::Scrollback,
    view: chat_view::ViewState,
    composer: composer::Composer,
    room: Option<String>,
    status: String,
    /// Height dropped from the top since this tab was last drawn.
    removed: f32,
    /// Unseen mentions.
    pings: usize,
}

impl Tab {
    fn open(channel: String, limit: usize, ctx: egui::Context) -> Self {
        let inbox = Arc::new(Mutex::new(net::Inbox::default()));
        let (commands, alive) = net::spawn(channel.clone(), limit, inbox.clone(), ctx);
        Tab {
            channel,
            inbox,
            commands,
            _alive: alive,
            scrollback: scrollback::Scrollback::new(limit),
            view: Default::default(),
            composer: Default::default(),
            room: None,
            status: String::new(),
            removed: 0.0,
            pings: 0,
        }
    }

    fn drain(&mut self, emotes: &mut emotes::Emotes, ctx: &egui::Context) -> bool {
        let (incoming, deletions, room, changed, user) = {
            let mut i = net::lock(&self.inbox);
            self.status.clone_from(&i.status);
            (
                std::mem::take(&mut i.messages),
                std::mem::take(&mut i.deletions),
                i.room_id.clone(),
                std::mem::take(&mut i.account_changed),
                i.user.clone(),
            )
        };
        if self.room.is_none() {
            if let Some(id) = room {
                emotes.load_catalog(id.clone());
                self.room = Some(id);
            }
        }
        // Apply to older messages before adding the new batch.
        for deletion in deletions {
            for line in self.scrollback.lines.iter_mut().filter(|l| deletion.matches(&l.msg)) {
                line.msg.deleted = true;
            }
        }
        for mut msg in incoming {
            if let Some(user) = &user {
                msg.mention = *msg.login != **user && irc::mentions(&msg.text, user);
            }
            if msg.mention && !msg.historical {
                self.pings += 1;
                if !ctx.input(|i| i.focused) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                        egui::UserAttentionType::Informational,
                    ));
                }
            }
            self.removed += self.scrollback.push(msg);
        }
        changed
    }
}

fn channel_name(input: &str) -> Option<String> {
    let name = input.trim().trim_start_matches('#').to_ascii_lowercase();
    let valid = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then_some(name)
}

struct App {
    tabs: Vec<Tab>,
    active: usize,
    new_channel: String,
    limit: usize,
    emotes: emotes::Emotes,
    picker: picker::Picker,
    rss_mib: f32,
    rss_read: Option<Instant>,
}

/// Resident memory of the process as reported by the kernel (Linux only).
fn rss_mib() -> Option<f32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kib: f32 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib / 1024.0)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.rss_read.map_or(true, |t| t.elapsed() >= Duration::from_secs(1)) {
            self.rss_mib = rss_mib().unwrap_or(0.0);
            self.rss_read = Some(Instant::now());
        }

        self.emotes.begin_frame(ui.ctx());
        let mut changed = None;
        for (n, tab) in self.tabs.iter_mut().enumerate() {
            if tab.drain(&mut self.emotes, ui.ctx()) {
                changed = Some(n);
            }
        }
        if let Some(changed) = changed {
            // Reload catalogs: badges depend on the login.
            self.tabs.iter_mut().for_each(|t| t.room = None);
            for (n, tab) in self.tabs.iter().enumerate() {
                if n != changed {
                    let _ = tab.commands.send(net::Command::Reconnect);
                }
            }
        }

        egui::Frame::central_panel(ui.style()).show(ui, |ui| self.contents(ui));
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
}

impl App {
    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        let mut close = None;
        ui.horizontal_wrapped(|ui| {
            for (n, tab) in self.tabs.iter_mut().enumerate() {
                let mut label = egui::RichText::new(format!("#{}", tab.channel));
                if tab.pings > 0 && n != self.active {
                    label = egui::RichText::new(format!("#{} ({})", tab.channel, tab.pings))
                        .color(egui::Color32::from_rgb(230, 80, 80))
                        .strong();
                }
                if ui.selectable_label(n == self.active, label).clicked() {
                    self.active = n;
                    tab.composer.focus();
                }
                if ui.small_button("×").clicked() {
                    close = Some(n);
                }
                ui.separator();
            }
            let input = egui::TextEdit::singleline(&mut self.new_channel)
                .hint_text("+ channel")
                .desired_width(120.0);
            let response = ui.add(input);
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                if let Some(name) = channel_name(&self.new_channel) {
                    self.active = match self.tabs.iter().position(|t| t.channel == name) {
                        Some(n) => n,
                        None => {
                            self.tabs.push(Tab::open(name, self.limit, ui.ctx().clone()));
                            self.tabs.len() - 1
                        }
                    };
                    self.new_channel.clear();
                }
            }
        });
        if let Some(n) = close {
            let tab = self.tabs.remove(n);
            if let Some(room) = tab.room {
                self.emotes.forget_room(&room);
            }
            if n < self.active {
                self.active -= 1;
            }
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
    }

    fn contents(&mut self, ui: &mut egui::Ui) {
        self.tab_bar(ui);

        let mut toggle = ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::E));
        ui.horizontal(|ui| {
            toggle |= ui.selectable_label(self.picker.open, "Emote picker (Ctrl+E)").clicked();
            ui.label(format!(
                "RSS {:.0} MiB  |  images {:.1} MiB ({})",
                self.rss_mib,
                self.emotes.used_mib(),
                self.emotes.loaded()
            ));
        });
        if toggle {
            self.picker.open = !self.picker.open;
            self.picker.focus = self.picker.open;
            if let (false, Some(tab)) = (self.picker.open, self.tabs.get_mut(self.active)) {
                tab.composer.focus();
            }
        }
        self.emotes.set_picker_open(self.picker.open);

        let Some(tab) = self.tabs.get_mut(self.active) else {
            ui.label("Type a channel name above and press Enter.");
            return;
        };
        tab.pings = 0;
        self.emotes.set_room(tab.room.as_deref());
        ui.label(format!("{}  |  {} messages", tab.status, tab.scrollback.lines.len()));
        ui.separator();

        let picker_height = if self.picker.open {
            (ui.available_height() * 0.45).min(300.0)
        } else {
            0.0
        };
        let size = egui::vec2(
            ui.available_width(),
            (ui.available_height() - picker_height - tab.composer.height()).max(0.0),
        );
        let removed = std::mem::take(&mut tab.removed);
        ui.allocate_ui(size, |ui| {
            ui.push_id(&tab.channel, |ui| {
                chat_view::show(ui, &mut tab.scrollback, &mut tab.view, &mut self.emotes, removed);
            });
        });
        if let Some(reply) = tab.view.reply.take() {
            tab.composer.reply_to(reply);
        }
        tab.composer.show(ui, &tab.inbox, &tab.commands, &mut self.emotes, &tab.scrollback);

        if self.picker.open {
            ui.separator();
            picker::show(ui, &mut self.picker, &mut self.emotes);
            if let Some(name) = self.picker.picked.take() {
                tab.composer.insert(&name);
                ui.ctx().request_repaint();
            }
            if !self.picker.open {
                tab.composer.focus();
                ui.ctx().request_repaint();
            }
        }
    }
}

fn main() -> eframe::Result {
    // Must run before any thread is created.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 128 * 1024);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
    }

    let mut args = std::env::args().skip(1);
    let channels: Vec<String> = args
        .next()
        .map(|list| list.split(',').filter_map(channel_name).collect())
        .unwrap_or_default();
    let limit = args.next().and_then(|v| v.parse().ok()).unwrap_or(1000usize).clamp(50, 20_000);
    let image_mib = args.next().and_then(|v| v.parse().ok()).unwrap_or(64usize).clamp(16, 512);

    // Only fails if a provider was already installed.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    eframe::run_native(
        "Twitch Chat",
        eframe::NativeOptions::default(),
        Box::new(move |cc| {
            let tabs = channels
                .into_iter()
                .map(|c| Tab::open(c, limit, cc.egui_ctx.clone()))
                .collect();
            Ok(Box::new(App {
                tabs,
                active: 0,
                new_channel: String::new(),
                limit,
                emotes: emotes::Emotes::new(image_mib << 20, cc.egui_ctx.clone()),
                picker: Default::default(),
                rss_mib: 0.0,
                rss_read: None,
            }))
        }),
    )
}
