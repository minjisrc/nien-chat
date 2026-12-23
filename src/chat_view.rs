//! Virtualized chat with variable-height rows.

use std::sync::Arc;

use eframe::egui::{self, text::LayoutJob, Color32, FontId, Galley, TextFormat};

use crate::emotes::Emotes;
use crate::irc::ChatMessage;
use crate::scrollback::Scrollback;

const GAP: f32 = 4.0;
const OVERSCAN: f32 = 100.0;

#[derive(Default)]
pub struct ViewState {
    /// (width, pixels per point) used to measure the heights.
    measured_with: (f32, f32, u64),
    scrolled_up: bool,
    /// Right-clicked message: (id, preview).
    pub reply: Option<(Box<str>, Box<str>)>,
}

const ROW: f32 = 24.0;

enum Item {
    Text(Arc<Galley>),
    Emote(Arc<str>, f32),
    Badge(Arc<str>),
}

/// Custom layout: egui cannot place images inside a LayoutJob.
/// It never requests images; that only happens when painting.
fn layout(ui: &egui::Ui, msg: &ChatMessage, width: f32, emotes: &Emotes) -> (Vec<(egui::Pos2, Item)>, f32) {
    let font = FontId::proportional(14.0);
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
    let (mut x, mut y, mut row) = (0.0_f32, 0.0_f32, ROW);
    let mut place = |item: Item, size: egui::Vec2| {
        if x > 0.0 && x + size.x > width {
            (x, y, row) = (0.0, y + row, ROW);
        }
        items.push((egui::pos2(x, y), item));
        x += size.x + GAP;
        row = row.max(size.y);
    };

    if let Some(reply) = &msg.reply {
        let mut job = LayoutJob::default();
        job.wrap.max_width = width;
        let format = TextFormat::simple(FontId::proportional(12.0), ui.visuals().weak_text_color());
        job.append(&format!("↪ {reply}"), 0.0, format);
        let galley = ui.painter().layout_job(job);
        // Taking the full width forces the message onto the next row.
        let size = egui::vec2(width, galley.size().y);
        place(Item::Text(galley), size);
    }
    for badge in msg.badges.split(',') {
        if let Some(url) = emotes.badge_url(badge) {
            place(Item::Badge(url), egui::vec2(18.0, 18.0));
        }
    }
    let name = text(&format!("{}:", msg.name), name_color);
    let size = name.size();
    place(Item::Text(name), size);
    for word in msg.text.split_whitespace() {
        if let Some(url) = emotes.url_for(word, msg) {
            let w = emotes.width(&url, ROW);
            place(Item::Emote(url, w), egui::vec2(w, ROW));
        } else {
            let galley = text(word, body_color);
            let size = galley.size();
            place(Item::Text(galley), size);
        }
    }
    (items, y + row)
}

pub fn show(ui: &mut egui::Ui, scrollback: &mut Scrollback, view: &mut ViewState, emotes: &mut Emotes, removed: f32) {
    let output = egui::ScrollArea::vertical()
        .auto_shrink(false)
        .stick_to_bottom(true)
        .show_viewport(ui, |ui, viewport| {
            // Keeps the reading position when the ring buffer drops from the top.
            if view.scrolled_up && removed > 0.0 {
                ui.scroll_with_delta_animation(
                    egui::vec2(0.0, removed),
                    egui::style::ScrollAnimation::none(),
                );
            }

            let width = ui.available_width();
            let key = (width, ui.ctx().pixels_per_point(), emotes.generation);
            if view.measured_with != key {
                view.measured_with = key;
                scrollback.lines.iter_mut().for_each(|l| l.height = None);
            }

            // Each message is measured only once.
            let mut total = 0.0;
            for line in scrollback.lines.iter_mut() {
                let height = *line
                    .height
                    .get_or_insert_with(|| layout(ui, &line.msg, width, emotes).1 + GAP);
                total += height;
            }

            let (rect, _) = ui.allocate_exact_size(egui::vec2(width, total), egui::Sense::hover());

            // Only lay out and paint what is visible, plus a margin.
            let mut y = 0.0;
            for line in &scrollback.lines {
                let height = line.height.unwrap_or(0.0);
                if y > viewport.max.y + OVERSCAN {
                    break;
                }
                if y + height >= viewport.min.y - OVERSCAN {
                    let origin = rect.min + egui::vec2(0.0, y);
                    if line.msg.mention {
                        let row = egui::Rect::from_min_size(origin, egui::vec2(width, height - GAP));
                        let tint = Color32::from_rgba_unmultiplied(230, 60, 60, 55);
                        ui.painter().rect_filled(row, 3.0, tint);
                    }
                    if !line.msg.id.is_empty() {
                        let row = egui::Rect::from_min_size(origin, egui::vec2(width, height - GAP));
                        let id = ui.id().with(("row", &line.msg.id));
                        if ui.interact(row, id, egui::Sense::click()).secondary_clicked() {
                            let preview = crate::irc::preview(&line.msg.name, &line.msg.text);
                            view.reply = Some((line.msg.id.clone(), preview));
                        }
                    }
                    for (offset, item) in layout(ui, &line.msg, width, emotes).0 {
                        let pos = origin + offset.to_vec2();
                        match item {
                            Item::Text(g) => {
                                ui.painter().galley(pos, g, ui.visuals().text_color());
                            }
                            Item::Badge(url) => {
                                let area = egui::Rect::from_min_size(pos, egui::vec2(18.0, 18.0));
                                if ui.is_rect_visible(area) {
                                    emotes.paint(ui, &url, area);
                                }
                            }
                            Item::Emote(url, w) => {
                                let area = egui::Rect::from_min_size(pos, egui::vec2(w, ROW));
                                // The overscan margin does not download images.
                                if ui.is_rect_visible(area) {
                                    emotes.paint(ui, &url, area);
                                    if line.msg.deleted {
                                        let fade = ui.visuals().panel_fill.gamma_multiply(0.7);
                                        ui.painter().rect_filled(area, 0.0, fade);
                                    }
                                }
                            }
                        }
                    }
                }
                y += height;
            }
        });

    let bottom = output.state.offset.y + output.inner_rect.height();
    view.scrolled_up = bottom < output.content_size.y - 2.0;
}
