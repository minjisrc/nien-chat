use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use eframe::egui;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::oneshot;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::auth;
use crate::irc::{self, ChatMessage};

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone)]
pub struct Card {
    pub id: String,
    pub created: String,
    pub avatar: String,
    pub followers: Option<u64>,
    /// Subscription line; `None` if unknown, empty if never subscribed.
    pub subscription: Option<String>,
}

pub enum Action {
    Delete(String),
    Clear,
    Ban { user: String, seconds: Option<u64>, reason: String },
    Unban(String),
}

pub enum Command {
    Send { text: String, reply: Option<(Box<str>, Box<str>)> },
    Login,
    UserInfo(String),
    Moderate { room: String, action: Action },
    /// Room id.
    Chatters(String),
    Logout,
    Reconnect,
}

/// Bounded inbox: if the UI is not drawing (hidden window), drop the oldest
/// instead of piling up memory or no longer answering PINGs.
#[derive(Default)]
pub struct Inbox {
    pub messages: VecDeque<ChatMessage>,
    pub status: String,
    pub room_id: Option<String>,
    pub deletions: VecDeque<irc::Deletion>,
    /// Logged-in user, once joined.
    pub user: Option<String>,
    /// Pending login: (verification URL, user code).
    pub device: Option<(String, String)>,
    pub notice: String,
    /// Account details for the open user card.
    pub card: Option<Result<Card, String>>,
    /// Our own badges in this channel.
    pub badges: String,
    /// (total, names) or an error message.
    pub chatters: Option<Result<(u64, Vec<String>), String>>,
    /// Set after login or logout so other tabs reconnect.
    pub account_changed: bool,
}

pub fn lock(inbox: &Mutex<Inbox>) -> MutexGuard<'_, Inbox> {
    inbox.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
struct Net {
    inbox: Arc<Mutex<Inbox>>,
    ctx: egui::Context,
    http: reqwest::Client,
    limit: usize,
}

impl Net {
    fn update(&self, change: impl FnOnce(&mut Inbox)) {
        change(&mut lock(&self.inbox));
        // Coalesce repaints: about 30 per second at most.
        self.ctx.request_repaint_after(Duration::from_millis(33));
    }

    fn push(&self, msg: ChatMessage) {
        self.update(|i| {
            if i.messages.len() >= self.limit {
                i.messages.pop_front();
            }
            i.messages.push_back(msg);
        });
    }
}

/// Twitch has no history API, so this uses the community service Chatterino uses.
#[derive(Default)]
struct History {
    done: bool,
    /// Ids already shown, to skip them if they also arrive live.
    seen: HashSet<Box<str>>,
}

