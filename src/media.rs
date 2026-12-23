//! Downloads and decoding off the UI thread.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use eframe::egui;
use image::{codecs::gif::GifDecoder, codecs::webp::WebPDecoder, AnimationDecoder, RgbaImage};
use serde_json::Value;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

/// Maximum decoded pixel bytes per emote.
pub const MAX_DECODED: usize = 2 << 20;
const MAX_DOWNLOAD: usize = 4 << 20;

/// Key suffix to request only frame 0. HTTP does not send fragments.
pub const STILL: &str = "#still";

pub type Frames = Vec<(RgbaImage, Duration)>;

pub enum Request {
    Catalog(String),
    Image(Arc<str>),
}

pub enum Reply {
    Catalog(String, HashMap<String, Arc<str>>),
    Image(Arc<str>, Option<Frames>),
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
            while let Some(request) = requests.recv().await {
                let (http, replies, ctx) = (http.clone(), replies.clone(), ctx.clone());
                tokio::spawn(async move {
                    let reply = match request {
                        Request::Catalog(id) => {
                            let found = catalog(&http, &id).await;
                            Reply::Catalog(id, found)
                        }
                        Request::Image(url) => {
                            let still = url.ends_with(STILL);
                            // 7TV publishes a static variant: much smaller download.
                            let mut data = None;
                            if still && url.contains("cdn.7tv.app") {
                                let small = url.replace("/1x.webp", "/1x_static.webp");
                                data = download(&http, &small).await;
                            }
                            if data.is_none() {
                                data = download(&http, &url).await;
                            }
                            let frames = match data {
                                Some(data) => tokio::task::spawn_blocking(move || decode(data, still))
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

fn decode(data: Vec<u8>, still: bool) -> Option<Frames> {
    let (w, h) = image::ImageReader::new(Cursor::new(&data))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if w == 0 || h == 0 || w > 512 || h > 256 {
        return None;
    }
    if !still && data.starts_with(b"GIF8") {
        return collect(GifDecoder::new(Cursor::new(&data)).ok()?.into_frames());
    }
    if !still && data.starts_with(b"RIFF") {
        let decoder = WebPDecoder::new(Cursor::new(&data)).ok()?;
        if decoder.has_animation() {
            return collect(decoder.into_frames());
        }
    }
    let still = image::load_from_memory(&data).ok()?.into_rgba8();
    (still.as_raw().len() <= MAX_DECODED).then(|| vec![(still, Duration::from_millis(100))])
}

/// If the animation does not fit, keep one of every N frames and preserve duration.
fn collect(source: image::Frames<'_>) -> Option<Frames> {
    let mut kept: Frames = Vec::new();
    let (mut bytes, mut stride) = (0, 1);
    for (i, frame) in source.take(1000).enumerate() {
        let frame = frame.ok()?;
        let (num, den) = frame.delay().numer_denom_ms();
        let ms = (num / den.max(1)) as u64;
        let delay = Duration::from_millis(if ms < 20 { 100 } else { ms });
        if i % stride != 0 {
            if let Some(last) = kept.last_mut() {
                last.1 += delay;
            }
            continue;
        }
        let pixels = frame.into_buffer();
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
async fn catalog(http: &reqwest::Client, id: &str) -> HashMap<String, Arc<str>> {
    let mut out = HashMap::new();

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
    out
}

fn ffz(out: &mut HashMap<String, Arc<str>>, set: &Value) {
    for e in list(&set["emoticons"]) {
        let url = match e["animated"]["1"].as_str() {
            Some(u) => format!("{u}.webp"),
            None => e["urls"]["1"].as_str().unwrap_or_default().to_owned(),
        };
        if let (Some(name), false) = (e["name"].as_str(), url.is_empty()) {
            out.insert(name.to_owned(), url.into());
        }
    }
}

fn bttv(out: &mut HashMap<String, Arc<str>>, emotes: &Value) {
    for e in list(emotes) {
        if let (Some(name), Some(id)) = (e["code"].as_str(), e["id"].as_str()) {
            let url = format!("https://cdn.betterttv.net/emote/{id}/1x.webp");
            out.insert(name.to_owned(), url.into());
        }
    }
}

fn seventv(out: &mut HashMap<String, Arc<str>>, emotes: &Value) {
    for e in list(emotes) {
        if let (Some(name), Some(host)) = (e["name"].as_str(), e["data"]["host"]["url"].as_str()) {
            out.insert(name.to_owned(), format!("https:{host}/1x.webp").into());
        }
    }
}

/// Badges need a logged-in user. Their keys start with U+0001 so they never match words.
async fn badges(http: &reqwest::Client, id: &str, out: &mut HashMap<String, Arc<str>>) {
    let Some(account) = crate::auth::account(http).await else { return };
    let Ok(client_id) = std::env::var("TWITCH_CLIENT_ID") else { return };
    let base = "https://api.twitch.tv/helix/chat/badges";
    // Channel badges go last so they override the global ones.
    for url in [format!("{base}/global"), format!("{base}?broadcaster_id={id}")] {
        let request = http.get(url).bearer_auth(&account.token).header("Client-Id", &client_id);
        let Ok(response) = request.send().await else { continue };
        let Ok(body) = response.bytes().await else { continue };
        let reply: Value = serde_json::from_slice(&body).unwrap_or_default();
        for set in list(&reply["data"]) {
            for version in list(&set["versions"]) {
                if let (Some(set), Some(v), Some(url)) = (
                    set["set_id"].as_str(),
                    version["id"].as_str(),
                    version["image_url_1x"].as_str(),
                ) {
                    out.insert(format!("\u{1}{set}/{v}"), url.into());
                }
            }
        }
    }
}
