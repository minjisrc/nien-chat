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
    if key.ends_with(STILL) { 512 * 256 * 4 } else { MAX_DECODED / 8 }
}

struct Entry {
    frames: Vec<(TextureHandle, Duration)>,
    total: Duration,
    bytes: usize,
    last_used: u64,
    seen: Instant,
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
    swept: Instant,
    picker_open: bool,
    /// (lowercase name, name, url), sorted.
    pub names: Vec<(String, String, Arc<str>)>,
    pub generation: u64,
    /// Live emote changes to announce: (room, text).
    pub events: Vec<(String, String)>,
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
            swept: Instant::now(),
            picker_open: false,
            names: Vec::new(),
            generation: 0,
            events: Vec::new(),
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
        let url = self.catalogs.get(self.room.as_ref()?)?.get(word)?;
        // In other people's messages, Twitch emotes come only from their tags.
        (msg.own || !url.contains("static-cdn.jtvnw.net")).then(|| url.clone())
    }

    pub fn set_room(&mut self, room: Option<&str>) {
        if self.room.as_deref() != room {
            self.room = room.map(str::to_owned);
            self.rebuild_names();
        }
    }

    pub fn forget_room(&mut self, room: &str) {
        self.catalogs.remove(room);
        let _ = self.tx.send(Request::Forget(room.to_owned()));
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

    /// Splits a word like "Cheer100" into its animated image and amount.
    pub fn cheer(&self, word: &str) -> Option<(Arc<str>, u32)> {
        let digits = word.find(|c: char| c.is_ascii_digit())?;
        let (prefix, amount) = word.split_at(digits);
        let amount: u32 = amount.parse().ok()?;
        let catalog = self.catalogs.get(self.room.as_ref()?)?;
        let prefix = prefix.to_lowercase();
        let url = [100_000, 10_000, 5000, 1000, 100, 1]
            .into_iter()
            .filter(|&tier| tier <= amount)
            .find_map(|tier| catalog.get(&format!("\u{1}cheer:{prefix}:{tier}")))?;
        Some((url.clone(), amount))
    }

    pub fn badge_url(&self, key: &str) -> Option<Arc<str>> {
        let catalog = self.catalogs.get(self.room.as_ref()?)?;
        catalog.get(&format!("\u{1}{key}")).cloned()
    }

    /// Pixel size of the downloaded image.
    pub fn size(&self, url: &str) -> Option<[usize; 2]> {
        Some(self.cache.get(url)?.frames.first()?.0.size())
    }

    pub fn width(&self, url: &str, height: f32) -> f32 {
        let declared = || url.split("#ar=").nth(1)?.split('#').next()?.parse::<f32>().ok();
        let ratio = self.aspect.get(url).copied().or_else(declared).unwrap_or(1.0_f32);
        height * ratio.clamp(0.25, 10.0)
    }

    pub fn begin_frame(&mut self, ctx: &egui::Context) {
        self.frame += 1;
        self.drop_idle();
        while let Ok(reply) = self.rx.try_recv() {
            match reply {
                Reply::Catalog(room, found) => {
                    self.catalogs.insert(room, found);
                    self.generation += 1;
                    self.rebuild_names();
                }
                Reply::Update(room, removed, added) => {
                    if let Some(catalog) = self.catalogs.get_mut(&room) {
                        // A name in both lists was only modified: not announced.
                        for name in &removed {
                            if catalog.contains_key(name) && !added.iter().any(|a| &a.0 == name) {
                                self.events.push((room.clone(), format!("Removed emote: {name}")));
                            }
                        }
                        for (name, _) in &added {
                            if !removed.contains(name) {
                                self.events.push((room.clone(), format!("Added emote: {name}")));
                            }
                        }
                        for name in removed {
                            if catalog.get(&name).is_some_and(|u| u.contains("cdn.7tv.app")) {
                                catalog.remove(&name);
                            }
                        }
                        catalog.extend(added);
                        self.generation += 1;
                        self.rebuild_names();
                    }
                }
                Reply::Image(url, result) => self.finish(ctx, url, result),
            }
        }
    }

    /// Frees textures that have not been on screen for a while.
    fn drop_idle(&mut self) {
        if self.swept.elapsed() < Duration::from_secs(5) {
            return;
        }
        self.swept = Instant::now();
        let before = self.used;
        let used = &mut self.used;
        self.cache.retain(|_, e| {
            let keep = e.seen.elapsed() < Duration::from_secs(30);
            if !keep {
                *used -= e.bytes;
            }
            keep
        });
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        if self.used < before {
            // Return free heap pages to the system.
            unsafe {
                libc::malloc_trim(0);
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
            // A rejected HD version would be rejected again: do not retry soon.
            let wait = if url.ends_with("#hd") { 86_400 } else { 0 };
            self.failed.insert(url, Instant::now() + Duration::from_secs(wait));
            return;
        };
        let (w, h) = decoded[0].0.dimensions();
        let aspect = (w as f32 / h.max(1) as f32).clamp(0.25, 10.0);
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
        // The reservation is an estimate: make room for the real size.
        if !self.make_room(bytes) {
            self.failed.insert(url, Instant::now() - Duration::from_secs(3));
            return;
        }
        self.used += bytes;
        self.cache.insert(url, Entry { frames, total, bytes, last_used: self.frame, seen: Instant::now(), in_chat: false });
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
        // Large emotes use a sharper image; the small one shows meanwhile.
        if let Some(hd) = hd_url(url, area.height() * ui.ctx().pixels_per_point()) {
            if self.draw(ui, &hd, area) {
                if let Some(entry) = self.cache.get_mut(&hd) {
                    entry.in_chat = true;
                }
                return;
            }
            self.request(&hd);
        }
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
        entry.seen = Instant::now();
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
            .is_some_and(|t| t.elapsed() < Duration::from_secs(5));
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

pub fn hd_url(url: &str, pixels: f32) -> Option<Arc<str>> {
    if pixels <= 36.0 {
        return None;
    }
    let big = pixels > 72.0;
    let (path, tags) = url.split_at(url.find('#').unwrap_or(url.len()));
    let path = if path.contains("cdn.7tv.app") {
        path.replace("/1x.", if big { "/4x." } else { "/2x." })
    } else if path.contains("cdn.betterttv.net") {
        path.replace("/1x.", if big { "/3x." } else { "/2x." })
    } else if path.contains("static-cdn.jtvnw.net/emoticons") {
        path.replace("/dark/1.0", if big { "/dark/3.0" } else { "/dark/2.0" })
    } else if path.contains("frankerfacez.com/emote") {
        let size = if big { "4" } else { "2" };
        match (path.strip_suffix("/1"), path.strip_suffix("/1.webp")) {
            (Some(base), _) => format!("{base}/{size}"),
            (_, Some(base)) => format!("{base}/{size}.webp"),
            _ => return None,
        }
    } else {
        return None;
    };
    Some(format!("{path}{tags}#hd").into())
}

/// The emote's web page, or the image itself for Twitch, which has none.
fn page_url(url: &str) -> (bool, String) {
    let path = url.split('#').next().unwrap_or(url);
    let after = |marker: &str| path.split_once(marker).and_then(|(_, rest)| rest.split('/').next());
    if let Some(id) = after("cdn.7tv.app/emote/") {
        (true, format!("https://7tv.app/emotes/{id}"))
    } else if let Some(id) = after("cdn.betterttv.net/emote/") {
        (true, format!("https://betterttv.com/emotes/{id}"))
    } else if let Some(id) = after("cdn.frankerfacez.com/emote/") {
        (true, format!("https://www.frankerfacez.com/emoticon/{id}"))
    } else {
        (false, path.to_owned())
    }
}

/// Context menu entries shared by the chat and the picker.
pub fn link_menu(ui: &mut egui::Ui, url: &str) {
    let (has_page, link) = page_url(url);
    if ui.button("Copy emote link").clicked() {
        ui.ctx().copy_text(link.clone());
        ui.close();
    }
    if has_page && ui.button("Open emote page").clicked() {
        if let Err(e) = std::process::Command::new("xdg-open").arg(&link).spawn() {
            eprintln!("could not open the browser: {e}");
        }
        ui.close();
    }
}

pub fn placeholder(ui: &egui::Ui, area: Rect) {
    ui.painter().rect_filled(area.shrink(4.0), 3.0, ui.visuals().faint_bg_color);
}
