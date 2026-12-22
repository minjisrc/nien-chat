use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use eframe::egui;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::auth;
use crate::irc::{self, ChatMessage};

type Error = Box<dyn std::error::Error + Send + Sync>;

pub enum Command {
    Send(String),
    Login,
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

pub fn spawn(
    channel: String,
    limit: usize,
    inbox: Arc<Mutex<Inbox>>,
    ctx: egui::Context,
) -> UnboundedSender<Command> {
    let (tx, mut commands) = unbounded_channel();
    let own = tx.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("failed to create the tokio runtime");
        runtime.block_on(async move {
            let http = reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .expect("failed to create the HTTP client");
            let net = Net { inbox, ctx, http, limit };
            let mut delay = 1;
            loop {
                net.update(|i| i.status = "connecting".into());
                let mut joined = false;
                let result = session(&net, &channel, &mut commands, &own, &mut joined).await;
                net.update(|i| i.user = None);
                if let Err(e) = result {
                    eprintln!("connection lost: {e}");
                }
                if joined {
                    delay = 1;
                }
                net.update(|i| i.status = format!("retrying in {delay} s"));
                tokio::time::sleep(Duration::from_secs(delay)).await;
                delay = (delay * 2).min(30);
            }
        });
    });
    tx
}

async fn session(
    net: &Net,
    channel: &str,
    commands: &mut UnboundedReceiver<Command>,
    own: &UnboundedSender<Command>,
    joined: &mut bool,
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
                        own_tags = tags.to_owned();
                    } else if let Some(notice) = rest.strip_prefix(":tmi.twitch.tv NOTICE ") {
                        let text = notice.split_once(" :").map_or(notice, |n| n.1);
                        net.update(|i| i.notice = text.to_owned());
                    } else if let Some(deletion) = irc::parse_deletion(line) {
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
                    } else if let Some(msg) = irc::parse_privmsg(line) {
                        net.push(msg);
                    } else if line.contains(" ROOMSTATE #") {
                        *joined = true;
                        let room: Option<String> = line
                            .split_once("room-id=")
                            .map(|(_, r)| r.chars().take_while(char::is_ascii_digit).collect());
                        net.update(|i| {
                            i.status = "connected".into();
                            i.user = account.as_ref().map(|a| a.login.clone());
                            i.room_id = room.or(i.room_id.take());
                        });
                    }
                }
            }
            Some(command) = commands.recv() => match command {
                Command::Send(text) => {
                    let Some(a) = &account else { continue };
                    ws.send(Message::text(format!("PRIVMSG #{channel} :{text}"))).await?;
                    // Twitch does not echo our own messages back.
                    let body = text.strip_prefix("/me ").unwrap_or(&text);
                    let echo = format!("{own_tags} :{}!x PRIVMSG #{channel} :{body}", a.login);
                    if let Some(msg) = irc::parse_privmsg(&echo) {
                        net.push(msg);
                    }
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
                            i.notice = result.err().unwrap_or_default().into();
                        });
                        if result.is_ok() {
                            let _ = own.send(Command::Reconnect);
                        }
                    });
                }
                Command::Logout => {
                    auth::forget();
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