impl History {
    async fn load(&mut self, net: &Net, channel: &str) {
        self.done = true;
        if std::env::var_os("TWITCH_CHAT_NO_HISTORY").is_some() {
            return;
        }
        let count = net.limit.min(200);
        let url = format!(
            "https://recent-messages.robotty.de/api/v2/recent-messages/{channel}?limit={count}"
        );
        let request = net
            .http
            .get(url)
            .header("User-Agent", "twitch-chat/0.1")
            .timeout(Duration::from_secs(5));
        let body = match request.send().await {
            Ok(response) => response.bytes().await.ok(),
            Err(_) => None,
        };
        let reply: Option<serde_json::Value> = body.and_then(|b| serde_json::from_slice(&b).ok());
        let lines = reply.as_ref().and_then(|r| r["messages"].as_array());
        if lines.is_none() {
            eprintln!("could not load the history of {channel}");
        }
        let mut merged: Vec<(u64, ChatMessage)> = Vec::new();
        for line in lines.into_iter().flatten().filter_map(|l| l.as_str()) {
            if let Some(mut msg) = irc::parse_privmsg(line).or_else(|| irc::parse_usernotice(line)) {
                let tags = line.split(' ').next().unwrap_or("");
                msg.deleted = tags.contains("rm-deleted=1");
                self.seen.insert(msg.id.clone());
                merged.push((timestamp(line), msg));
            }
        }

        // Messages sent from this app, in case the service does not have them.
        let oldest = merged.first().map_or(now_ms().saturating_sub(86_400_000), |m| m.0);
        for line in sent_lines(channel) {
            let time = timestamp(&line);
            let Some(mut msg) = irc::parse_privmsg(&line) else { continue };
            let known = merged.iter().any(|(t, m)| {
                m.login == msg.login && m.text == msg.text && t.abs_diff(time) < 10_000
            });
            if time >= oldest && !known {
                msg.own = true;
                merged.push((time, msg));
            }
        }
        merged.sort_by_key(|m| m.0);
        let skip = merged.len().saturating_sub(count);
        for (_, mut msg) in merged.into_iter().skip(skip) {
            msg.historical = true;
            net.push(msg);
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn timestamp(line: &str) -> u64 {
    let tags = line.split(' ').next().unwrap_or("").trim_start_matches('@');
    tags.split(';')
        .find_map(|t| t.strip_prefix("rm-received-ts=")?.parse().ok())
        .unwrap_or(0)
}

fn sent_path(channel: &str) -> Option<std::path::PathBuf> {
    Some(auth::path()?.with_file_name(format!("sent-{channel}.log")))
}

/// Texts sent earlier to a channel, oldest first.
pub fn sent_texts(channel: &str) -> Vec<String> {
    sent_lines(channel)
        .iter()
        .filter_map(|l| irc::parse_privmsg(l).map(|m| m.text.into()))
        .collect()
}

fn sent_lines(channel: &str) -> Vec<String> {
    sent_path(channel)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| s.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// Keeps the last 50 messages sent to each channel, readable only by this user.
fn remember(channel: &str, line: &str) {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let Some(path) = sent_path(channel) else { return };
    let mut lines = sent_lines(channel);
    lines.push(line.to_owned());
    let skip = lines.len().saturating_sub(50);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    let result = options.open(path).and_then(|mut f| writeln!(f, "{}", lines[skip..].join("\n")));
    if let Err(e) = result {
        eprintln!("could not save the sent message: {e}");
    }
}

pub fn spawn(
    channel: String,
    limit: usize,
    inbox: Arc<Mutex<Inbox>>,
    ctx: egui::Context,
) -> (UnboundedSender<Command>, oneshot::Sender<()>) {
    // Dropping the sender (closing the tab) stops this thread.
    let (alive, closed) = oneshot::channel::<()>();
    let (tx, mut commands) = unbounded_channel();
    let own = tx.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("failed to create the tokio runtime");
        let run = async move {
            let http = reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .expect("failed to create the HTTP client");
            let net = Net { inbox, ctx, http, limit };
            if std::env::var_os("TWITCH_CHAT_DEMO").is_some() {
                demo(&net, &channel);
                std::future::pending::<()>().await;
            }
            let mut delay = 1;
            let mut history = History::default();
            loop {
                net.update(|i| i.status = "connecting".into());
                let mut joined = false;
                let result = session(&net, &channel, &mut commands, &own, &mut joined, &mut history).await;
                net.update(|i| i.user = None);
                if let Err(e) = result {
                    eprintln!("connection lost: {e}");
                }
                if joined {
                    delay = 1;
                }
                net.update(|i| i.status = format!("retrying in {delay} s"));
                if joined {
                    net.push(irc::status(format!("Disconnected. Reconnecting in {delay} s.")));
                }
                tokio::time::sleep(Duration::from_secs(delay)).await;
                delay = (delay * 2).min(30);
            }
        };
        runtime.block_on(async {
            tokio::select! {
                _ = run => {}
                _ = closed => {}
            }
        });
    });
    (tx, alive)
}

async fn session(
    net: &Net,
    channel: &str,
    commands: &mut UnboundedReceiver<Command>,
    own: &UnboundedSender<Command>,
    joined: &mut bool,
    history: &mut History,
) -> Result<(), Error> {
    let account = auth::account(&net.http).await;
    let connect = connect_async("wss://irc-ws.chat.twitch.tv:443");
    let (mut ws, _) = tokio::time::timeout(Duration::from_secs(15), connect).await??;

    ws.send(Message::text("CAP REQ :twitch.tv/tags twitch.tv/commands")).await?;
    match &account {
        Some(a) => {
            ws.send(Message::text(format!("PASS oauth:{}", a.token))).await?;
            ws.send(Message::text(format!("NICK {}", a.login))).await?;
        }
        // "justinfanNNN" users can read without authenticating.
        None => {
            let nick = 10_000 + std::process::id() % 80_000;
            ws.send(Message::text(format!("NICK justinfan{nick}"))).await?;
        }
    }
    ws.send(Message::text(format!("JOIN #{channel}"))).await?;

    let userstate = format!(":tmi.twitch.tv USERSTATE #{channel}");
    let mut own_tags = String::new();
    // Twitch asks apps to validate tokens hourly.
    let hour = Duration::from_secs(3600);
    let mut check = tokio::time::interval_at(tokio::time::Instant::now() + hour, hour);

    loop {
        tokio::select! {
            // Twitch sends PING every few minutes; a longer silence means a dead socket.
            next = tokio::time::timeout(Duration::from_secs(360), ws.next()) => {
                let Some(frame) = next? else { return Ok(()) };
                let Message::Text(payload) = frame? else { continue };
                for line in payload.as_str().split("\r\n") {
                    let (tags, rest) = line.split_once(' ').unwrap_or(("", ""));
                    if let Some(ping) = line.strip_prefix("PING") {
                        ws.send(Message::text(format!("PONG{ping}"))).await?;
                    } else if line == ":tmi.twitch.tv RECONNECT" {
                        return Ok(());
                    } else if rest == userstate {
                        // Drop "id": it belongs to an earlier message, not to the next one.
                        let kept: Vec<&str> = tags
                            .trim_start_matches('@')
                            .split(';')
                            .filter(|t| !t.starts_with("id="))
                            .collect();
                        own_tags = kept.join(";");
                        let badges = kept.iter().find_map(|t| t.strip_prefix("badges=")).unwrap_or("");
                        net.update(|i| i.badges = badges.to_owned());
                    } else if let Some(notice) = rest.strip_prefix(":tmi.twitch.tv NOTICE ") {
                        let text = notice.split_once(" :").map_or(notice, |n| n.1);
                        net.update(|i| i.notice = text.to_owned());
                    } else if let Some(notice) = irc::parse_usernotice(line) {
                        net.push(notice);
                    } else if let Some(deletion) = irc::parse_deletion(line) {
                        let notice = irc::describe(&deletion, tags);
                        net.update(|i| {
                            // Messages still waiting for the UI are marked here.
                            for msg in i.messages.iter_mut().filter(|m| deletion.matches(m)) {
                                msg.deleted = true;
                            }
                            if i.deletions.len() >= net.limit {
                                i.deletions.pop_front();
                            }
                            i.deletions.push_back(deletion);
                        });
                        net.push(irc::system(notice));
                    } else if let Some(msg) = irc::parse_privmsg(line) {
                        if !history.seen.remove(&msg.id) {
                            net.push(msg);
                        }
                    } else if line.contains(" ROOMSTATE #") {
                        let first = !*joined;
                        *joined = true;
                        let room: Option<String> = line
                            .split_once("room-id=")
                            .map(|(_, r)| r.chars().take_while(char::is_ascii_digit).collect());
                        net.update(|i| {
                            i.status = "connected".into();
                            i.user = account.as_ref().map(|a| a.login.clone());
                            i.room_id = room.or(i.room_id.take());
                        });
                        // Live messages wait in the socket meanwhile, so order is kept.
                        if !history.done {
                            history.load(net, channel).await;
                        }
                        if first {
                            let how = account.as_ref().map_or("anonymously".to_owned(), |a| format!("as {}", a.login));
                            net.push(irc::status(format!("Connected. You joined #{channel} {how}.")));
                        }
                    }
                }
            }
            Some(command) = commands.recv() => match command {
                Command::Send { text, reply } => {
                    let Some(a) = &account else { continue };
                    let parent = reply
                        .as_ref()
                        .map_or(String::new(), |(id, _)| format!("@reply-parent-msg-id={id} "));
                    ws.send(Message::text(format!("{parent}PRIVMSG #{channel} :{text}"))).await?;
                    // Twitch does not echo our own messages back.
                    let body = text.strip_prefix("/me ").unwrap_or(&text);
                    let echo = format!("@rm-received-ts={};{own_tags} :{}!x PRIVMSG #{channel} :{body}", now_ms(), a.login);
                    remember(channel, &echo);
                    if let Some(mut msg) = irc::parse_privmsg(&echo) {
                        msg.own = true;
                        msg.reply = reply.map(|(_, preview)| preview);
                        net.push(msg);
                    }
                }
                Command::Chatters(room) => {
                    let result = match &account {
                        Some(a) => chatters(&net.http, a, &room).await,
                        None => Err("Log in first.".to_owned()),
                    };
                    net.update(|i| i.chatters = Some(result));
                }
                Command::Moderate { room, action } => {
                    let text = match &account {
                        Some(a) => moderate(&net.http, a, &room, action).await,
                        None => "Log in first.".to_owned(),
                    };
                    net.push(irc::system(text));
                }
                Command::UserInfo(login) => {
                    let details = match &account {
                        Some(a) => user_info(&net.http, a, &login, channel).await.ok_or("Details unavailable.".to_owned()),
                        None => Err("Log in to see account details.".to_owned()),
                    };
                    net.update(|i| i.card = Some(details));
                }
                Command::Login => {
                    if lock(&net.inbox).device.is_some() {
                        continue;
                    }
                    net.update(|i| i.device = Some((String::new(), "...".into())));
                    let (net, own) = (net.clone(), own.clone());
                    tokio::spawn(async move {
                        let show = |url: &str, code: &str| {
                            net.update(|i| i.device = Some((url.into(), code.into())));
                        };
                        let result = auth::login(&net.http, show).await;
                        net.update(|i| {
                            i.device = None;
                            i.account_changed |= result.is_ok();
                            i.notice = result.err().unwrap_or_default().into();
                        });
                        if result.is_ok() {
                            let _ = own.send(Command::Reconnect);
                        }
                    });
                }
                Command::Logout => {
                    auth::forget();
                    net.update(|i| i.account_changed = true);
                    return Ok(());
                }
                Command::Reconnect => return Ok(()),
            },
            _ = check.tick() => {
                if account.is_some() && auth::account(&net.http).await.is_none() {
                    return Ok(());
                }
            }
        }
    }
}

/// Twitch only gives this list to the broadcaster and moderators.
async fn chatters(http: &reqwest::Client, account: &auth::Account, room: &str) -> Result<(u64, Vec<String>), String> {
    let client_id = std::env::var("TWITCH_CLIENT_ID").map_err(|_| "TWITCH_CLIENT_ID is not set.")?;
    let url = format!(
        "https://api.twitch.tv/helix/chat/chatters?broadcaster_id={room}&moderator_id={}&first=1000",
        account.user_id
    );
    let request = http.get(url).bearer_auth(&account.token).header("Client-Id", client_id);
    let response = request.send().await.map_err(|_| "Network error.")?;
    match response.status().as_u16() {
        200 => {}
        401 => return Err("Log out and log in again to grant the permission.".into()),
        403 => return Err("Only the broadcaster and moderators can see viewers.".into()),
        code => return Err(format!("Twitch returned error {code}.")),
    }
    let body = response.bytes().await.map_err(|_| "Network error.")?;
    let reply: serde_json::Value = serde_json::from_slice(&body).map_err(|_| "Invalid reply.")?;
    let names: Vec<String> = reply["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u["user_name"].as_str().map(str::to_owned))
        .collect();
    Ok((reply["total"].as_u64().unwrap_or(0), names))
}

async fn moderate(http: &reqwest::Client, account: &auth::Account, room: &str, action: Action) -> String {
    use reqwest::Method;
    let Ok(client_id) = std::env::var("TWITCH_CLIENT_ID") else {
        return "TWITCH_CLIENT_ID is not set.".into();
    };
    let base = "https://api.twitch.tv/helix";
    let ids = format!("broadcaster_id={room}&moderator_id={}", account.user_id);
    let call = |method: Method, url: String| {
        http.request(method, url).bearer_auth(&account.token).header("Client-Id", &client_id)
    };
    let user_id = |login: String| {
        let request = call(Method::GET, format!("{base}/users?login={login}"));
        async move {
            let body = request.send().await.ok()?.bytes().await.ok()?;
            let reply: serde_json::Value = serde_json::from_slice(&body).ok()?;
            reply["data"][0]["id"].as_str().map(str::to_owned)
        }
    };
    let valid = |u: &str| !u.is_empty() && u.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let request = match action {
        Action::Delete(id) => call(Method::DELETE, format!("{base}/moderation/chat?{ids}&message_id={id}")),
        Action::Clear => call(Method::DELETE, format!("{base}/moderation/chat?{ids}")),
        Action::Ban { user, seconds, reason } => {
            let Some(id) = (if valid(&user) { user_id(user).await } else { None }) else {
                return "User not found.".into();
            };
            let mut data = serde_json::json!({ "user_id": id, "reason": reason });
            if let Some(seconds) = seconds {
                data["duration"] = seconds.into();
            }
            call(Method::POST, format!("{base}/moderation/bans?{ids}"))
                .header("Content-Type", "application/json")
                .body(serde_json::json!({ "data": data }).to_string())
        }
        Action::Unban(user) => {
            let Some(id) = (if valid(&user) { user_id(user).await } else { None }) else {
                return "User not found.".into();
            };
            call(Method::DELETE, format!("{base}/moderation/bans?{ids}&user_id={id}"))
        }
    };
    match request.send().await.map(|r| r.status().as_u16()) {
        Ok(200..=299) => "Done.".into(),
        Ok(401) => "Log out and log in again to grant moderation permissions.".into(),
        Ok(403) => "You are not a moderator of this channel.".into(),
        Ok(code) => format!("Twitch rejected the action (error {code})."),
        Err(_) => "Network error.".into(),
    }
}

async fn user_info(http: &reqwest::Client, account: &auth::Account, login: &str, channel: &str) -> Option<Card> {
    let client_id = std::env::var("TWITCH_CLIENT_ID").ok()?;
    let get = |url: String| {
        let request = http.get(url).bearer_auth(&account.token).header("Client-Id", &client_id);
        async move {
            let body = request.send().await.ok()?.bytes().await.ok()?;
            serde_json::from_slice::<serde_json::Value>(&body).ok()
        }
    };
    let reply = get(format!("https://api.twitch.tv/helix/users?login={login}")).await?;
    let user = reply["data"].get(0)?;
    let id = user["id"].as_str()?.to_owned();
    let followers = get(format!("https://api.twitch.tv/helix/channels/followers?broadcaster_id={id}")).await;
    let subscription = subscription(http, login, channel).await;
    Some(Card {
        subscription,
        created: user["created_at"].as_str().and_then(|d| d.get(..10)).unwrap_or("?").to_owned(),
        // The 70 px version is enough and passes the decoder's size limit.
        avatar: user["profile_image_url"].as_str().unwrap_or("").replace("300x300", "70x70"),
        followers: followers.and_then(|f| f["total"].as_u64()),
        id,
    })
}

/// Twitch has no API for past subscriptions, so this asks IVR, as Chatterino does.
async fn subscription(http: &reqwest::Client, login: &str, channel: &str) -> Option<String> {
    let url = format!("https://api.ivr.fi/v2/twitch/subage/{login}/{channel}");
    let request = http.get(url).header("User-Agent", "twitch-chat/0.1");
    let response = request.send().await.ok()?.error_for_status().ok()?;
    let reply: serde_json::Value = serde_json::from_slice(&response.bytes().await.ok()?).ok()?;
    if reply["statusHidden"].as_bool() == Some(true) {
        return Some("Subscription status is hidden".into());
    }
    let months = reply["cumulative"]["months"].as_u64().unwrap_or(0);
    Some(if !reply["meta"].is_null() {
        format!("★ Subscribed for {months} months")
    } else if months > 0 {
        format!("★ Previously subscribed for {months} months")
    } else {
        String::new()
    })
}

/// Invented chat for screenshots: no connection and no real names.
fn demo(net: &Net, channel: &str) {
    net.update(|i| {
        i.status = "connected".into();
        // Room 0 does not exist, so only global emotes load.
        i.room_id = Some("0".into());
        i.user = Some("you".into());
    });
    let lines = [
        ("mira_dev", "#F38BA8", "the new build feels so light EZ"),
        ("oktober", "#A6E3A1", "chat is flying and memory stays flat"),
        ("luna_w", "#89B4FA", "that transition was clean"),
        ("tobi", "#F9E2AF", "@you did you see that?"),
        ("kestrel", "#94E2D5", "GG everyone EZ"),
        ("noor", "#FAB387", "first time here, hi!"),
        ("mira_dev", "#F38BA8", "looks great to me EZ"),
        ("pax", "#CBA6F7", "what theme is this?"),
        ("luna_w", "#89B4FA", "catppuccin, I think"),
        ("tobi", "#F9E2AF", "hydrate reminder"),
        ("oktober", "#A6E3A1", "one more round?"),
    ];
    net.push(irc::status(format!("Connected. You joined #{channel}.")));
    for (n, (name, color, text)) in lines.iter().enumerate() {
        let line = format!("@color={color};display-name={name};id=demo{n} :{name}!x PRIVMSG #{channel} :{text}");
        if let Some(mut msg) = irc::parse_privmsg(&line) {
            msg.mention = text.starts_with("@you");
            net.push(msg);
        }
    }
}
