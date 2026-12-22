//! Virtualized picker: only visible rows request images.

use std::sync::Arc;

use eframe::egui;

use crate::emotes::{placeholder, Emotes};
use crate::media::STILL;

const CELL: f32 = 40.0;
const ICON: f32 = 32.0;

#[derive(Default)]
pub struct Picker {
    pub open: bool,
    search: String,
    pub picked: Option<String>,
}

pub fn show(ui: &mut egui::Ui, picker: &mut Picker, emotes: &mut Emotes) {
    ui.add(egui::TextEdit::singleline(&mut picker.search).hint_text("Search emotes"));
    let query = picker.search.to_lowercase();
    let found: Vec<usize> = (0..emotes.names.len())
        .filter(|&i| emotes.names[i].0.contains(&query))
        .collect();
    if found.is_empty() {
        ui.label("No emotes to show.");
        return;
    }

    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
    let columns = ((ui.available_width() / CELL) as usize).max(1);
    egui::ScrollArea::vertical()
        .id_salt("selector")
        .auto_shrink(false)
        .show_rows(ui, CELL, found.len().div_ceil(columns), |ui, rows| {
            for row in rows {
                ui.horizontal(|ui| {
                    for &i in found.iter().skip(row * columns).take(columns) {
                        let (_, name, url) = emotes.names[i].clone();
                        if cell(ui, emotes, &name, &url) {
                            picker.picked = Some(name);
                        }
                    }
                });
            }
        });
}

fn cell(ui: &mut egui::Ui, emotes: &mut Emotes, name: &str, url: &Arc<str>) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(CELL), egui::Sense::click());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let still: Arc<str> = format!("{url}{STILL}").into();
    // Fit into the square without distorting wide emotes.
    let width = emotes.width(&still, ICON);
    let scale = (ICON / width).min(1.0);
    let area = egui::Rect::from_center_size(rect.center(), egui::vec2(width, ICON) * scale);

    let mut drawn = false;
    if response.hovered() {
        drawn = emotes.draw(ui, url, area);
        if !drawn {
            emotes.request(url);
        }
    }
    if !drawn && !emotes.draw(ui, &still, area) {
        placeholder(ui, area);
        emotes.request(&still);
    }

    let clicked = response.clicked();
    response.on_hover_text(format!("{name} (click to insert)"));
    clicked
}
