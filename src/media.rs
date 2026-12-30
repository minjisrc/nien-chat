//! Downloads and decoding off the UI thread.

use std::collections::{hash_map::DefaultHasher, HashMap};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::io::Cursor;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use eframe::egui;
use image::{codecs::gif::GifDecoder, codecs::webp::WebPDecoder, AnimationDecoder, RgbaImage};
use serde_json::Value;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

/// Maximum decoded pixel bytes per emote.
pub const MAX_DECODED: usize = 8 << 20;
const MAX_DOWNLOAD: usize = 8 << 20;

/// Key suffix to request only frame 0. HTTP does not send fragments.
pub const STILL: &str = "#still";

pub type Frames = Vec<(RgbaImage, Duration)>;

pub enum Request {
    Catalog(String),
    Image(Arc<str>),
    /// Stop watching a room.
    Forget(String),
}

pub enum Reply {
    Catalog(String, HashMap<String, Arc<str>>),
    Image(Arc<str>, Option<Frames>),
    /// Live 7TV change: (room, removed names, added emotes).
    Update(String, Vec<String>, Vec<(String, Arc<str>)>),
}

pub fn spawn(ctx: egui::Context) -> (UnboundedSender<Request>, mpsc::Receiver<Reply>) {
    let (tx, mut requests) = unbounded_channel();
    let (replies, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(2)
            .build()
            .expect("failed to create the media runtime");
        runtime.block_on(async move {
            let http = reqwest::Client::builder()
                .user_agent("twitch-chat/0.1")
                .timeout(Duration::from_secs(20))
                .build()
                .expect("failed to create the HTTP client");
            prune_cache();
            let mut rooms: HashMap<String, tokio::task::AbortHandle> = HashMap::new();
            while let Some(request) = requests.recv().await {
                let room = match &request {
                    Request::Catalog(id) | Request::Forget(id) => Some(id.clone()),
                    Request::Image(_) => None,
                };
                if let Some(old) = room.as_ref().and_then(|r| rooms.remove(r)) {
                    old.abort();
                }
                if matches!(request, Request::Forget(_)) {
                    continue;
                }
                let (http, replies, ctx) = (http.clone(), replies.clone(), ctx.clone());
                let task = tokio::spawn(async move {
                    let reply = match request {
                        Request::Catalog(id) => {
                            let (found, set) = catalog(&http, &id).await;
                            let _ = replies.send(Reply::Catalog(id.clone(), found));
                            ctx.request_repaint();
                            if let Some(set) = set {
                                watch(&set, &id, &replies, &ctx).await;
                            }
                            return;
                        }
                        Request::Forget(_) => return,
                        Request::Image(url) => {
                            let still = url.ends_with(STILL);
                            // 7TV publishes a static variant: much smaller download.
                            let mut data = None;
                            if still && url.contains("cdn.7tv.app") {
                                let small = url.replace("/1x.webp", "/1x_static.webp");
                                data = cached(&http, &small).await;
                            }
                            if data.is_none() {
                                data = cached(&http, &url).await;
                            }
                            let frames = match data {
                                Some(data) => tokio::task::spawn_blocking({
                                    // HD is only worth it if it keeps every frame.
                                    let strict = url.contains("#hd");
                                    let gif = url.contains("#gif");
                                    move || decode(data, still, strict, gif)
                                })
                                    .await
                                    .ok()
                                    .flatten(),
                                None => None,
                            };
                            Reply::Image(url, frames)
                        }
                    };
                    if replies.send(reply).is_ok() {
                        ctx.request_repaint();
                    }
                });
                if let Some(room) = room {
                    rooms.insert(room, task.abort_handle());
                }
            }
        });
    });
    (tx, rx)
}

async fn download(http: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let mut response = http.get(url).send().await.ok()?.error_for_status().ok()?;
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if data.len() + chunk.len() > MAX_DOWNLOAD {
            return None;
        }
        data.extend_from_slice(&chunk);
    }
    Some(data)
}

