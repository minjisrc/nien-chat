//! User preferences, stored as "key=value" lines.

use eframe::egui;

use crate::auth;

/// Name and [background, surface, text, accent].
const PALETTES: [(&str, [u32; 4]); 4] = [
    ("Nord", [0x2e3440, 0x3b4252, 0xd8dee9, 0x88c0d0]),
    ("Dracula", [0x282a36, 0x44475a, 0xf8f8f2, 0xbd93f9]),
    ("Gruvbox", [0x282828, 0x3c3836, 0xebdbb2, 0xfabd2f]),
    ("Catppuccin", [0x1e1e2e, 0x313244, 0xcdd6f4, 0xcba6f7]),
];

pub struct Settings {
    pub font: f32,
    /// Emote height, which is also the minimum line height.
    pub emote: f32,
    pub spacing: f32,
    pub badges: bool,
    pub theme: String,
    pub show_tabs: bool,
    pub stats: bool,
    pub events: bool,
    pub clock12: bool,
    /// Comma-separated words that highlight a message.
    pub highlights: String,
    /// Comma-separated users whose messages are hidden.
    pub ignored: String,
    /// Users whose messages never highlight.
    pub quiet: String,
    pub notes: std::collections::BTreeMap<String, String>,
    /// Image URL of the emote used on the picker button; empty for the default.
    pub icon: String,
    pub timestamps: bool,
    /// Not saved: the large Asian font is loaded only when needed.
    pub cjk: bool,
    /// Installed fonts as (family, file), listed on demand.
    fonts: Vec<(String, String)>,
    font_search: String,
    pub vim: bool,
    pub gifs: bool,
    /// Path to a .ttf or .otf file; empty for the built-in font.
    pub font_file: String,
    pub animate_picker: bool,
    /// Open channels, in tab order.
    pub channels: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { font: 14.0, emote: 28.0, spacing: 4.0, badges: true, theme: "Dark".into(), show_tabs: true, stats: false, events: true, clock12: false, highlights: String::new(), ignored: String::new(), quiet: String::new(), notes: Default::default(), icon: String::new(), timestamps: true, cjk: false, fonts: Vec::new(), font_search: String::new(), vim: false, gifs: true, font_file: String::new(), animate_picker: false, channels: Vec::new() }
    }
}

fn path() -> Option<std::path::PathBuf> {
    Some(auth::path()?.with_file_name("settings"))
}

