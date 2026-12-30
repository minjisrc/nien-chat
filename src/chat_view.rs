//! Virtualized chat with variable-height rows.

use std::sync::Arc;

use eframe::egui::text::CCursor;

use eframe::egui::{self, text::LayoutJob, Color32, FontId, Galley, TextFormat};

use crate::emotes::Emotes;
use crate::irc::ChatMessage;
use crate::scrollback::Scrollback;
use crate::settings::Settings;

const GAP: f32 = 4.0;
const OVERSCAN: f32 = 100.0;

#[derive(Default)]
pub struct ViewState {
    /// (width, pixels per point) used to measure the heights.
    measured_with: (f32, f32, u64, f32),
    scrolled_up: bool,
    /// Own text selection, so it works with emotes and off-screen messages.
    selection: Option<(Point, Point)>,
    dragging: bool,
    /// Ctrl+F filter; `None` while closed.
    filter: Option<String>,
    /// What was right-clicked: (message, emote url and name).
    menu: Option<(u64, Option<(Arc<str>, Box<str>)>)>,
    /// Id of a message to delete.
    pub delete: Option<Box<str>>,
    /// Login of the clicked user name.
    pub card: Option<Box<str>>,
    pub jump: bool,
    end: f32,
    /// Pixels to scroll down on the next frame.
    pub scroll_by: f32,
    /// Right-clicked message: (id, preview).
    pub reply: Option<(Box<str>, Box<str>)>,
}


const GIF: f32 = 100.0;

/// Only image hosts built for sharing, so a link cannot point anywhere.
fn gif_link(word: &str) -> Option<Arc<str>> {
    let (host, path) = word.strip_prefix("https://")?.split_once('/')?;
    let trusted = host == "i.imgur.com"
        || host.ends_with(".giphy.com") && host != "www.giphy.com"
        || matches!(host, "media.tenor.com" | "media1.tenor.com" | "c.tenor.com");
    let file = path.split(['?', '#']).next()?;
    let image = file.ends_with(".gif") || file.ends_with(".webp");
    (trusted && image).then(|| format!("{word}#gif").into())
}

/// (message, item within it, character within the item)
type Point = (u64, usize, usize);

/// What an item contributes to copied text.
fn source(item: &Item) -> &str {
    match item {
        Item::Text(galley) => galley.text(),
        Item::Emote(_, _, name) => name,
        Item::Gif(url, _) => url.trim_end_matches("#gif"),
        Item::Badge(_) => "",
    }
}

/// Selectable length: images count as a single character.
fn length(item: &Item) -> usize {
    match item {
        Item::Text(galley) => galley.text().chars().count(),
        Item::Badge(_) => 0,
        _ => 1,
    }
}

fn size(item: &Item, style: &Settings) -> egui::Vec2 {
    match item {
        Item::Text(galley) => galley.size(),
        Item::Emote(_, w, _) => egui::vec2(*w, style.emote),
        Item::Gif(_, w) => egui::vec2(*w, GIF),
        Item::Badge(_) => egui::Vec2::splat(style.font + 4.0),
    }
}

/// The selection point nearest to `p` within one message.
fn hit(items: &[(egui::Pos2, Item)], origin: egui::Pos2, p: egui::Pos2, seq: u64, style: &Settings) -> Point {
    let mut found = (seq, 0, 0);
    for (n, (offset, item)) in items.iter().enumerate() {
        let pos = origin + offset.to_vec2();
        let size = size(item, style);
        let top = pos.y - ((style.emote - size.y) / 2.0).max(0.0);
        let bottom = top + size.y.max(style.emote);
        if bottom <= p.y || (top <= p.y && pos.x <= p.x) {
            let c = match item {
                _ if bottom <= p.y => length(item),
                Item::Text(galley) => galley.cursor_from_pos(p - pos).index.0,
                _ => usize::from(p.x > pos.x + size.x / 2.0) * length(item),
            };
            found = (seq, n, c);
        }
    }
    found
}