fn decode(data: Vec<u8>, still: bool, strict: bool, gif: bool) -> Option<Frames> {
    let (w, h) = image::ImageReader::new(Cursor::new(&data))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if w == 0 || h == 0 || (!gif && (w > 512 || h > 256)) || w > 1024 || h > 1024 {
        return None;
    }
    if !still && data.starts_with(b"GIF8") {
        return collect(GifDecoder::new(Cursor::new(&data)).ok()?.into_frames(), strict, gif);
    }
    if !still && data.starts_with(b"RIFF") {
        let decoder = WebPDecoder::new(Cursor::new(&data)).ok()?;
        if decoder.has_animation() {
            return collect(decoder.into_frames(), strict, gif);
        }
    }
    let mut still = image::load_from_memory(&data).ok()?.into_rgba8();
    if gif {
        still = shrink(still);
    }
    (still.as_raw().len() <= MAX_DECODED).then(|| vec![(still, Duration::from_millis(100))])
}

/// If the animation does not fit, keep one of every N frames and preserve duration.
fn collect(source: image::Frames<'_>, strict: bool, gif: bool) -> Option<Frames> {
    let mut kept: Frames = Vec::new();
    let (mut bytes, mut stride) = (0, 1);
    for (i, frame) in source.take(1000).enumerate() {
        let frame = frame.ok()?;
        let (num, den) = frame.delay().numer_denom_ms();
        let ms = (num / den.max(1)) as u64;
        // Same rule as browsers and Chatterino: only 10 ms or less means "unset".
        let delay = Duration::from_millis(if ms <= 10 { 100 } else { ms.max(20) });
        if i % stride != 0 {
            if let Some(last) = kept.last_mut() {
                last.1 += delay;
            }
            continue;
        }
        let mut pixels = frame.into_buffer();
        if gif {
            pixels = shrink(pixels);
        }
        bytes += pixels.as_raw().len();
        kept.push((pixels, delay));
        while bytes > MAX_DECODED && kept.len() > 1 {
            let mut half: Frames = Vec::with_capacity(kept.len() / 2 + 1);
            for (j, (img, d)) in kept.into_iter().enumerate() {
                match half.last_mut() {
                    Some(last) if j % 2 == 1 => last.1 += d,
                    _ => half.push((img, d)),
                }
            }
            kept = half;
            bytes = kept.iter().map(|f| f.0.as_raw().len()).sum();
            stride *= 2;
            if strict {
                return None;
            }
        }
    }
    (bytes <= MAX_DECODED).then_some(kept)
}

