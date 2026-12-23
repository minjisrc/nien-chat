//! Emote catalog and byte-bounded LRU texture cache.

use std::collections::HashMap;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, Rect, TextureHandle, TextureOptions};
use tokio::sync::mpsc::UnboundedSender;

use crate::irc::ChatMessage;
use crate::media::{self, Reply, Request, MAX_DECODED, STILL};

const MAX_IN_FLIGHT: usize = 6;

/// Reservation by kind: a thumbnail never exceeds 512x256 RGBA.
fn reservation(key: &str) -> usize {
    if key.ends_with(STILL) { 512 * 256 * 4 } else { MAX_DECODED }
}

struct Entry {
    frames: Vec<(TextureHandle, Duration)>,
    total: Duration,
    bytes: usize,
    last_used: u64,
    /// Has been painted in chat (not just in the picker).
    in_chat: bool,
}

pub struct Emotes {
    /// One catalog per room id; textures and budget are shared.
    catalogs: HashMap<String, HashMap<String, Arc<str>>>,
    room: Option<String>,
    cache: HashMap<Arc<str>, Entry>,
    pending: HashMap<Arc<str>, ()>,
    failed: HashMap<Arc<str>, Instant>,
    /// Learned width/height ratio; survives eviction.
    aspect: HashMap<Arc<str>, f32>,
    used: usize,
    limit: usize,
    frame: u64,
    picker_open: bool,
    /// (lowercase name, name, url), sorted.
    pub names: Vec<(String, String, Arc<str>)>,
    pub generation: u64,
    tx: UnboundedSender<Request>,
    rx: mpsc::Receiver<Reply>,
}

impl Emotes {
    pub fn new(limit: usize, ctx: egui::Context) -> Self {
        let (tx, rx) = media::spawn(ctx);
        Self {
            catalogs: HashMap::new(),
            room: None,
            cache: HashMap::new(),
            pending: HashMap::new(),
            failed: HashMap::new(),
            aspect: HashMap::new(),
            used: 0,
            limit,
            frame: 0,
            picker_open: false,
            names: Vec::new(),
            generation: 0,
            tx,
            rx,
        }
    }

    pub fn used_mib(&self) -> f32 {
        self.used as f32 / (1 << 20) as f32
    }

    pub fn loaded(&self) -> usize {
        self.cache.len()
    }

    pub fn load_catalog(&self, room_id: String) {
        let _ = self.tx.send(Request::Catalog(room_id));
    }

    pub fn url_for(&self, word: &str, msg: &ChatMessage) -> Option<Arc<str>> {
        if let Some((_, id)) = msg.emotes.iter().find(|(name, _)| &**name == word) {
            let url = format!("https://static-cdn.jtvnw.net/emoticons/v2/{id}/default/dark/1.0");
            return Some(url.into());
        }
        self.catalogs.get(self.room.as_ref()?)?.get(word).cloned()
    }

    pub fn set_room(&mut self, room: Option<&str>) {
        if self.room.as_deref() != room {
            self.room = room.map(str::to_owned);
            self.rebuild_names();
        }
    }

    pub fn forget_room(&mut self, room: &str) {
        self.catalogs.remove(room);
    }

    fn rebuild_names(&mut self) {
        let catalog = self.room.as_ref().and_then(|r| self.catalogs.get(r));
        self.names = catalog
            .into_iter()
            .flatten()
            .filter(|(n, _)| !n.starts_with('\u{1}'))
            .map(|(n, u)| (n.to_lowercase(), n.clone(), u.clone()))
            .collect();
        self.names.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    }

    pub fn badge_url(&self, key: &str) -> Option<Arc<str>> {
        let catalog = self.catalogs.get(self.room.as_ref()?)?;
        catalog.get(&format!("\u{1}{key}")).cloned()
    }

    pub fn width(&self, url: &str, height: f32) -> f32 {
        height * self.aspect.get(url).copied().unwrap_or(1.0)
    }

    pub fn begin_frame(&mut self, ctx: &egui::Context) {
        self.frame += 1;
        while let Ok(reply) = self.rx.try_recv() {
            match reply {
                Reply::Catalog(room, found) => {
                    self.catalogs.insert(room, found);
                    self.generation += 1;
                    self.rebuild_names();
                }
                Reply::Image(url, result) => self.finish(ctx, url, result),
            }
        }
    }