/// The characters of item `n` of message `seq` inside the selection.
fn selected(selection: Option<(Point, Point)>, seq: u64, n: usize, len: usize) -> Option<(usize, usize)> {
    let (a, b) = selection?;
    let (low, high) = (a.min(b), a.max(b));
    if (seq, n) < (low.0, low.1) || (seq, n) > (high.0, high.1) {
        return None;
    }
    let start = if (seq, n) == (low.0, low.1) { low.2.min(len) } else { 0 };
    let end = if (seq, n) == (high.0, high.1) { high.2.min(len) } else { len };
    (end > start).then_some((start, end))
}

enum Item {
    Text(Arc<Galley>),
    Emote(Arc<str>, f32, Box<str>),
    Badge(Arc<str>),
    Gif(Arc<str>, f32),
}

/// Custom layout: egui cannot place images inside a LayoutJob.
/// It never requests images; that only happens when painting.
fn layout(ui: &egui::Ui, msg: &ChatMessage, width: f32, emotes: &Emotes, style: &Settings) -> (Vec<(egui::Pos2, Item)>, f32) {
    let font = FontId::proportional(style.font);
    let [r, g, b] = msg.color.unwrap_or([145, 120, 220]);
    let mut name_color = Color32::from_rgb(r, g, b);
    let luma = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
    if ui.visuals().dark_mode && luma < 90.0 {
        name_color = name_color.lerp_to_gamma(Color32::WHITE, 0.4);
    } else if !ui.visuals().dark_mode && luma > 160.0 {
        name_color = name_color.lerp_to_gamma(Color32::BLACK, 0.4);
    }
    // Only colors change for deleted messages, so heights stay the same.
    let mut body_color = ui.visuals().text_color();
    if msg.deleted {
        name_color = ui.visuals().weak_text_color();
        body_color = name_color;
    }
    let text = |s: &str, color| {
        let mut job = LayoutJob::default();
        job.wrap.max_width = width;
        job.append(s, 0.0, TextFormat::simple(font.clone(), color));
        ui.painter().layout_job(job)
    };

    let mut items = Vec::new();
    let (mut x, mut y, mut row) = (0.0_f32, 0.0_f32, style.emote);
    // Position for the next item when it is drawn over an earlier one.
    let over = std::cell::Cell::new(None::<egui::Pos2>);
    let mut place = |item: Item, size: egui::Vec2| {
        if let Some(pos) = over.take() {
            items.push((pos, item));
            return pos;
        }
        if x > 0.0 && x + size.x > width {
            (x, y, row) = (0.0, y + row, style.emote);
        }
        let pos = egui::pos2(x, y + ((style.emote - size.y) / 2.0).max(0.0));
        items.push((pos, item));
        x += size.x + GAP;
        row = row.max(size.y);
        pos
    };

    if let Some(reply) = &msg.reply {
        let mut job = LayoutJob::default();
        job.wrap.max_width = width;
        let format = TextFormat::simple(FontId::proportional(style.font - 2.0), ui.visuals().weak_text_color());
        job.append(&format!("↪ {reply}"), 0.0, format);
        let galley = ui.painter().layout_job(job);
        // Taking the full width forces the message onto the next row.
        let size = egui::vec2(width, galley.size().y);
        place(Item::Text(galley), size);
    }
    if style.timestamps && msg.time > 0 {
        let galley = text(&crate::irc::clock(msg.time, style.clock12), ui.visuals().weak_text_color());
        let size = galley.size();
        place(Item::Text(galley), size);
    }
    for badge in msg.badges.split(',').filter(|_| style.badges) {
        if let Some(url) = emotes.badge_url(badge) {
            place(Item::Badge(url), egui::Vec2::splat(style.font + 4.0));
        }
    }
    if !msg.name.is_empty() {
        let name = text(&format!("{}:", msg.name), name_color);
        let size = name.size();
        place(Item::Text(name), size);
    }
    // Zero-width emotes are drawn over the previous one, on top of everything.
    let mut base: Option<(egui::Pos2, f32)> = None;
    // Each GIF placeholder becomes a marker word.
    let mut body = msg.text.to_string();
    if style.gifs && !msg.deleted {
        for (n, (alt, _)) in msg.gifs.iter().enumerate() {
            body = body.replacen(&**alt, &format!(" \u{2}{n} "), 1);
        }
    }
    for word in body.split_whitespace() {
        if let Some((_, url)) = word.strip_prefix('\u{2}').and_then(|n| msg.gifs.get(n.parse::<usize>().ok()?)) {
            let url: Arc<str> = url.as_ref().into();
            let w = emotes.width(&url, GIF).min(width);
            place(Item::Gif(url, w), egui::vec2(w, GIF));
            base = None;
            continue;
        }
        if let Some(url) = gif_link(word).filter(|_| style.gifs && !msg.deleted) {
            let w = emotes.width(&url, GIF).min(width);
            place(Item::Gif(url, w), egui::vec2(w, GIF));
            base = None;
            continue;
        }
        if let Some((url, amount)) = msg.bits.then(|| emotes.cheer(word)).flatten() {
            let w = emotes.width(&url, style.emote);
            place(Item::Emote(url, w, word.trim_end_matches(|c: char| c.is_ascii_digit()).into()), egui::vec2(w, style.emote));
            let galley = text(&amount.to_string(), body_color);
            let size = galley.size();
            place(Item::Text(galley), size);
            base = None;
            continue;
        }
        if let Some(url) = emotes.url_for(word, msg) {
            let w = emotes.width(&url, style.emote);
            match base {
                Some((pos, under)) if url.contains("#zw") => {
                    let shift = egui::vec2((under - w) / 2.0, 0.0);
                    over.set(Some(pos + shift));
                    place(Item::Emote(url, w, word.into()), egui::vec2(w, style.emote));
                }
                _ => base = Some((place(Item::Emote(url, w, word.into()), egui::vec2(w, style.emote)), w)),
            }
        } else {
            let galley = text(word, body_color);
            let size = galley.size();
            place(Item::Text(galley), size);
            base = None;
        }
    }
    (items, y + row)
}

