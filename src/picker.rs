//! Virtualized picker: only visible rows request images.

use std::sync::Arc;

use eframe::egui::{self, Key, Modifiers};

use crate::emotes::{placeholder, Emotes};
use crate::favorites::Favorites;
use crate::media::STILL;

const CELL: f32 = 40.0;
const ICON: f32 = 32.0;

/// Sort order and title of the section an image URL belongs to.
fn section_of(url: &str) -> (u8, String) {
    if url.contains("static-cdn.jtvnw.net") {
        match url.split("#sub=").nth(1) {
            Some(owner) => (1, format!("Twitch: {}", owner.split('#').next().unwrap_or(owner))),
            None => (2, "Twitch global".into()),
        }
    } else if url.contains("cdn.7tv.app") {
        (3, "7TV".into())
    } else if url.contains("cdn.betterttv.net") {
        (4, "BetterTTV".into())
    } else {
        (5, "FrankerFaceZ".into())
    }
}

enum Row {
    Header(String),
    /// (first position, length)
    Cells(usize, usize),
}

#[derive(Default)]
pub struct Picker {
    pub open: bool,
    search: String,
    pub picked: Option<String>,
    pub new_icon: Option<String>,
    pub favorites: Favorites,
    /// Showing the favorites tab.
    only_favorites: bool,
    /// Animate every visible emote, not only the hovered one.
    pub animate: bool,
    path: String,
    note: String,
    /// Focus the search box on the next frame.
    pub focus: bool,
    selected: usize,
    offset: f32,
    height: f32,
}

impl Picker {
    pub fn select_tab(&mut self, favorites: bool) {
        self.only_favorites = favorites;
        self.selected = 0;
        self.offset = 0.0;
    }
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
    ui.horizontal(|ui| {
        let count = picker.favorites.names.len();
        let all = ui.selectable_value(&mut picker.only_favorites, false, "All emotes");
        let favorites = ui.selectable_value(&mut picker.only_favorites, true, format!("★ Favorites ({count})"));
        if all.clicked() || favorites.clicked() {
            picker.selected = 0;
            picker.offset = 0.0;
        }
    });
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
    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
    let columns = ((ui.available_width() / CELL) as usize).max(1);

    // `found` is grouped by provider; each row is a header or a slice of it.
    let mut found: Vec<usize> = Vec::new();
    let mut rows: Vec<Row> = Vec::new();
    if picker.favorites.names.values().any(String::is_empty) {
        picker.favorites.learn(emotes.names.iter().map(|e| (e.1.as_str(), &*e.2)));
    }
    // Favorites from other channels, numbered after the ones in the catalog.
    let mut extra: Vec<Entry> = Vec::new();
    let mut sections: std::collections::BTreeMap<(u8, String), Vec<usize>> = Default::default();
    for (i, (lower, name, url)) in emotes.names.iter().enumerate() {
        let wanted = !picker.only_favorites || picker.favorites.names.contains_key(name);
        if wanted && lower.contains(&query) {
            sections.entry(section_of(url)).or_default().push(i);
        }
    }
    if picker.only_favorites {
        for (name, url) in &picker.favorites.names {
            let lower = name.to_lowercase();
            if url.is_empty() || !lower.contains(&query) || emotes.names.iter().any(|e| &e.1 == name) {
                continue;
            }
            let other = sections.entry((9, "Not in this channel".into())).or_default();
            other.push(emotes.names.len() + extra.len());
            extra.push((lower, name.clone(), url.as_str().into()));
        }
    }
    for ((_, title), members) in sections {
        let start = found.len();
        found.extend(members);
        rows.push(Row::Header(format!("{title} ({})", found.len() - start)));
        // Wide emotes take several cells, so rows hold a variable number.
        let (mut first, mut used) = (start, 0);
        for position in start..found.len() {
            let span = span(emotes, &entry(emotes, &extra, found[position]).2).min(columns);
            if used + span > columns {
                rows.push(Row::Cells(first, position - first));
                (first, used) = (position, 0);
            }
            used += span;
        }
        rows.push(Row::Cells(first, found.len() - first));
    }
    if found.is_empty() {
        ui.label(if picker.only_favorites && query.is_empty() {
            "No favorites available here. Ctrl+click or right-click an emote to add one."
        } else {
            "No emotes to show."
        });
        return;
    }

    let before = picker.selected.min(found.len() - 1);
    let mut selected = before.saturating_add_signed(dx).min(found.len() - 1);
    // Up and down follow the visual rows, skipping headers.
    let grid: Vec<(usize, usize, usize)> = rows
        .iter()
        .enumerate()
        .filter_map(|(n, r)| match r {
            Row::Cells(first, len) => Some((n, *first, *len)),
            Row::Header(_) => None,
        })
        .collect();
    let mut line = grid.iter().rposition(|g| g.1 <= selected).unwrap_or(0);
    if dy != 0 {
        let column = selected - grid[line].1;
        line = line.saturating_add_signed(dy).min(grid.len() - 1);
        selected = grid[line].1 + column.min(grid[line].2 - 1);
    }
    picker.selected = selected;
    if enter {
        picker.picked = Some(entry(emotes, &extra, found[selected]).1.clone());
        picker.focus = stay;
    }

