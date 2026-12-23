//! Virtualized picker: only visible rows request images.

use std::sync::Arc;

use eframe::egui::{self, Key, Modifiers};

use crate::emotes::{placeholder, Emotes};
use crate::media::STILL;

const CELL: f32 = 40.0;
const ICON: f32 = 32.0;

#[derive(Default)]
pub struct Picker {
    pub open: bool,
    search: String,
    pub picked: Option<String>,
    /// Focus the search box on the next frame.
    pub focus: bool,
    selected: usize,
    offset: f32,
    height: f32,
}

pub fn show(ui: &mut egui::Ui, picker: &mut Picker, emotes: &mut Emotes) {
    let id = egui::Id::new("picker-search");
    if std::mem::take(&mut picker.focus) {
        ui.memory_mut(|m| m.request_focus(id));
    }
    // Keys are taken before the text field sees them.
    let (mut dx, mut dy, mut enter, mut stay) = (0isize, 0isize, false, false);
    if ui.memory(|m| m.has_focus(id)) {
        ui.input_mut(|i| {
            let mut count = |key| i.count_and_consume_key(Modifiers::NONE, key) as isize;
            dx = count(Key::ArrowRight) - count(Key::ArrowLeft);
            dy = count(Key::ArrowDown) - count(Key::ArrowUp);
            stay = i.consume_key(Modifiers::SHIFT, Key::Enter);
            enter = stay || i.consume_key(Modifiers::NONE, Key::Enter);
        });
    }
    let input = egui::TextEdit::singleline(&mut picker.search)
        .id(id)
        .hint_text("Search emotes (arrows, Enter, Shift+Enter, Esc)");
    let response = ui.add(input);
    if response.changed() {
        picker.selected = 0;
        picker.offset = 0.0;
    }
    if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
        picker.open = false;
    }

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
    let last = found.len() - 1;
    let step = dx + dy * columns as isize;
    picker.selected = picker.selected.saturating_add_signed(step).min(last);
    if enter {
        picker.picked = Some(emotes.names[found[picker.selected]].1.clone());
        picker.focus = stay;
    }

    let mut area = egui::ScrollArea::vertical().id_salt("picker").auto_shrink(false);
    if step != 0 {
        // Keep the selected row in view.
        let top = (picker.selected / columns) as f32 * CELL;
        let lowest = top + CELL - picker.height;
        area = area.vertical_scroll_offset(picker.offset.max(lowest).min(top));
    }
    let output = area.show_rows(ui, CELL, found.len().div_ceil(columns), |ui, rows| {
        for row in rows {
            ui.horizontal(|ui| {
                let cells = found.iter().enumerate().skip(row * columns).take(columns);
                for (position, &i) in cells {
                    let (_, name, url) = emotes.names[i].clone();
                    let selected = position == picker.selected && ui.memory(|m| m.has_focus(id));
                    if cell(ui, emotes, &name, &url, selected) {
                        picker.picked = Some(name);
                    }
                }
            });
        }
    });
    picker.offset = output.state.offset.y;
    picker.height = output.inner_rect.height();
}

fn cell(ui: &mut egui::Ui, emotes: &mut Emotes, name: &str, url: &Arc<str>, selected: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(CELL), egui::Sense::click());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    if selected {
        ui.painter().rect_filled(rect, 4.0, ui.visuals().selection.bg_fill);
    }
    let still: Arc<str> = format!("{url}{STILL}").into();
    // Fit into the square without distorting wide emotes.
    let width = emotes.width(&still, ICON);
    let scale = (ICON / width).min(1.0);
    let area = egui::Rect::from_center_size(rect.center(), egui::vec2(width, ICON) * scale);

    let mut drawn = false;
    if selected || response.hovered() {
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