impl Settings {
    pub fn load() -> Self {
        let mut s = Self::default();
        let text = path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
            let number = value.parse::<f32>().ok();
            match key {
                "font" => s.font = number.unwrap_or(s.font).clamp(10.0, 40.0),
                "emote" => s.emote = number.unwrap_or(s.emote).clamp(18.0, 96.0),
                "spacing" => s.spacing = number.unwrap_or(s.spacing).clamp(0.0, 16.0),
                "badges" => s.badges = value == "true",
                "theme" => s.theme = value.to_owned(),
                "animate_picker" => s.animate_picker = value == "true",
                "font_file" => s.font_file = value.to_owned(),
                "vim" => s.vim = value == "true",
                "gifs" => s.gifs = value == "true",
                "icon" => s.icon = value.to_owned(),
                "stats" => s.stats = value == "true",
                "events" => s.events = value == "true",
                "clock12" => s.clock12 = value == "true",
                "highlights" => s.highlights = value.to_owned(),
                "ignored" => s.ignored = value.to_owned(),
                "quiet" => s.quiet = value.to_owned(),
                key if key.starts_with("note:") => {
                    s.notes.insert(key[5..].to_owned(), value.to_owned());
                }
                "timestamps" => s.timestamps = value == "true",
                "channels" => s.channels = value.split(',').filter(|c| !c.is_empty()).map(str::to_owned).collect(),
                _ => {}
            }
        }
        s
    }

    pub fn save(&self) {
        let Some(path) = path() else { return };
        let text = format!(
            "font={}\nemote={}\nspacing={}\nbadges={}\ntheme={}\nshow_tabs={}\nstats={}\nevents={}\nclock12={}\nhighlights={}\nignored={}\nicon={}\ntimestamps={}\nvim={}\ngifs={}\nfont_file={}\nanimate_picker={}\nchannels={}\n",
            self.font, self.emote, self.spacing, self.badges, self.theme, self.show_tabs, self.stats, self.events, self.clock12, self.highlights, self.ignored, self.icon, self.timestamps, self.vim, self.gifs, self.font_file, self.animate_picker,
            self.channels.join(",")
        );
        let mut text = text + &format!("quiet={}\n", self.quiet);
        for (login, note) in self.notes.iter().filter(|n| !n.1.is_empty()) {
            text.push_str(&format!("note:{login}={note}\n"));
        }
        let result = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, text));
        if let Err(e) = result {
            eprintln!("could not save settings: {e}");
        }
    }

    pub fn apply_theme(&self, ctx: &egui::Context) {
        let light = self.theme == "Light";
        ctx.set_theme(if light { egui::Theme::Light } else { egui::Theme::Dark });
        let mut v = if light { egui::Visuals::light() } else { egui::Visuals::dark() };
        if let Some((_, [bg, surface, text, accent])) = PALETTES.iter().find(|p| p.0 == self.theme) {
            let rgb = |c: &u32| egui::Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, *c as u8);
            v.panel_fill = rgb(bg);
            v.window_fill = rgb(bg);
            v.extreme_bg_color = rgb(surface);
            v.faint_bg_color = rgb(surface);
            v.widgets.noninteractive.fg_stroke.color = rgb(text);
            v.widgets.inactive.fg_stroke.color = rgb(text);
            v.widgets.inactive.bg_fill = rgb(surface);
            v.widgets.inactive.weak_bg_fill = rgb(surface);
            v.selection.bg_fill = rgb(accent);
            v.selection.stroke.color = rgb(bg);
            v.hyperlink_color = rgb(accent);
        }
        ctx.set_visuals(v);
    }

    pub fn apply_font(&mut self, ctx: &egui::Context) {
        let mut fonts = egui::FontDefinitions::default();
        if !self.font_file.is_empty() {
            let data = std::fs::read(&self.font_file).unwrap_or_default();
            // egui panics on files that are not fonts, so check the header.
            let known: [&[u8]; 3] = [&[0, 1, 0, 0], b"OTTO", b"true"];
            let known = [&known[..], &[&b"ttcf"[..]]].concat();
            if known.iter().any(|magic| data.starts_with(magic)) {
                fonts.font_data.insert("custom".into(), egui::FontData::from_owned(data).into());
                for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                    fonts.families.entry(family).or_default().insert(0, "custom".into());
                }
            } else {
                eprintln!("not a usable font file: {}", self.font_file);
                self.font_file.clear();
            }
        }
        // Chinese, Japanese and Korean come from a system font, as a fallback.
        if let Some(data) = self.cjk.then(cjk_font).flatten() {
            fonts.font_data.insert("cjk".into(), data.into());
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push("cjk".into());
            }
        }
        ctx.set_fonts(fonts);
    }

    /// Ctrl + mouse wheel over the chat.
    pub fn zoom(&mut self, factor: f32) {
        self.font = (self.font * factor).clamp(10.0, 40.0);
        self.emote = (self.emote * factor).clamp(18.0, 96.0);
    }

    /// One page of settings (0 appearance, 1 chat, 2 emotes). True if something changed.
    pub fn edit(&mut self, ui: &mut egui::Ui, page: usize) -> bool {
        let mut changed = false;
        let slider = |ui: &mut egui::Ui, label: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>| -> bool {
            ui.label(label);
            let moved = ui.add(egui::Slider::new(value, range).max_decimals(0).suffix(" px")).changed();
            ui.end_row();
            moved
        };
        match page {
            0 => {
                ui.heading("Theme");
                ui.horizontal_wrapped(|ui| {
                    let names = [("Dark", [0x1b1b1b, 0, 0xdddddd, 0]), ("Light", [0xf0f0f0, 0, 0x222222, 0])];
                    for (name, [bg, _, fg, _]) in names.into_iter().chain(PALETTES) {
                        let rgb = |c: u32| egui::Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
                        let button = egui::Button::new(egui::RichText::new(name).color(rgb(fg)))
                            .fill(rgb(bg))
                            .selected(self.theme == name)
                            .stroke(egui::Stroke::new(if self.theme == name { 3.0 } else { 1.0 }, rgb(fg)))
                            .min_size(egui::vec2(110.0, 44.0));
                        if ui.add(button).clicked() {
                            self.theme = name.to_owned();
                            changed = true;
                        }
                    }
                });
                ui.add_space(12.0);
                ui.heading("Font");
                if self.fonts.is_empty() {
                    self.fonts = system_fonts();
                }
                let current = self.fonts.iter().find(|f| f.1 == self.font_file).map_or("Default", |f| f.0.as_str());
                ui.label(format!("Current: {current}"));
                ui.add(egui::TextEdit::singleline(&mut self.font_search).hint_text("Search installed fonts"));
                let mut chosen = None;
                if ui.button("Use default").clicked() {
                    chosen = Some(String::new());
                }
                let query = self.font_search.to_lowercase();
                let found: Vec<&(String, String)> =
                    self.fonts.iter().filter(|f| f.0.to_lowercase().contains(&query)).collect();
                let height = ui.spacing().interact_size.y;
                egui::ScrollArea::vertical().id_salt("fonts").max_height(170.0).show_rows(ui, height, found.len(), |ui, rows| {
                    for (family, file) in found[rows].iter().map(|f| (&f.0, &f.1)) {
                        if ui.selectable_label(*file == self.font_file, family).clicked() {
                            chosen = Some(file.clone());
                        }
                    }
                });
                if let Some(file) = chosen {
                    self.font_file = file;
                    self.apply_font(ui.ctx());
                    changed = true;
                }
            }
            1 => {
                ui.heading("Messages");
                egui::Grid::new("sizes").spacing([16.0, 10.0]).show(ui, |ui| {
                    changed |= slider(ui, "Text size", &mut self.font, 10.0..=40.0);
                    changed |= slider(ui, "Spacing", &mut self.spacing, 0.0..=16.0);
                });
                ui.add_space(8.0);
                changed |= ui.checkbox(&mut self.timestamps, "Show the time of each message").changed();
                changed |= ui.checkbox(&mut self.badges, "Show badges").changed();
                changed |= ui.checkbox(&mut self.clock12, "12-hour clock").changed();
                changed |= ui.checkbox(&mut self.events, "Show subscription and raid notices").changed();
                changed |= ui.checkbox(&mut self.stats, "Show memory usage").changed();
                ui.label("Highlight words (separated by commas)");
                changed |= ui.text_edit_singleline(&mut self.highlights).changed();
                ui.label("Ignored users (separated by commas)");
                changed |= ui.text_edit_singleline(&mut self.ignored).changed();
                changed |= ui.checkbox(&mut self.gifs, "Show GIF links (Giphy, Tenor, Imgur)").changed();
                changed |= ui.checkbox(&mut self.vim, "Vim keys").on_hover_text("Esc leaves the box: j k d u g G h l i").changed();
            }
            _ => {
                ui.heading("Emotes");
                ui.label("Shift+click an emote in the picker to use it as the button icon.");
                if ui.button("Restore default icon").clicked() {
                    self.icon.clear();
                    changed = true;
                }
                egui::Grid::new("emotes").spacing([16.0, 10.0]).show(ui, |ui| {
                    changed |= slider(ui, "Emote size", &mut self.emote, 18.0..=96.0);
                });
                changed |= ui.checkbox(&mut self.animate_picker, "Animate every emote in the picker")
                    .on_hover_text("Uses more CPU and memory").changed();
            }
        }
        changed
    }
}

fn cjk_font() -> Option<egui::FontData> {
    let output = std::process::Command::new("fc-match")
        .args(["-f", "%{file}\n%{index}", ":lang=zh-cn"])
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let (file, index) = text.split_once('\n')?;
    let mut data = egui::FontData::from_owned(std::fs::read(file).ok()?);
    data.index = index.trim().parse().unwrap_or(0);
    Some(data)
}

/// Regular faces of the installed TrueType and OpenType families.
fn system_fonts() -> Vec<(String, String)> {
    let output = std::process::Command::new("fc-list")
        .args(["-f", "%{family[0]}\t%{style[0]}\t%{file}\n"])
        .output();
    let text = output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let mut fonts: Vec<(String, String)> = text
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let (family, style, file) = (parts.next()?, parts.next()?, parts.next()?);
            let usable = matches!(style, "Regular" | "Book") && (file.ends_with(".ttf") || file.ends_with(".otf"));
            usable.then(|| (family.to_owned(), file.to_owned()))
        })
        .collect();
    fonts.sort();
    fonts.dedup_by(|a, b| a.0 == b.0);
    fonts
}