    let mut area = egui::ScrollArea::vertical().id_salt("picker").auto_shrink(false);
    if selected != before {
        // Keep the selected row (and the header above the first one) in view.
        let row = grid[line].0;
        let top = row.saturating_sub(1) as f32 * CELL;
        let lowest = (row + 1) as f32 * CELL - picker.height;
        area = area.vertical_scroll_offset(picker.offset.max(lowest).min(top));
    }
    let output = area.show_rows(ui, CELL, rows.len(), |ui, visible| {
        for row in &rows[visible] {
            ui.horizontal(|ui| match row {
                Row::Header(title) => {
                    ui.allocate_ui(egui::vec2(ui.available_width(), CELL), |ui| {
                        ui.set_min_height(CELL);
                        ui.strong(title);
                    });
                }
                Row::Cells(first, len) => {
                    for position in *first..first + len {
                        let (_, name, url) = entry(emotes, &extra, found[position]).clone();
                        let available = found[position] < emotes.names.len();
                        let active = position == picker.selected && ui.memory(|m| m.has_focus(id));
                        let span = span(emotes, &url).min(columns);
                        let favorite = picker.favorites.names.contains_key(&name);
                        let response = cell(ui, emotes, &name, &url, active, span, picker.animate, favorite);
                        let Some(response) = response else { continue };
                        if !available {
                            let fade = ui.visuals().panel_fill.gamma_multiply(0.6);
                            ui.painter().rect_filled(response.rect, 0.0, fade);
                            response.clone().on_hover_text("Not available in this channel");
                        }
                        let ctrl_click = response.clicked() && ui.input(|i| i.modifiers.command);
                        response.context_menu(|ui| {
                            let label = if favorite { "Remove from favorites" } else { "Add to favorites" };
                            if ui.button(label).clicked() {
                                picker.favorites.toggle(&name, &url);
                                ui.close();
                            }
                            crate::emotes::link_menu(ui, &url);
                        });
                        if ctrl_click {
                            picker.favorites.toggle(&name, &url);
                        } else if response.clicked() && ui.input(|i| i.modifiers.shift) {
                            picker.new_icon = Some(url.to_string());
                        } else if response.clicked() {
                            picker.picked = Some(name);
                        }
                    }
                }
            });
        }
    });
    picker.offset = output.state.offset.y;
    picker.height = output.inner_rect.height();
}

/// (lowercase name, name, url)
type Entry = (String, String, Arc<str>);

fn entry<'a>(emotes: &'a Emotes, extra: &'a [Entry], i: usize) -> &'a Entry {
    emotes.names.get(i).unwrap_or_else(|| &extra[i - emotes.names.len()])
}

/// Grid cells an emote needs at its real proportions.
fn span(emotes: &Emotes, url: &str) -> usize {
    // Ratios of other providers are learned once the thumbnail loads.
    let learned = emotes.width(&format!("{url}{STILL}"), ICON);
    let width = emotes.width(url, ICON).max(learned);
    ((width + CELL - ICON) / CELL).ceil().max(1.0) as usize
}

fn cell(ui: &mut egui::Ui, emotes: &mut Emotes, name: &str, url: &Arc<str>, selected: bool, span: usize, animate: bool, favorite: bool) -> Option<egui::Response> {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(CELL * span as f32, CELL), egui::Sense::click());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    if selected {
        ui.painter().rect_filled(rect, 4.0, ui.visuals().selection.bg_fill);
    }
    let still: Arc<str> = format!("{url}{STILL}").into();
    // Fit into the square without distorting wide emotes.
    let width = emotes.width(&still, ICON);
    let scale = ((rect.width() - (CELL - ICON)) / width).min(1.0);
    let area = egui::Rect::from_center_size(rect.center(), egui::vec2(width, ICON) * scale);

    let mut drawn = false;
    if animate || selected || response.hovered() {
        drawn = emotes.draw(ui, url, area);
        if !drawn {
            emotes.request(url);
        }
    }
    if !drawn && !emotes.draw(ui, &still, area) {
        placeholder(ui, area);
        emotes.request(&still);
    }

    if favorite {
        ui.painter().circle_filled(rect.right_top() + egui::vec2(-5.0, 5.0), 3.0, egui::Color32::GOLD);
    }
    let author = url.split("#by=").nth(1).and_then(|a| a.split('#').next());
    let by = author.map_or(String::new(), |a| format!("\nBy {a}"));
    Some(response.on_hover_text(format!("{name}{by}\nClick: insert · Ctrl+click: favorite · Right-click: menu")))
}

/// Export and import controls, shown inside the settings panel.
pub fn favorites_ui(ui: &mut egui::Ui, picker: &mut Picker) {
    if picker.path.is_empty() {
        let home = std::env::var("HOME").unwrap_or_default();
        picker.path = format!("{home}/twitch-chat-favorites.txt");
    }
    ui.horizontal(|ui| {
        ui.label("Favorites file");
        ui.add(egui::TextEdit::singleline(&mut picker.path).desired_width(260.0));
        let path = std::path::PathBuf::from(&picker.path);
        if ui.button("Export").clicked() {
            picker.note = match picker.favorites.export(&path) {
                Ok(()) => format!("Exported {} favorites.", picker.favorites.names.len()),
                Err(e) => format!("Export failed: {e}"),
            };
        }
        if ui.button("Import").clicked() {
            picker.note = match picker.favorites.import(&path) {
                Ok(added) => format!("Imported {added} new favorites."),
                Err(e) => format!("Import failed: {e}"),
            };
        }
    });
    if !picker.note.is_empty() {
        ui.label(&picker.note);
    }
}