    fn finish(&mut self, ctx: &egui::Context, url: Arc<str>, result: Option<media::Frames>) {
        self.pending.remove(&url);
        self.used -= reservation(&url); // release the reservation
        // A thumbnail arriving after the picker was closed is discarded.
        if url.ends_with(STILL) && !self.picker_open {
            return;
        }
        let Some(decoded) = result.filter(|f| !f.is_empty()) else {
            self.failed.insert(url, Instant::now());
            return;
        };
        let (w, h) = decoded[0].0.dimensions();
        let aspect = (w as f32 / h.max(1) as f32).clamp(0.5, 4.0);
        if (self.aspect.insert(url.clone(), aspect).unwrap_or(1.0) - aspect).abs() > 0.01
            && !url.ends_with(STILL)
        {
            self.generation += 1;
        }
        let (mut bytes, mut total) = (0, Duration::ZERO);
        let frames = decoded
            .into_iter()
            .map(|(img, delay)| {
                let size = [img.width() as usize, img.height() as usize];
                bytes += img.as_raw().len();
                total += delay;
                let color = ColorImage::from_rgba_unmultiplied(size, img.as_raw());
                (ctx.load_texture(&*url, color, TextureOptions::LINEAR), delay)
            })
            .collect();
        self.used += bytes;
        self.cache.insert(url, Entry { frames, total, bytes, last_used: self.frame, in_chat: false });
    }

    /// Evicts the least recently used until it fits, never what is visible.
    fn make_room(&mut self, bytes: usize) -> bool {
        while self.used + bytes > self.limit {
            let oldest = self
                .cache
                .iter()
                .filter(|(_, e)| e.last_used + 1 < self.frame)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone());
            let Some(entry) = oldest.and_then(|k| self.cache.remove(&k)) else {
                return false;
            };
            self.used -= entry.bytes;
        }
        true
    }

    /// On picker close, frees everything the chat has not used.
    pub fn set_picker_open(&mut self, open: bool) {
        if self.picker_open && !open {
            let used = &mut self.used;
            self.cache.retain(|_, e| {
                if !e.in_chat {
                    *used -= e.bytes;
                }
                e.in_chat
            });
            // Return free heap pages to the system.
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            unsafe {
                libc::malloc_trim(0);
            }
        }
        self.picker_open = open;
    }

    /// Paints a chat emote; requests it if missing.
    pub fn paint(&mut self, ui: &egui::Ui, url: &Arc<str>, area: Rect) {
        if self.draw(ui, url, area) {
            if let Some(entry) = self.cache.get_mut(url) {
                entry.in_chat = true;
            }
        } else {
            placeholder(ui, area);
            self.request(url);
        }
    }

    /// Paints only if already cached.
    pub fn draw(&mut self, ui: &egui::Ui, url: &str, area: Rect) -> bool {
        let Some(entry) = self.cache.get_mut(url) else {
            return false;
        };
        entry.last_used = self.frame;
        let total = entry.total.as_millis().max(1);
        let mut t = (ui.input(|i| i.time) * 1000.0) as u128 % total;
        let mut current = 0;
        for (i, (_, delay)) in entry.frames.iter().enumerate() {
            current = i;
            if t < delay.as_millis() {
                break;
            }
            t -= delay.as_millis();
        }
        let (texture, delay) = &entry.frames[current];
        let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        ui.painter().image(texture.id(), area, uv, Color32::WHITE);
        if entry.frames.len() > 1 {
            let left = delay.as_millis().saturating_sub(t) as u64;
            ui.ctx().request_repaint_after(Duration::from_millis(left.max(1)));
        }
        true
    }

    pub fn request(&mut self, url: &Arc<str>) {
        let retry_later = self
            .failed
            .get(url)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(60));
        if retry_later
            || self.cache.contains_key(url)
            || self.pending.contains_key(url)
            || self.pending.len() >= MAX_IN_FLIGHT
        {
            return;
        }
        // Reserve before downloading: the limit includes what is in flight.
        let bytes = reservation(url);
        if self.make_room(bytes) && self.tx.send(Request::Image(url.clone())).is_ok() {
            self.used += bytes;
            self.pending.insert(url.clone(), ());
        }
    }
}

pub fn placeholder(ui: &egui::Ui, area: Rect) {
    ui.painter().rect_filled(area.shrink(4.0), 3.0, ui.visuals().faint_bg_color);
}