/// Whether a message passes the filter (`query` is lowercase).
fn matches(msg: &ChatMessage, query: &str) -> bool {
    query.is_empty() || msg.text.to_lowercase().contains(query) || msg.name.to_lowercase().contains(query)
}

/// Draws the Ctrl+F bar when open and returns the active query.
fn filter_bar(ui: &mut egui::Ui, scrollback: &Scrollback, view: &mut ViewState) -> String {
    let id = ui.id().with("filter");
    if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
        view.filter.get_or_insert_with(String::new);
        ui.memory_mut(|m| m.request_focus(id));
    }
    let Some(filter) = &mut view.filter else { return String::new() };
    let mut close = false;
    ui.horizontal(|ui| {
        let input = egui::TextEdit::singleline(filter).id(id).hint_text("Filter by word or user");
        let response = ui.add(input);
        close = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape));
        let query = filter.to_lowercase();
        if !query.is_empty() {
            let count = scrollback.lines.iter().filter(|l| matches(&l.msg, &query)).count();
            ui.weak(format!("{count} messages"));
        }
        close |= ui.button("✖").clicked();
    });
    let query = filter.to_lowercase();
    if close {
        view.filter = None;
        return String::new();
    }
    query
}

pub fn show(ui: &mut egui::Ui, scrollback: &mut Scrollback, view: &mut ViewState, emotes: &mut Emotes, removed: f32, style: &Settings) {
    let query = filter_bar(ui, scrollback, view);
    let mut area = egui::ScrollArea::vertical().auto_shrink(false).stick_to_bottom(true);
    if std::mem::take(&mut view.jump) {
        area = area.vertical_scroll_offset(view.end);
    }
    let output = area.show_viewport(ui, |ui, viewport| {
            // Keeps the reading position when the ring buffer drops from the top.
            if view.scrolled_up && removed > 0.0 {
                ui.scroll_with_delta_animation(
                    egui::vec2(0.0, removed),
                    egui::style::ScrollAnimation::none(),
                );
            }

            let by = std::mem::take(&mut view.scroll_by);
            if by != 0.0 {
                ui.scroll_with_delta_animation(egui::vec2(0.0, -by), egui::style::ScrollAnimation::none());
            }
            let width = ui.available_width();
            let key = (width, ui.ctx().pixels_per_point(), emotes.generation,
                ui.painter().layout_no_wrap("Wm0".into(), FontId::proportional(style.font), Color32::WHITE).size().x);
            if view.measured_with != key {
                view.measured_with = key;
                scrollback.lines.iter_mut().for_each(|l| l.height = None);
            }

            // Each message is measured only once.
            let mut total = 0.0;
            for line in scrollback.lines.iter_mut() {
                let height = *line
                    .height
                    .get_or_insert_with(|| layout(ui, &line.msg, width, emotes, style).1 + style.spacing);
                if matches(&line.msg, &query) {
                    total += height;
                }
            }

            let (rect, content) = ui.allocate_exact_size(egui::vec2(width, total), egui::Sense::click_and_drag());

            // Only lay out and paint what is visible, plus a margin.
            let mut y = 0.0;
            for line in scrollback.lines.iter().filter(|l| matches(&l.msg, &query)) {
                let height = line.height.unwrap_or(0.0);
                if y > viewport.max.y + OVERSCAN {
                    break;
                }
                if y + height >= viewport.min.y - OVERSCAN {
                    let origin = rect.min + egui::vec2(0.0, y);
                    if line.msg.mention {
                        let row = egui::Rect::from_min_size(origin, egui::vec2(width, height - style.spacing));
                        let tint = Color32::from_rgba_unmultiplied(230, 60, 60, 55);
                        ui.painter().rect_filled(row, 3.0, tint);
                    }
                    let row = egui::Rect::from_min_size(origin, egui::vec2(width, height - style.spacing));
                    if ui.rect_contains_pointer(row) && ui.input(|i| i.pointer.secondary_clicked()) {
                        view.menu = Some((line.seq, None));
                    }
                    if line.msg.system {
                        let tint = Color32::from_rgba_unmultiplied(145, 70, 255, 35);
                        ui.painter().rect_filled(row, 3.0, tint);
                    }
                    let items = layout(ui, &line.msg, width, emotes, style).0;
                    // While dragging outside the chat, keep to its visible edge.
                    let clip = ui.clip_rect();
                    let pointer = ui.input(|i| i.pointer.interact_pos()).map(|p| {
                        egui::pos2(p.x, p.y.clamp(clip.top() + 1.0, clip.bottom() - 1.0))
                    });
                    if let Some(p) = pointer.filter(|p| row.contains(*p)) {
                        let (pressed, shift) = ui.input(|i| (i.pointer.primary_pressed(), i.modifiers.shift));
                        if pressed && ui.rect_contains_pointer(row) {
                            let point = hit(&items, origin, p, line.seq, style);
                            view.selection = match view.selection {
                                Some((start, _)) if shift => Some((start, point)),
                                _ => Some((point, point)),
                            };
                            view.dragging = true;
                        } else if view.dragging {
                            if let Some(selection) = &mut view.selection {
                                selection.1 = hit(&items, origin, p, line.seq, style);
                            }
                        }
                    }
                    for (n, (offset, item)) in items.into_iter().enumerate() {
                        let pos = origin + offset.to_vec2();
                        let mut tint = None;
                        if let Some((start, end)) = selected(view.selection, line.seq, n, length(&item)) {
                            let fill = ui.visuals().selection.bg_fill;
                            if let Item::Text(galley) = &item {
                                let from = galley.pos_from_cursor(CCursor::default() + start);
                                let to = galley.pos_from_cursor(CCursor::default() + end);
                                let width = galley.size().x;
                                // A wrapped word needs up to three rectangles.
                                let parts = if from.top() == to.top() {
                                    vec![(from.left(), from.top(), to.left(), from.bottom())]
                                } else {
                                    vec![
                                        (from.left(), from.top(), width, from.bottom()),
                                        (0.0, from.bottom(), width, to.top()),
                                        (0.0, to.top(), to.left(), to.bottom()),
                                    ]
                                };
                                for (x0, y0, x1, y1) in parts {
                                    let area = egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1));
                                    ui.painter().rect_filled(area.translate(pos.to_vec2()), 0.0, fill);
                                }
                            } else {
                                // Translucent, so an emote under a zero-width one stays visible.
                                tint = Some(egui::Rect::from_min_size(pos, size(&item, style)));
                            }
                        }
                        match item {
                            Item::Text(g) => {
                                let is_name = g.text().strip_suffix(':') == Some(&*line.msg.name);
                                if is_name && !line.msg.login.is_empty() && ui.rect_contains_pointer(egui::Rect::from_min_size(pos, g.size())) {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    if ui.input(|i| i.pointer.primary_clicked()) {
                                        view.card = Some(line.msg.login.clone());
                                    }
                                }
                                ui.painter().galley(pos, g, ui.visuals().text_color());
                            }
                            Item::Gif(url, w) => {
                                let area = egui::Rect::from_min_size(pos, egui::vec2(w, GIF));
                                if ui.is_rect_visible(area) {
                                    emotes.paint(ui, &url, area);
                                }
                            }
                            Item::Badge(url) => {
                                let area = egui::Rect::from_min_size(pos, egui::Vec2::splat(style.font + 4.0));
                                if ui.is_rect_visible(area) {
                                    emotes.paint(ui, &url, area);
                                    let id = ui.id().with(("badge", line.seq, n));
                                    ui.interact(area, id, egui::Sense::hover()).on_hover_ui(|ui| {
                                        ui.strong(url.split("#t=").nth(1).unwrap_or("Badge"));
                                        let set = url.split("#s=").nth(1).and_then(|s| s.split('#').next()).unwrap_or("");
                                        let months = line.msg.badge_info.split(',').find_map(|b| b.split_once('/').filter(|b| b.0 == set));
                                        if let Some((_, months)) = months.filter(|_| set == "subscriber" || set == "founder") {
                                            ui.label(format!("Subscribed for {months} months"));
                                        }
                                    });
                                }
                            }
                            Item::Emote(url, w, name) => {
                                let area = egui::Rect::from_min_size(pos, egui::vec2(w, style.emote));
                                // The overscan margin does not download images.
                                if ui.is_rect_visible(area) {
                                    emotes.paint(ui, &url, area);
                                    if ui.rect_contains_pointer(area) && ui.input(|i| i.pointer.secondary_clicked()) {
                                        view.menu = Some((line.seq, Some((url.clone(), name.clone()))));
                                    }
                                    let spot = (offset.x as i32, (y + offset.y) as i32);
                                    let id = ui.id().with(("emote", &line.msg.id, spot));
                                    ui.interact(area, id, egui::Sense::hover()).on_hover_ui(|ui| {
                                        let size = egui::vec2(w * 2.0, style.emote * 2.0);
                                        let (big, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                                        emotes.paint(ui, &url, big);
                                        ui.strong(&*name);
                                        let platform = match () {
                                            _ if url.contains("cdn.7tv.app") => "7TV",
                                            _ if url.contains("cdn.betterttv.net") => "BetterTTV",
                                            _ if url.contains("frankerfacez.com") => "FrankerFaceZ",
                                            _ => "Twitch",
                                        };
                                        ui.label(platform);
                                        if let Some(author) = url.split("#by=").nth(1) {
                                            ui.label(format!("By {author}"));
                                        }
                                        if let Some([width, height]) = emotes.size(&url) {
                                            ui.weak(format!("{width}×{height} px"));
                                        }
                                    });
                                    if line.msg.deleted {
                                        let fade = ui.visuals().panel_fill.gamma_multiply(0.7);
                                        ui.painter().rect_filled(area, 0.0, fade);
                                    }
                                }
                            }
                        }
                        if let Some(area) = tint {
                            let fill = ui.visuals().selection.bg_fill.gamma_multiply(0.55);
                            ui.painter().rect_filled(area, 0.0, fill);
                        }
                    }
                    if ui.rect_contains_pointer(row) {
                        let size = egui::vec2(24.0, 20.0);
                        let corner = row.right_top() - egui::vec2(size.x + 14.0, 0.0);
                        let reply = egui::Rect::from_min_size(corner, size);
                        if !line.msg.id.is_empty()
                            && ui.put(reply, egui::Button::new("↩")).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Reply").clicked()
                        {
                            let preview = crate::irc::preview(&line.msg.name, &line.msg.text);
                            view.reply = Some((line.msg.id.clone(), preview));
                        }
                    }
                }
                y += height;
            }

            content.context_menu(|ui| {
                let Some((seq, emote)) = view.menu.clone() else { return };
                let Some(line) = scrollback.lines.iter().find(|l| l.seq == seq) else { return };
                let msg = &line.msg;
                if let Some((url, name)) = emote {
                    ui.menu_button(format!("Open {name}"), |ui| {
                        for (label, pixels) in [("x1", 0.0), ("x2", 50.0), ("x4", 100.0)] {
                            if ui.button(label).clicked() {
                                let sized = crate::emotes::hd_url(&url, pixels).unwrap_or_else(|| url.clone());
                                let address = sized.split('#').next().unwrap_or("");
                                if let Err(e) = std::process::Command::new("xdg-open").arg(address).spawn() {
                                    eprintln!("could not open the browser: {e}");
                                }
                                ui.close();
                            }
                        }
                    });
                    crate::emotes::link_menu(ui, &url);
                    ui.separator();
                }
                if ui.button("Copy message").clicked() {
                    ui.ctx().copy_text(msg.text.to_string());
                    ui.close();
                }
                if ui.button("Copy full message").clicked() {
                    ui.ctx().copy_text(format!("[{}] {}: {}", crate::irc::clock(msg.time, style.clock12), msg.name, msg.text));
                    ui.close();
                }
                if !msg.id.is_empty() {
                    if ui.button("Reply").clicked() {
                        view.reply = Some((msg.id.clone(), crate::irc::preview(&msg.name, &msg.text)));
                        ui.close();
                    }
                    ui.menu_button("Moderation", |ui| {
                        if ui.button("Delete message").clicked() {
                            view.delete = Some(msg.id.clone());
                            ui.close();
                        }
                    });
                }
            });
            if view.dragging {
                let clip = ui.clip_rect();
                if let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
                    if p.y < clip.top() || p.y > clip.bottom() {
                        view.scroll_by = if p.y < clip.top() { -14.0 } else { 14.0 };
                        ui.ctx().request_repaint();
                    }
                }
            }
            // Ctrl+C arrives as a Copy event. Text fields keep their own.
            let copy = ui.input(|i| i.events.contains(&egui::Event::Copy));
            if copy && view.selection.is_some() && ui.memory(|m| m.focused().is_none()) {
                let mut out = Vec::new();
                for line in scrollback.lines.iter().filter(|l| matches(&l.msg, &query)) {
                    let mut words = Vec::new();
                    for (n, (_, item)) in layout(ui, &line.msg, width, emotes, style).0.iter().enumerate() {
                        let Some((start, end)) = selected(view.selection, line.seq, n, length(item)) else {
                            continue;
                        };
                        words.push(match item {
                            Item::Text(_) => source(item).chars().skip(start).take(end - start).collect::<String>(),
                            _ => source(item).to_owned(),
                        });
                    }
                    if !words.is_empty() {
                        out.push(words.join(" "));
                    }
                }
                if !out.is_empty() {
                    ui.ctx().copy_text(out.join("\n"));
                }
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                view.dragging = false;
            }
        });

    if view.dragging && view.selection.is_some_and(|(a, b)| a != b) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
    }

    let bottom = output.state.offset.y + output.inner_rect.height();
    view.scrolled_up = bottom < output.content_size.y - 2.0;
    view.end = (output.content_size.y - output.inner_rect.height()).max(0.0);
    if view.scrolled_up {
        let center = output.inner_rect.center_bottom() - egui::vec2(0.0, 20.0);
        let rect = egui::Rect::from_center_size(center, egui::vec2(170.0, 26.0));
        if ui.put(rect, egui::Button::new("⬇ Latest messages")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            view.jump = true;
            ui.ctx().request_repaint();
        }
    }
}
