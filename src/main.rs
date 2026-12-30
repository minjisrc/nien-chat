mod auth;
mod chat_view;
mod composer;
mod emotes;
mod favorites;
mod import;
mod media;
mod irc;
mod net;
mod picker;
mod scrollback;
mod settings;
mod usercard;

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
    unread: bool,
    /// User whose card is open.
    card: Option<Box<str>>,
}

impl Tab {
    fn open(channel: String, limit: usize, ctx: egui::Context) -> Self {
        let inbox = Arc::new(Mutex::new(net::Inbox::default()));
        let (commands, alive) = net::spawn(channel.clone(), limit, inbox.clone(), ctx);
        let history = net::sent_texts(&channel);
        let composer = composer::Composer::with_history(history);
        let mut scrollback = scrollback::Scrollback::new(limit);
        scrollback.push(irc::today());
        Tab {
            channel,
            inbox,
            commands,
            _alive: alive,
            scrollback,
            view: Default::default(),
            composer,
            room: None,
            status: String::new(),
            removed: 0.0,
            pings: 0,
            unread: false,
            card: None,
        }
    }

    fn drain(&mut self, emotes: &mut emotes::Emotes, ctx: &egui::Context, settings: &settings::Settings) -> bool {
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
        let list = |text: &str| -> Vec<String> {
            text.split(',').map(|w| w.trim().to_lowercase()).filter(|w| !w.is_empty()).collect()
        };
        let (ignored, words) = (list(&settings.ignored), list(&settings.highlights));
        for mut msg in incoming {
            if (msg.event && !settings.events) || ignored.iter().any(|u| **u == *msg.login) {
                continue;
            }
            self.unread |= !msg.historical;
            if let Some(user) = &user {
                msg.mention = !(msg.system && msg.historical)
                    && *msg.login != **user && irc::mentions(&msg.text, user);
            }
            if !msg.system && !words.is_empty() {
                let text = msg.text.to_lowercase();
                msg.mention |= words.iter().any(|w| text.contains(w.as_str()));
            }
            if usercard::listed(&settings.quiet, &msg.login) {
                msg.mention = false;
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
    settings: settings::Settings,
    show_settings: bool,
    page: usize,
    /// Frames left to measure messages again after a font change.
    remeasure: u8,
    show_viewers: bool,
    /// Channel whose viewer list is open.
    viewers_channel: String,
    import_note: String,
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
        if !self.settings.cjk && irc::NEEDS_CJK.load(std::sync::atomic::Ordering::Relaxed) {
            self.settings.cjk = true;
            self.settings.apply_font(ui.ctx());
            self.remeasure = 2;
        }
        if self.remeasure > 0 {
            self.remeasure -= 1;
            self.emotes.generation += 1;
            ui.ctx().request_repaint();
        }
        let mut changed = None;
        for (n, tab) in self.tabs.iter_mut().enumerate() {
            if tab.drain(&mut self.emotes, ui.ctx(), &self.settings) {
                changed = Some(n);
            }
        }
        for (room, text) in std::mem::take(&mut self.emotes.events) {
            for tab in self.tabs.iter_mut().filter(|t| t.room.as_ref() == Some(&room)) {
                let notice = irc::ChatMessage {
                    name: "7TV".into(),
                    text: text.as_str().into(),
                    historical: true,
                    ..Default::default()
                };
                tab.removed += tab.scrollback.push(notice);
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
        let (mut rects, mut dragged) = (Vec::new(), None);
        let visible = self.settings.show_tabs || self.tabs.is_empty();
        ui.horizontal_wrapped(|ui| {
            if ui.button("⚙").on_hover_text("Settings (Ctrl+,)").clicked() {
                self.show_settings = !self.show_settings;
            }
            for (n, tab) in self.tabs.iter_mut().enumerate().filter(|_| visible) {
                let mut label = egui::RichText::new(format!("#{}", tab.channel));
                if tab.unread && n != self.active {
                    label = label.color(ui.visuals().hyperlink_color).strong();
                }
                if tab.pings > 0 && n != self.active {
                    label = egui::RichText::new(format!("#{} ({})", tab.channel, tab.pings))
                        .color(egui::Color32::from_rgb(230, 80, 80))
                        .strong();
                }
                let response = ui
                    .selectable_label(n == self.active, label)
                    .interact(egui::Sense::click_and_drag());
                rects.push(response.rect);
                if response.drag_stopped() {
                    dragged = Some(n);
                }
                if response.clicked() {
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
            let Some(response) = visible.then(|| ui.add(input)) else { return };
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
        if let Some(from) = dragged {
            let pointer = ui.input(|i| i.pointer.interact_pos());
            if let Some(to) = pointer.and_then(|p| rects.iter().position(|r| r.expand(8.0).contains(p))) {
                self.move_tab(from, to);
            }
        }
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

    fn join(&mut self, name: String, ctx: &egui::Context) {
        let Some(name) = channel_name(&name) else { return };
        self.active = match self.tabs.iter().position(|t| t.channel == name) {
            Some(n) => n,
            None => {
                self.tabs.push(Tab::open(name, self.limit, ctx.clone()));
                self.tabs.len() - 1
            }
        };
    }

    /// A floating window, so the chat stays visible while changing things.
    fn settings_window(&mut self, ctx: &egui::Context) {
        let mut open = !ctx.input(|i| i.key_pressed(egui::Key::Escape));
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .default_size([620.0, 400.0])
            .show(ctx, |ui| {
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(140.0);
                        for (n, name) in ["🎨 Appearance", "💬 Chat", "😀 Emotes", "👤 Account", "⌨ Shortcuts"].iter().enumerate() {
                            ui.selectable_value(&mut self.page, n, egui::RichText::new(*name).size(16.0));
                        }
                    });
                    ui.separator();
                    ui.vertical(|ui| self.settings_body(ui));
                });
            });
        self.show_settings &= open;
    }

    fn settings_body(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().id_salt("settings").auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
            match self.page {
                0..=2 => {
                    if self.settings.edit(ui, self.page) {
                        self.settings.apply_theme(ui.ctx());
                        self.settings.save();
                        self.emotes.generation += 1;
                    }
                    if self.page == 2 {
                        ui.add_space(12.0);
                        ui.heading("Favorites");
                        picker::favorites_ui(ui, &mut self.picker);
                    }
                }
                3 => {
                    ui.heading("Twitch account");
                    match self.tabs.get(self.active) {
                        Some(tab) => composer::account(ui, &tab.inbox, &tab.commands),
                        None => {
                            ui.label("Open a channel first.");
                        }
                    }
                    ui.add_space(12.0);
                    ui.heading("Chatterino");
                    if ui.button("Import open channels").clicked() {
                        self.import_note = match import::chatterino() {
                            Some(names) => {
                                let count = names.len();
                                for name in names {
                                    self.join(name, ui.ctx());
                                }
                                format!("Imported {count} channels.")
                            }
                            None => "Chatterino's window layout was not found.".into(),
                        };
                    }
                    ui.label(&self.import_note);
                }
                _ => {
                    egui::Grid::new("keys").striped(true).spacing([24.0, 8.0]).show(ui, |ui| {
                        for (keys, what) in [
                            ("Ctrl+1 … 9", "Switch tab"),
                            ("Ctrl+Shift+PageUp / PageDown", "Move tab"),
                            ("Ctrl+H", "Show or hide tabs"),
                            ("Ctrl+E", "Emote picker"),
                            ("Ctrl+F", "Filter messages"),
                            ("Ctrl+U", "Viewer list"),
                            ("Ctrl+,", "Settings"),
                            ("Ctrl+wheel", "Chat size"),
                            ("Ctrl + / Ctrl -", "Zoom everything"),
                            ("/help", "Chat commands"),
                        ] {
                            ui.strong(keys);
                            ui.label(what);
                            ui.end_row();
                        }
                    });
                }
            }
        });
    }

    fn move_tab(&mut self, from: usize, to: usize) {
        let active = self.tabs[self.active].channel.clone();
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = self.tabs.iter().position(|t| t.channel == active).unwrap_or(0);
    }

    /// Runs before any widget, so text fields do not take these keys.
    fn shortcuts(&mut self, ui: &mut egui::Ui) {
        use egui::{Key, Modifiers};
        let ctrl_shift = Modifiers::COMMAND | Modifiers::SHIFT;
        let digits = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
        // With the picker open, Ctrl+1 and Ctrl+2 change its tab instead.
        if self.picker.open {
            for (key, favorites) in [(Key::Num1, false), (Key::Num2, true)] {
                if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, key)) {
                    self.picker.select_tab(favorites);
                }
            }
        }
        let (left, right, hide, panel, number) = ui.input_mut(|i| {
            (
                i.consume_key(ctrl_shift, Key::PageUp),
                i.consume_key(ctrl_shift, Key::PageDown),
                i.consume_key(Modifiers::COMMAND, Key::H),
                i.consume_key(Modifiers::COMMAND, Key::Comma),
                digits.iter().position(|&k| i.consume_key(Modifiers::COMMAND, k)),
            )
        });
        if let Some(n) = number.filter(|&n| n < self.tabs.len()) {
            self.active = n;
            self.tabs[n].composer.focus();
        }
        if left && self.active > 0 {
            self.move_tab(self.active, self.active - 1);
        }
        if right && self.active + 1 < self.tabs.len() {
            self.move_tab(self.active, self.active + 1);
        }
        if hide {
            self.settings.show_tabs = !self.settings.show_tabs;
            self.settings.save();
        }
        self.show_settings ^= panel;
        // Only while no text field has the keyboard.
        if !self.settings.vim || self.tabs.is_empty() || ui.memory(|m| m.focused().is_some()) {
            return;
        }
        let (scroll, latest, write, step) = ui.input_mut(|i| {
            let latest = i.consume_key(Modifiers::SHIFT, Key::G);
            let mut key = |k| i.consume_key(Modifiers::NONE, k);
            let mut scroll = 0.0;
            for (k, by) in [(Key::J, 60.0), (Key::K, -60.0), (Key::D, 300.0), (Key::U, -300.0), (Key::G, -1e9)] {
                if key(k) {
                    scroll += by;
                }
            }
            let write = key(Key::I);
            let step = if key(Key::L) { 1 } else if key(Key::H) { self.tabs.len() - 1 } else { 0 };
            if write {
                // Keeps the "i" itself out of the text box.
                i.events.retain(|e| !matches!(e, egui::Event::Text(_)));
            }
            (scroll, latest, write, step)
        });
        self.active = (self.active + step) % self.tabs.len();
        let tab = &mut self.tabs[self.active];
        tab.view.scroll_by += scroll;
        tab.view.jump |= latest;
        if write {
            tab.composer.focus();
        }
    }

    fn contents(&mut self, ui: &mut egui::Ui) {
        // Paint the whole window, not only the area used by widgets.
        ui.expand_to_include_rect(ui.max_rect());
        self.shortcuts(ui);
        self.tab_bar(ui);
        let open: Vec<String> = self.tabs.iter().map(|t| t.channel.clone()).collect();
        if open != self.settings.channels {
            self.settings.channels = open;
            self.settings.save();
        }

        let toggle = ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::E));
        let viewers = ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::U));
        if self.settings.stats {
            ui.weak(format!(
                "RSS {:.0} MiB  |  images {:.1} MiB ({})",
                self.rss_mib,
                self.emotes.used_mib(),
                self.emotes.loaded()
            ));
        }
        if toggle {
            self.picker.open = !self.picker.open;
            self.picker.focus = self.picker.open;
            if let (false, Some(tab)) = (self.picker.open, self.tabs.get_mut(self.active)) {
                tab.composer.focus();
            }
        }
        self.emotes.set_picker_open(self.picker.open);
        if self.show_settings {
            self.settings_window(ui.ctx());
        }

        let Some(tab) = self.tabs.get_mut(self.active) else {
            ui.label("Type a channel name above and press Enter.");
            return;
        };
        tab.pings = 0;
        tab.unread = false;
        // The viewer list belongs to one channel: switching tabs closes it.
        if self.viewers_channel != tab.channel {
            self.show_viewers = false;
        }
        if viewers {
            self.viewers_channel = tab.channel.clone();
            self.show_viewers = !self.show_viewers;
            if let (true, Some(room)) = (self.show_viewers, &tab.room) {
                net::lock(&tab.inbox).chatters = None;
                let _ = tab.commands.send(net::Command::Chatters(room.clone()));
            }
        }
        self.emotes.set_room(tab.room.as_deref());
        if tab.status != "connected" {
            ui.weak(&tab.status);
        }
        ui.separator();

        let picker_height = if self.picker.open || self.show_viewers {
            (ui.available_height() * 0.45).min(300.0)
        } else {
            0.0
        };
        let size = egui::vec2(
            ui.available_width(),
            (ui.available_height() - picker_height - tab.composer.height()).max(0.0),
        );
        let removed = std::mem::take(&mut tab.removed);
        let chat = ui.allocate_ui(size, |ui| {
            ui.push_id(&tab.channel, |ui| {
                chat_view::show(ui, &mut tab.scrollback, &mut tab.view, &mut self.emotes, removed, &self.settings);
            });
        });
        let zoom = ui.input(|i| i.zoom_delta());
        if zoom != 1.0 && ui.rect_contains_pointer(chat.response.rect) {
            self.settings.zoom(zoom);
            self.settings.save();
            self.emotes.generation += 1;
        }
        tab.composer.picker_open = self.picker.open;
        tab.composer.icon.clone_from(&self.settings.icon);
        if std::mem::take(&mut tab.composer.toggle_picker) {
            self.picker.open = !self.picker.open;
            self.picker.focus = self.picker.open;
            ui.ctx().request_repaint();
        }
        if let Some(login) = tab.view.card.take() {
            net::lock(&tab.inbox).card = None;
            let _ = tab.commands.send(net::Command::UserInfo(login.to_string()));
            tab.card = Some(login);
        }
        if let Some(login) = tab.card.clone() {
            let context = usercard::Context {
                channel: &tab.channel,
                inbox: &tab.inbox,
                commands: &tab.commands,
                scrollback: &tab.scrollback,
                composer: &mut tab.composer,
                emotes: &mut self.emotes,
                settings: &mut self.settings,
            };
            if !usercard::show(ui.ctx(), &login, context) {
                tab.card = None;
            }
        }
        if let Some(id) = tab.view.delete.take() {
            if let Some(room) = tab.room.clone() {
                let action = net::Action::Delete(id.into());
                let _ = tab.commands.send(net::Command::Moderate { room, action });
            }
        }
        if let Some(request) = tab.composer.request.take() {
            match request {
                composer::Request::ClearLocal => tab.scrollback.lines.clear(),
                composer::Request::Join(name) => self.join(name, ui.ctx()),
                composer::Request::Close => {
                    self.tabs.remove(self.active);
                    self.active = self.active.saturating_sub(1);
                }
            }
            ui.ctx().request_repaint();
            return;
        }
        if let Some(reply) = tab.view.reply.take() {
            tab.composer.reply_to(reply);
        }
        tab.composer.show(ui, &tab.inbox, &tab.commands, &mut self.emotes, &tab.scrollback);

        if self.show_viewers {
            ui.separator();
            let chatters = net::lock(&tab.inbox).chatters.clone();
            match chatters {
                None => {
                    ui.label("Loading viewers...");
                }
                Some(Err(error)) => {
                    ui.label(error);
                }
                Some(Ok((total, names))) => {
                    ui.strong(format!("Viewers in #{}: {total}", tab.channel));
                    let height = ui.text_style_height(&egui::TextStyle::Body);
                    egui::ScrollArea::vertical().id_salt("viewers").auto_shrink(false).show_rows(
                        ui,
                        height,
                        names.len(),
                        |ui, rows| {
                            for name in &names[rows] {
                                ui.label(name);
                            }
                        },
                    );
                }
            }
        } else if self.picker.open {
            ui.separator();
            self.picker.animate = self.settings.animate_picker;
            picker::show(ui, &mut self.picker, &mut self.emotes);
            if let Some(url) = self.picker.new_icon.take() {
                self.settings.icon = url;
                self.settings.save();
                ui.ctx().request_repaint();
            }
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
    if std::env::var_os("TWITCH_CLIENT_ID").is_none() {
        std::env::set_var("TWITCH_CLIENT_ID", "0ml7868wg6da39204m4q6lth8gt9p6");
    }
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

    let settings = settings::Settings::load();
    let channels = if channels.is_empty() { settings.channels.clone() } else { channels };

    eframe::run_native(
        "Twitch Chat",
        eframe::NativeOptions::default(),
        Box::new(move |cc| {
            let tabs = channels
                .into_iter()
                .map(|c| Tab::open(c, limit, cc.egui_ctx.clone()))
                .collect();
            settings.apply_theme(&cc.egui_ctx);
            let mut settings = settings;
            settings.apply_font(&cc.egui_ctx);
            Ok(Box::new(App {
                settings,
                show_settings: false,
                page: 0,
                remeasure: 0,
                show_viewers: false,
                viewers_channel: String::new(),
                import_note: String::new(),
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