async fn json(http: &reqwest::Client, url: String) -> Value {
    match download(http, &url).await {
        Some(data) => serde_json::from_slice(&data).unwrap_or_default(),
        None => {
            eprintln!("failed to load {url}");
            Value::Null
        }
    }
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// Globals go first so that channel emotes take priority.
async fn catalog(http: &reqwest::Client, id: &str) -> (HashMap<String, Arc<str>>, Option<String>) {
    let mut out = HashMap::new();

    // First, so that third-party emotes with the same name win.
    twitch(http, id, &mut out).await;

    let global = json(http, "https://api.frankerfacez.com/v1/set/global".into()).await;
    for set in list(&global["default_sets"]) {
        ffz(&mut out, &global["sets"][set.to_string().as_str()]);
    }
    let v = json(http, "https://api.betterttv.net/3/cached/emotes/global".into()).await;
    bttv(&mut out, &v);
    let v = json(http, "https://7tv.io/v3/emote-sets/global".into()).await;
    seventv(&mut out, &v["emotes"]);

    let room = json(http, format!("https://api.frankerfacez.com/v1/room/id/{id}")).await;
    for set in room["sets"].as_object().into_iter().flat_map(|s| s.values()) {
        ffz(&mut out, set);
    }
    let v = json(http, format!("https://api.betterttv.net/3/cached/users/twitch/{id}")).await;
    bttv(&mut out, &v["channelEmotes"]);
    bttv(&mut out, &v["sharedEmotes"]);
    let v = json(http, format!("https://7tv.io/v3/users/twitch/{id}")).await;
    seventv(&mut out, &v["emote_set"]["emotes"]);
    badges(http, id, &mut out).await;
    cheermotes(http, id, &mut out).await;
    (out, v["emote_set"]["id"].as_str().map(str::to_owned))
}

fn ffz(out: &mut HashMap<String, Arc<str>>, set: &Value) {
    for e in list(&set["emoticons"]) {
        let url = match e["animated"]["1"].as_str() {
            Some(u) => format!("{u}.webp"),
            None => e["urls"]["1"].as_str().unwrap_or_default().to_owned(),
        };
        if let (Some(name), false) = (e["name"].as_str(), url.is_empty()) {
            let url = url + &by(&e["owner"]["display_name"]);
            out.insert(name.to_owned(), url.into());
        }
    }
}

fn bttv(out: &mut HashMap<String, Arc<str>>, emotes: &Value) {
    for e in list(emotes) {
        if let (Some(name), Some(id)) = (e["code"].as_str(), e["id"].as_str()) {
            let mut author = by(&e["user"]["displayName"]);
            // Some BetterTTV emotes declare their size.
            if let (Some(w), Some(h @ 1..)) = (e["width"].as_u64(), e["height"].as_u64()) {
                author = format!("#ar={:.3}{author}", w as f32 / h as f32);
            }
            let url = format!("https://cdn.betterttv.net/emote/{id}/1x.webp{author}");
            out.insert(name.to_owned(), url.into());
        }
    }
}

fn by(author: &Value) -> String {
    author.as_str().map_or(String::new(), |a| format!("#by={}", a.replace('#', "")))
}

fn seventv(out: &mut HashMap<String, Arc<str>>, emotes: &Value) {
    out.extend(list(emotes).iter().filter_map(seventv_emote));
}

fn seventv_emote(e: &Value) -> Option<(String, Arc<str>)> {
    let (name, host) = (e["name"].as_str()?, e["data"]["host"]["url"].as_str()?);
    // Zero-width is flag 1 on the set entry, or 256 on the emote itself.
    let zero = e["flags"].as_u64().unwrap_or(0) & 1 != 0
        || e["data"]["flags"].as_u64().unwrap_or(0) & 256 != 0;
    let mut tag = String::from(if zero { "#zw" } else { "" });
    if let Some(file) = list(&e["data"]["host"]["files"]).iter().find(|f| f["name"] == "1x.webp") {
        if let (Some(w), Some(h @ 1..)) = (file["width"].as_u64(), file["height"].as_u64()) {
            tag.push_str(&format!("#ar={:.3}", w as f32 / h as f32));
        }
    }
    tag.push_str(&by(&e["data"]["owner"]["display_name"]));
    Some((name.to_owned(), format!("https:{host}/1x.webp{tag}").into()))
}

/// Badges need a logged-in user. Their keys start with U+0001 so they never match words.
async fn badges(http: &reqwest::Client, id: &str, out: &mut HashMap<String, Arc<str>>) {
    let Some(account) = crate::auth::account(http).await else {
        eprintln!("badges: no logged-in account");
        return;
    };
    let Ok(client_id) = std::env::var("TWITCH_CLIENT_ID") else {
        eprintln!("badges: TWITCH_CLIENT_ID is not set");
        return;
    };
    let base = "https://api.twitch.tv/helix/chat/badges";
    // Channel badges go last so they override the global ones.
    for url in [format!("{base}/global"), format!("{base}?broadcaster_id={id}")] {
        let request = http.get(url).bearer_auth(&account.token).header("Client-Id", &client_id);
        let response = match request.send().await {
            Ok(response) => response,
            Err(e) => {
                eprintln!("badges: request failed: {e}");
                continue;
            }
        };
        let status = response.status();
        let Ok(body) = response.bytes().await else { continue };
        let reply: Value = serde_json::from_slice(&body).unwrap_or_default();
        eprintln!("badges: room {id}, HTTP {status}, {} sets", list(&reply["data"]).len());
        for set in list(&reply["data"]) {
            for version in list(&set["versions"]) {
                if let (Some(set), Some(v), Some(url)) = (
                    set["set_id"].as_str(),
                    version["id"].as_str(),
                    version["image_url_2x"].as_str(),
                ) {
                    let title = version["title"].as_str().unwrap_or(set).replace('#', "");
                    out.insert(format!("\u{1}{set}/{v}"), format!("{url}#s={set}#t={title}").into());
                }
            }
        }
    }
}

async fn helix(http: &reqwest::Client, token: &str, client_id: &str, url: &str) -> Option<Value> {
    let request = http.get(url).bearer_auth(token).header("Client-Id", client_id);
    let response = request.send().await.ok()?.error_for_status().ok()?;
    serde_json::from_slice(&response.bytes().await.ok()?).ok()
}

/// The emotes this user can send. Older logins lack the scope and get the globals only.
async fn twitch(http: &reqwest::Client, room: &str, out: &mut HashMap<String, Arc<str>>) {
    let Some(account) = crate::auth::account(http).await else { return };
    let Ok(client_id) = std::env::var("TWITCH_CLIENT_ID") else { return };
    let base = "https://api.twitch.tv/helix/chat/emotes";
    let user = format!("{base}/user?user_id={}&broadcaster_id={room}", account.user_id);
    let mut url = user.clone();
    let mut found: Vec<(String, String, String)> = Vec::new();
    // Bounded pagination.
    for _ in 0..30 {
        let reply = match helix(http, &account.token, &client_id, &url).await {
            Some(reply) => reply,
            None if url == user => {
                url = format!("{base}/global");
                match helix(http, &account.token, &client_id, &url).await {
                    Some(reply) => reply,
                    None => return,
                }
            }
            None => break,
        };
        for e in list(&reply["data"]) {
            if let (Some(name), Some(id)) = (e["name"].as_str(), e["id"].as_str()) {
                let channel = matches!(e["emote_type"].as_str(), Some("subscriptions" | "bitstier" | "follower"));
                let owner = if channel { e["owner_id"].as_str().unwrap_or("") } else { "" };
                found.push((name.to_owned(), id.to_owned(), owner.to_owned()));
            }
        }
        match reply["pagination"]["cursor"].as_str() {
            Some(cursor) if !cursor.is_empty() => url = format!("{user}&after={cursor}"),
            _ => break,
        }
    }

    // Channel names for the owners, up to 100 per request.
    let mut ids: Vec<&str> = found.iter().map(|f| f.2.as_str()).filter(|id| id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty() && *id != "0").collect();
    ids.sort_unstable();
    ids.dedup();
    let mut owners: HashMap<String, String> = HashMap::new();
    for chunk in ids.chunks(100) {
        let url = format!("https://api.twitch.tv/helix/users?id={}", chunk.join("&id="));
        let Some(reply) = helix(http, &account.token, &client_id, &url).await else { continue };
        for user in list(&reply["data"]) {
            if let (Some(id), Some(name)) = (user["id"].as_str(), user["display_name"].as_str()) {
                owners.insert(id.to_owned(), name.to_owned());
            }
        }
    }
    for (name, id, owner) in found {
        let tag = match owners.get(&owner) {
            Some(channel) => format!("#sub={channel}"),
            None if !owner.is_empty() => "#sub=Other".to_owned(),
            None => String::new(),
        };
        let image = format!("https://static-cdn.jtvnw.net/emoticons/v2/{id}/default/dark/1.0{tag}");
        out.insert(name, image.into());
    }
}

/// Follows a 7TV emote set through the EventAPI, reconnecting with backoff.
async fn watch(set: &str, room: &str, replies: &mpsc::Sender<Reply>, ctx: &egui::Context) {
    let mut delay = 5;
    loop {
        if let Ok((mut ws, _)) = connect_async("wss://events.7tv.io/v3").await {
            let subscribe = serde_json::json!({
                "op": 35,
                "d": { "type": "emote_set.update", "condition": { "object_id": set } }
            });
            if ws.send(Message::text(subscribe.to_string())).await.is_ok() {
                // Heartbeats arrive well within this window.
                while let Ok(Some(Ok(frame))) =
                    tokio::time::timeout(Duration::from_secs(120), ws.next()).await
                {
                    let Message::Text(text) = frame else { continue };
                    let event: Value = serde_json::from_str(text.as_str()).unwrap_or_default();
                    if event["op"] != 0 {
                        continue;
                    }
                    delay = 5;
                    let body = &event["d"]["body"];
                    let (mut removed, mut added) = (Vec::new(), Vec::new());
                    for change in list(&body["pulled"]).iter().chain(list(&body["updated"])) {
                        removed.extend(change["old_value"]["name"].as_str().map(str::to_owned));
                    }
                    for change in list(&body["pushed"]).iter().chain(list(&body["updated"])) {
                        added.extend(seventv_emote(&change["value"]));
                    }
                    if replies.send(Reply::Update(room.to_owned(), removed, added)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(300);
    }
}

const DISK_LIMIT: u64 = 200 << 20;

fn cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".cache")))?;
    Some(base.join("twitch-chat"))
}

/// Image download with a disk cache. Emote files never change for a given URL.
async fn cached(http: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let mut hasher = DefaultHasher::new();
    url.split('#').next().hash(&mut hasher);
    let path = cache_dir().map(|d| d.join(format!("{:016x}", hasher.finish())));
    if let Some(data) = path.as_ref().and_then(|p| std::fs::read(p).ok()) {
        return Some(data);
    }
    // One retry for passing network errors.
    let data = match download(http, url).await {
        Some(data) => data,
        None => download(http, url).await?,
    };
    if let Some(path) = path {
        // Write and rename so a partial file is never read.
        let partial = path.with_extension("part");
        if std::fs::write(&partial, &data).is_ok() {
            let _ = std::fs::rename(&partial, &path);
        }
    }
    Some(data)
}

/// Runs at startup: deletes the oldest files above the limit.
fn prune_cache() {
    let Some(dir) = cache_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    let mut files: Vec<_> = entries
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            Some((meta.modified().ok()?, meta.len(), e.path()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    let mut total = 0;
    for (_, size, path) in files {
        total += size;
        if total > DISK_LIMIT {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// GIFs from chat links are stored at most 256×128.
fn shrink(image: RgbaImage) -> RgbaImage {
    let (w, h) = image.dimensions();
    let scale = (256.0 / w as f32).min(128.0 / h as f32);
    if scale >= 1.0 {
        return image;
    }
    let size = |v: u32| ((v as f32 * scale) as u32).max(1);
    image::imageops::thumbnail(&image, size(w), size(h))
}

/// Bits emotes, kept under hidden keys like badges.
async fn cheermotes(http: &reqwest::Client, room: &str, out: &mut HashMap<String, Arc<str>>) {
    let Some(account) = crate::auth::account(http).await else { return };
    let Ok(client_id) = std::env::var("TWITCH_CLIENT_ID") else { return };
    let url = format!("https://api.twitch.tv/helix/bits/cheermotes?broadcaster_id={room}");
    let Some(reply) = helix(http, &account.token, &client_id, &url).await else { return };
    for emote in list(&reply["data"]) {
        let Some(prefix) = emote["prefix"].as_str() else { continue };
        for tier in list(&emote["tiers"]) {
            if let (Some(min), Some(image)) = (
                tier["min_bits"].as_u64(),
                tier["images"]["dark"]["animated"]["2"].as_str(),
            ) {
                let key = format!("\u{1}cheer:{}:{min}", prefix.to_lowercase());
                out.insert(key, image.into());
            }
        }
    }
}
