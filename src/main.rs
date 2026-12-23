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

struct App {
    channel: String,
    inbox: Arc<Mutex<net::Inbox>>,
    scrollback: scrollback::Scrollback,
    view: chat_view::ViewState,
    emotes: emotes::Emotes,
    catalog_requested: bool,
    picker: picker::Picker,
    composer: composer::Composer,
    commands: tokio::sync::mpsc::UnboundedSender<net::Command>,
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

        // Drain the inbox while holding the lock as briefly as possible.
        let (incoming, status, room_id, deletions) = {
            let mut inbox = self.inbox.lock().unwrap_or_else(|e| e.into_inner());
            (std::mem::take(&mut inbox.messages), inbox.status.clone(), inbox.room_id.clone(), std::mem::take(&mut inbox.deletions))
        };
        if let (false, Some(id)) = (self.catalog_requested, room_id) {
            self.emotes.load_catalog(id);
            self.catalog_requested = true;
        }
        self.emotes.begin_frame(ui.ctx());
        // Apply to older messages before adding the new batch.
        for deletion in deletions {
            for line in self.scrollback.lines.iter_mut().filter(|l| deletion.matches(&l.msg)) {
                line.msg.deleted = true;
            }
        }
        let mut removed_height = 0.0;
        for msg in incoming {
            removed_height += self.scrollback.push(msg);
        }

        egui::Frame::central_panel(ui.style()).show(ui, |ui| {
            ui.toggle_value(&mut self.picker.open, "Emote picker");
            ui.label(format!(
                "#{}  |  {}  |  {} messages  |  RSS {:.0} MiB  |  images {:.1} MiB ({})",
                self.channel,
                status,
                self.scrollback.lines.len(),
                self.rss_mib,
                self.emotes.used_mib(),
                self.emotes.loaded()
            ));
            ui.separator();
            self.emotes.set_picker_open(self.picker.open);
            let picker_height = if self.picker.open {
                (ui.available_height() * 0.45).min(300.0)
            } else {
                0.0
            };
            let size = egui::vec2(ui.available_width(), (ui.available_height() - picker_height - 56.0).max(0.0));
            ui.allocate_ui(size, |ui| {
                chat_view::show(ui, &mut self.scrollback, &mut self.view, &mut self.emotes, removed_height);
            });
            self.composer.show(ui, &self.inbox, &self.commands, &self.emotes, &self.scrollback);
            if self.picker.open {
                ui.separator();
                picker::show(ui, &mut self.picker, &mut self.emotes);
                if let Some(name) = self.picker.picked.take() {
                    self.composer.insert(&name);
                    ui.ctx().request_repaint();
                }
            }
        });

        ui.ctx().request_repaint_after(Duration::from_secs(1));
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
    let channel = args
        .next()
        .map(|c| c.trim_start_matches('#').to_ascii_lowercase())
        .filter(|c| !c.is_empty() && c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_'));
    let Some(channel) = channel else {
        eprintln!("Usage: twitch-chat <channel> [max_messages] [image_MiB]");
        std::process::exit(2);
    };
    let limit = args.next().and_then(|v| v.parse().ok()).unwrap_or(1000usize).clamp(50, 20_000);
    let image_mib = args.next().and_then(|v| v.parse().ok()).unwrap_or(64usize).clamp(16, 512);

    // Only fails if a provider was already installed.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    eframe::run_native(
        "Twitch Chat",
        eframe::NativeOptions::default(),
        Box::new(move |cc| {
            let inbox = Arc::new(Mutex::new(net::Inbox::default()));
            let commands = net::spawn(channel.clone(), limit, inbox.clone(), cc.egui_ctx.clone());
            Ok(Box::new(App {
                channel,
                inbox,
                scrollback: scrollback::Scrollback::new(limit),
                view: Default::default(),
                emotes: emotes::Emotes::new(image_mib << 20, cc.egui_ctx.clone()),
                catalog_requested: false,
                picker: Default::default(),
                composer: Default::default(),
                commands,
                rss_mib: 0.0,
                rss_read: None,
            }))
        }),
    )
}
