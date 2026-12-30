//! Favorite emotes, one "name url" per line.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct Favorites {
    /// Name to image URL (empty until the emote is seen).
    pub names: BTreeMap<String, String>,
}

fn store() -> Option<PathBuf> {
    Some(crate::auth::path()?.with_file_name("favorites"))
}

fn read(path: &Path) -> std::io::Result<BTreeMap<String, String>> {
    let text = std::fs::read_to_string(path)?;
    Ok(text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let (name, url) = l.trim().split_once(' ').unwrap_or((l.trim(), ""));
            (name.to_owned(), url.to_owned())
        })
        .collect())
}

impl Default for Favorites {
    fn default() -> Self {
        Self { names: store().and_then(|p| read(&p).ok()).unwrap_or_default() }
    }
}

impl Favorites {
    pub fn export(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let lines: Vec<String> = self.names.iter().map(|(n, u)| format!("{n} {u}")).collect();
        std::fs::write(path, lines.join("\n"))
    }

    /// Adds the names in the file to the current ones; returns how many were new.
    pub fn import(&mut self, path: &Path) -> std::io::Result<usize> {
        let before = self.names.len();
        for (name, url) in read(path)? {
            let stored = self.names.entry(name).or_default();
            if stored.is_empty() {
                *stored = url;
            }
        }
        self.save();
        Ok(self.names.len() - before)
    }

    pub fn toggle(&mut self, name: &str, url: &str) {
        if self.names.remove(name).is_none() {
            self.names.insert(name.to_owned(), url.to_owned());
        }
        self.save();
    }

    /// Fills in the image of favorites saved by name only.
    pub fn learn<'a>(&mut self, seen: impl Iterator<Item = (&'a str, &'a str)>) {
        let mut changed = false;
        for (name, url) in seen {
            if let Some(stored) = self.names.get_mut(name).filter(|s| s.is_empty()) {
                *stored = url.to_owned();
                changed = true;
            }
        }
        if changed {
            self.save();
        }
    }

    fn save(&self) {
        if let Some(Err(e)) = store().map(|p| self.export(&p)) {
            eprintln!("could not save favorites: {e}");
        }
    }
}
