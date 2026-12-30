//! Reads the open channels from Chatterino's window layout.

use serde_json::Value;

pub fn chatterino() -> Option<Vec<String>> {
    let home = std::env::var("HOME").ok()?;
    let text = [
        ".local/share/chatterino/Settings/window-layout.json",
        ".local/share/Chatterino/Settings/window-layout.json",
        ".var/app/com.chatterino.chatterino/data/chatterino/Settings/window-layout.json",
    ]
    .iter()
    .find_map(|p| std::fs::read_to_string(format!("{home}/{p}")).ok())?;
    let mut found = Vec::new();
    walk(&serde_json::from_str(&text).ok()?, &mut found);
    Some(found)
}

/// Splits can be nested, so every object is visited.
fn walk(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Array(items) => items.iter().for_each(|v| walk(v, found)),
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("twitch") {
                if let Some(name) = map.get("name").and_then(Value::as_str) {
                    let name = name.to_ascii_lowercase();
                    if !found.contains(&name) {
                        found.push(name);
                    }
                }
            }
            map.values().for_each(|v| walk(v, found));
        }
        _ => {}
    }
}
