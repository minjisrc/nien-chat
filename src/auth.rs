//! OAuth device code flow and token storage. Tokens are never logged.

use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::PathBuf, time::Duration};

use serde_json::Value;

const SCOPES: &str = "chat:read chat:edit user:read:emotes moderator:read:followers moderator:read:chatters moderator:manage:banned_users moderator:manage:chat_messages";

/// Refresh tokens are single use, so tabs must not refresh at the same time.
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub struct Account {
    pub login: String,
    pub token: String,
    pub user_id: String,
}

fn client_id() -> Option<String> {
    std::env::var("TWITCH_CLIENT_ID").ok().filter(|v| !v.is_empty())
}

pub fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
    Some(base.join("twitch-chat").join("token"))
}

fn save(reply: &Value) -> Option<()> {
    let (access, refresh) = (reply["access_token"].as_str()?, reply["refresh_token"].as_str()?);
    let path = path()?;
    fs::create_dir_all(path.parent()?).ok()?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .ok()?;
    write!(file, "{access}\n{refresh}\n").ok()
}

pub fn forget() {
    if let Some(path) = path() {
        let _ = fs::remove_file(path);
    }
}

async fn post(http: &reqwest::Client, url: &str, form: &[(&str, &str)]) -> Option<(u16, Value)> {
    let response = http.post(url).form(form).send().await.ok()?;
    let status = response.status().as_u16();
    let body = response.bytes().await.ok()?;
    Some((status, serde_json::from_slice(&body).ok()?))
}

/// Returns (login, user id), or the HTTP status (0 on network errors).
async fn validate(http: &reqwest::Client, token: &str) -> Result<(String, String), u16> {
    let response = http
        .get("https://id.twitch.tv/oauth2/validate")
        .header("Authorization", format!("OAuth {token}"))
        .send()
        .await
        .map_err(|_| 0u16)?;
    if !response.status().is_success() {
        return Err(response.status().as_u16());
    }
    let body = response.bytes().await.map_err(|_| 0u16)?;
    let reply: Value = serde_json::from_slice(&body).map_err(|_| 0u16)?;
    match (reply["login"].as_str(), reply["user_id"].as_str()) {
        (Some(login), Some(id)) => Ok((login.to_owned(), id.to_owned())),
        _ => Err(0),
    }
}

/// The saved account, refreshing the token if it has expired.
pub async fn account(http: &reqwest::Client) -> Option<Account> {
    let _guard = LOCK.lock().await;
    let saved = fs::read_to_string(path()?).ok()?;
    let mut lines = saved.lines();
    let (access, refresh) = (lines.next()?, lines.next()?);
    match validate(http, access).await {
        Ok((login, user_id)) => Some(Account { login, user_id, token: access.to_owned() }),
        Err(401) => {
            let id = client_id()?;
            let form = [("client_id", id.as_str()), ("grant_type", "refresh_token"), ("refresh_token", refresh)];
            let (200, reply) = post(http, "https://id.twitch.tv/oauth2/token", &form).await? else {
                return None;
            };
            // Refresh tokens are single use: save the new one right away.
            save(&reply)?;
            let token = reply["access_token"].as_str()?.to_owned();
            let (login, user_id) = validate(http, &token).await.ok()?;
            Some(Account { login, user_id, token })
        }
        Err(_) => None,
    }
}

pub async fn login(http: &reqwest::Client, show: impl Fn(&str, &str)) -> Result<(), &'static str> {
    let id = client_id().ok_or("Set the TWITCH_CLIENT_ID environment variable first.")?;
    let form = [("client_id", id.as_str()), ("scopes", SCOPES)];
    let Some((200, device)) = post(http, "https://id.twitch.tv/oauth2/device", &form).await else {
        return Err("Twitch rejected the request. Check the Client ID.");
    };
    let (Some(code), Some(user_code), Some(uri)) = (
        device["device_code"].as_str(),
        device["user_code"].as_str(),
        device["verification_uri"].as_str(),
    ) else {
        return Err("Unexpected reply from Twitch.");
    };
    show(uri, user_code);

    let interval = device["interval"].as_u64().unwrap_or(5).max(1);
    let attempts = device["expires_in"].as_u64().unwrap_or(600) / interval;
    let form = [
        ("client_id", id.as_str()),
        ("scopes", SCOPES),
        ("device_code", code),
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
    ];
    for _ in 0..attempts {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        match post(http, "https://id.twitch.tv/oauth2/token", &form).await {
            Some((200, reply)) => return save(&reply).ok_or("Could not save the token."),
            Some((_, reply)) if reply["message"] != "authorization_pending" => {
                return Err("Authorization failed.");
            }
            _ => {}
        }
    }
    Err("The code expired.")
}
