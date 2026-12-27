//! What SmartyCraft's own launcher does, done here instead of on a player's machine.
//!
//! All of this used to live in Nexira: the MD5 of the official jar that proves a version, the
//! twelve-field login form built out of whatever machine the person was sitting at, the `check=`
//! signature over a ten-second time bucket, and the AES session that becomes the game's token. It is
//! here now, so a player sends a login and a password, and nothing about their machine.
//!
//! Nothing is written down. The launcher hash is held in memory for the life of the process, and what
//! a sign-in needs after a second factor comes back from whoever asks rather than being kept here.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyInit};
use base64::Engine as _;
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

/// Their constants, recovered from their own launcher. Not secrets: anybody with that binary has them.
mod theirs {
    /// Their login form names a server and refuses one it does not know. The session it grants opens
    /// every server of theirs, so which one is named decides nothing and nobody here is asked for it.
    pub const SERVER: &str = "Industrial";

    /// The version this presents itself as. Theirs to rotate, ours to follow without a release.
    pub const MIMIC_VERSION: &str = "3.6.5";
    /// MD5 of `smartycraft.jar` when this was last checked. A stale one answers UPDATE and is refreshed.
    pub const DEFAULT_HASH: &str = "0714d6ea824454d0af31a02373eef703";
    /// Salt in the key derivation for the session token.
    pub const AUTH_SALT: &str = "sdgsdfhgosd8dfrg";
    /// Required in the login payload, content ignored.
    pub const DEFAULT_JAR: &str = "smartycraft.jar";
    /// MD5 of the empty string. Required as `rtCheckSum`, not validated.
    pub const DEFAULT_CSUM: &str = "d41d8cd98f00b204e9800998ecf8427e";
}

/// How many times one process will re-hash the official jar before deciding the server wants a
/// launcher it cannot be. Two covers "upstream bumped the binary, refresh once, retry succeeds".
const MAX_HASH_REFRESHES: u32 = 2;

/// What went wrong, in the terms the surface answers. Nothing here carries a body or a credential.
#[derive(Debug)]
pub enum Fault {
    /// The call never completed. The address, never the request.
    Unreachable(String),
    /// SmartyCraft answered something this does not understand, which is a deploy here to fix.
    Unreadable(&'static str),
}

/// A sign-in, as this service answers one.
pub enum SignIn {
    /// Signed in, with the session a game launch is made from.
    Done(Session),
    /// The account has a second factor, and this is the session the code unlocks.
    ///
    /// It is already built, and that is their protocol rather than a shortcut: the code call answers
    /// a bare status, and the session it unlocks came with the demand. Signing in a second time to
    /// "get" one mints a new session and retires the one just unlocked, which is how a player used to
    /// be asked for code after code while every confirmed session died behind them.
    NeedsCode(Session),
    /// Refused, with the reason in the one word the surface names.
    Refused(&'static str),
}

/// What a code check answered.
pub enum CodeCheck {
    /// Taken. The session held against the continuation is the one to answer with.
    Taken,
    /// The code was wrong, and another may be typed.
    Wrong,
    /// The flow is over and a fresh sign-in is the only way on.
    Expired,
}

/// Whether a session opens a server.
#[derive(Debug, PartialEq, Eq)]
pub enum Standing {
    /// A server of theirs would let the player in with it.
    Stands,
    /// It was ended, by a later sign-in or by them, or never was one.
    Over,
}

/// A signed-in account. The token is derived here and the chain that derives it stays here.
#[derive(Clone)]
pub struct Session {
    pub player_name: String,
    pub uuid: String,
    pub token: String,
    pub uid: String,
    pub login: String,
    pub hd: bool,
    pub money: i64,
    pub clan: Option<String>,
    pub cape: Option<String>,
    pub skin_changed_at: i64,
    pub cape_changed_at: Option<i64>,
    pub files: Option<serde_json::Value>,
}

/// One entry of their dashboard's news, with the pictures resolved so nobody downstream guesses.
pub struct NewsEntry {
    pub id: i64,
    pub title: String,
    pub views: i64,
    pub posted_at: i64,
    pub image: String,
    pub thumbnail: String,
}

/// Speaks to SmartyCraft. One per process.
pub struct Upstream {
    client: reqwest::Client,
    base: String,
    /// This service's own public address. Every picture a launcher is handed is built against it,
    /// because the host the markup names is the one a player cannot reach.
    public: String,
    hash: RwLock<String>,
    refreshes: AtomicU32,
}

/// The fault of a player's page. Its address is the player's name, and a fault is written to the journal,
/// so the address is left out of it.
fn unreachable_player(e: reqwest::Error) -> Fault {
    Fault::Unreachable(format!("a player's page: {}", e.without_url()))
}

impl Upstream {
    pub fn new(
        base: String,
        public: String,
        timeout: std::time::Duration,
    ) -> Result<Upstream, String> {
        let client = reqwest::Client::builder()
            // Their own launcher's user agent, because their gate reads it. This is the one place in
            // the whole arrangement that presents as somebody else, and it is the right place: the
            // launcher asking us no longer has to.
            .user_agent(format!("SMARTYlauncher/{}", theirs::MIMIC_VERSION))
            .timeout(timeout)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Upstream {
            client,
            base: base.trim_end_matches('/').to_string(),
            public: public.trim_end_matches('/').to_string(),
            hash: RwLock::new(theirs::DEFAULT_HASH.to_string()),
            refreshes: AtomicU32::new(0),
        })
    }

    fn auth_url(&self) -> String {
        format!("{}/launcher2/index.php", self.base)
    }

    /// Signs in. The password crosses as the MD5 they store, which is their scheme and not a choice.
    pub async fn sign_in(&self, login: &str, password: &str) -> Result<SignIn, Fault> {
        let payload = ask(&LoginAsk {
            session: session_id(),
            login,
            password: md5_hex(password.as_bytes()),
            server: theirs::SERVER,
            // Random, and theirs to ignore. It was a random value on the player's machine before too,
            // so nothing about them was ever in this field and nothing is now.
            mac: random_mac(),
            // This machine, which is the point: what used to go here was the player's own system, the
            // Java they run and the path it sits at, and on Linux that path carries their name.
            os_name: "Linux",
            os_bitness: 64,
            java_version: "17.0.0",
            java_bitness: 64,
            java_home: "/usr/lib/jvm/default",
            class_path: theirs::DEFAULT_JAR,
            rt_check_sum: theirs::DEFAULT_CSUM,
        })?;

        let answer: LoginAnswer = self
            .post_action("login", &[("json", payload.as_str())])
            .await?;
        match answer.status.to_ascii_uppercase().as_str() {
            "OK" => Ok(SignIn::Done(self.session_of(answer, login)?)),
            // A demand that carries no session cannot be completed at all, and saying so beats
            // holding a continuation that can only fail once the code is typed.
            "TWOAUTH" => Ok(SignIn::NeedsCode(self.session_of(answer, login)?)),
            "LOGIN" => Ok(SignIn::Refused("login")),
            "PASSWORD" => Ok(SignIn::Refused("password")),
            "ACTIVE" => Ok(SignIn::Refused("not-activated")),
            "VIRTUAL" => Ok(SignIn::Refused("virtual")),
            // The name is ours, so this is a deploy here and nothing the player can change.
            "SERVER" => Err(Fault::Unreadable("a server name they no longer know")),
            _ => Err(Fault::Unreadable(
                "a sign-in status this service does not know",
            )),
        }
    }

    /// Checks the code, which on their side unlocks the session the demand came with.
    pub async fn confirm_code(
        &self,
        uid: &str,
        login: &str,
        code: &str,
    ) -> Result<CodeCheck, Fault> {
        let payload = ask(&TwoAuthAsk { login, code })?;
        let check = signature(&[&bucket().to_string(), uid, login, code]);
        let answer: StatusAnswer = self
            .post_action(
                "twoauth",
                &[("json", payload.as_str()), ("check", check.as_str())],
            )
            .await?;
        Ok(match answer.status.to_ascii_uppercase().as_str() {
            "OK" => CodeCheck::Taken,
            "CODE" => CodeCheck::Wrong,
            // Anything else, their LOGIN among it, means the demand is no longer live. The documented
            // way out is a fresh sign-in, which is what the caller is told.
            _ => CodeCheck::Expired,
        })
    }

    /// Whether the session behind [token] still stands for the player [uuid].
    ///
    /// Asked by a join of a server that does not exist, the one call of theirs that uses a session and
    /// changes nothing: every signed action does something, and a sign-in ends the session it asks about.
    pub async fn standing(&self, token: &str, uuid: &str) -> Result<Standing, Fault> {
        let uuid = uuid.replace('-', "").to_ascii_lowercase();
        let payload = ask(&JoinAsk {
            token,
            uuid: &uuid,
            server: session_id(),
        })?;
        let url = format!("{}/launcher/auth_joinserver.php", self.base);
        let text = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .body(payload)
            .send()
            .await
            .map_err(|e| Fault::Unreachable(format!("{url}: {e}")))?
            .text()
            .await
            .map_err(|e| Fault::Unreachable(format!("{url}: {e}")))?;
        standing_in(&text).ok_or(Fault::Unreadable(
            "a join answered in no way this service knows",
        ))
    }

    /// Their dashboard, for the news on it. Nothing in it identifies anybody.
    pub async fn news(&self) -> Result<Vec<NewsEntry>, Fault> {
        let answer = self.dashboard().await?;
        Ok(answer
            .news
            .into_iter()
            .map(|entry| {
                let name = if entry.image.ends_with(".jpg") {
                    entry.image.clone()
                } else {
                    format!("{}.jpg", entry.image)
                };
                NewsEntry {
                    id: entry.id,
                    title: entry.name,
                    views: entry.views,
                    posted_at: entry.date,
                    image: format!("{}/images/news/{}", self.public, name),
                    thumbnail: format!("{}/images/news/mini/{}", self.public, name),
                }
            })
            .collect())
    }

    /// Replaces a picture on the account the uid names. The signature is built here.
    pub async fn put_picture(
        &self,
        uid: &str,
        login: &str,
        cape: bool,
        png: Vec<u8>,
    ) -> Result<&'static str, Fault> {
        let action = if cape { "cloakupload" } else { "skinupload" };
        let field = if cape { "cloak" } else { "skin" };
        let payload = ask(&UploadAsk { login })?;
        let check = signature(&[&bucket().to_string(), uid, login]);
        let part = reqwest::multipart::Part::bytes(png)
            .file_name(format!("{field}.png"))
            .mime_str("image/png")
            .map_err(|_| Fault::Unreadable("an upload this service could not frame"))?;
        let form = reqwest::multipart::Form::new()
            .text("action", action.to_string())
            .text("json", payload)
            .text("check", check)
            .part(field.to_string(), part);
        let text = self
            .client
            .post(self.auth_url())
            .multipart(form)
            .send()
            .await
            .map_err(|e| Fault::Unreachable(format!("{}: {e}", self.auth_url())))?
            .text()
            .await
            .map_err(|e| Fault::Unreachable(format!("{}: {e}", self.auth_url())))?;
        let answer: StatusAnswer = parse(&text)?;
        Ok(match answer.status.to_ascii_uppercase().as_str() {
            "OK" => "accepted",
            "SIZE" => "size",
            "TYPE" => "format",
            "HD" => "hd",
            _ => "refused",
        })
    }

    /// A page of their news archive, read off the site's own paginated index.
    ///
    /// Page one falls back to the dashboard's three entries where the index cannot be read at all,
    /// which is what the launcher used to do for itself. Past page one there is nothing to fall back
    /// to: a page beyond the end of the archive is empty on purpose.
    pub async fn news_page(&self, page: u32) -> Result<crate::site::Page, Fault> {
        let page = page.max(1);
        let url = format!("{}/index_page{page}", self.base);
        let read = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| Fault::Unreachable(format!("{url}: {e}")))
            .and_then(|response| {
                if response.status().is_success() {
                    Ok(response)
                } else {
                    Err(Fault::Unreachable(format!("{url}: {}", response.status())))
                }
            });
        match read {
            Ok(response) => {
                let html = response
                    .text()
                    .await
                    .map_err(|e| Fault::Unreachable(format!("{url}: {e}")))?;
                let parsed = crate::site::news(&html, &self.public, page);
                if !parsed.entries.is_empty() || page > 1 {
                    return Ok(parsed);
                }
                eprintln!("the news index parsed to nothing, their markup may have moved");
                self.news_floor(page).await
            }
            Err(fault) => {
                if page > 1 {
                    return Err(fault);
                }
                self.news_floor(page).await
            }
        }
    }

    /// The dashboard's own entries as one page with nothing after it.
    async fn news_floor(&self, page: u32) -> Result<crate::site::Page, Fault> {
        let entries = self
            .news()
            .await?
            .into_iter()
            .map(|entry| crate::site::Entry {
                id: entry.id,
                title: entry.title,
                views: entry.views,
                posted_at: entry.posted_at,
                image: Some(entry.image),
                thumbnail: Some(entry.thumbnail),
            })
            .collect();
        Ok(crate::site::Page {
            entries,
            page,
            total_pages: page,
            fallback: true,
        })
    }

    /// Where a player stands in a clan, off their public profile, and where their skin and cape are.
    ///
    /// The cape is an address and not a promise that one is there, the same as the skin: their site keeps
    /// the picture by name and answers 404 for a name with none. It is also not tied to the clan standing.
    /// A cape set while leading a clan stays at that address after the player leaves it.
    pub async fn player(&self, nick: &str) -> Result<crate::site::Player, Fault> {
        let url = format!("{}/player_{}", self.base, urlencode(nick));
        let html = self
            .client
            .get(&url)
            // Their site answers a plain client differently, and this is the agent the launcher used
            // to send from the player's own machine for the same page.
            .header("User-Agent", "Mozilla/5.0")
            .send()
            .await
            .map_err(unreachable_player)?
            .text()
            .await
            .map_err(unreachable_player)?;
        let name = urlencode(nick);
        Ok(crate::site::Player {
            role: crate::site::clan_role(&html, nick),
            skin: format!("{}/skins/{name}.png", self.public),
            cape: format!("{}/cloaks/{name}.png", self.public),
        })
    }

    /// Their dashboard call, which is gated on the launcher hash and refreshes it on UPDATE.
    async fn dashboard(&self) -> Result<LoaderAnswer, Fault> {
        let first: LoaderAnswer = self.post_loader().await?;
        if !first.status.eq_ignore_ascii_case("UPDATE") {
            return Ok(first);
        }
        if self.refresh_hash().await.is_none() {
            return Ok(first);
        }
        self.post_loader().await
    }

    async fn post_loader(&self) -> Result<LoaderAnswer, Fault> {
        let payload = ask(&LoaderAsk {
            version: theirs::MIMIC_VERSION,
            cheksum: self.hash.read().await.clone(),
            format: "jar",
            test_mode_key: "",
            debug: "false",
        })?;
        self.post_action("loader", &[("json", payload.as_str())])
            .await
    }

    /// Downloads the official launcher and hashes it, which is what their version gate reads.
    async fn refresh_hash(&self) -> Option<String> {
        loop {
            let seen = self.refreshes.load(Ordering::Relaxed);
            if seen >= MAX_HASH_REFRESHES {
                eprintln!("the launcher hash was refreshed {seen} times and is still refused");
                return None;
            }
            if self
                .refreshes
                .compare_exchange(seen, seen + 1, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                break;
            }
        }
        let url = format!("{}/downloads/smartycraft.jar", self.base);
        let bytes = self
            .client
            .get(&url)
            .send()
            .await
            .ok()?
            .bytes()
            .await
            .ok()?;
        // A jar is a zip, so a real download opens with the local-file-header magic. A captive portal
        // or an error page answers 200 with a body that would hash to a value nothing can accept.
        if bytes.len() < 4 || &bytes[..4] != b"PK\x03\x04" {
            eprintln!(
                "the official jar answered {} bytes that are not an archive",
                bytes.len()
            );
            return None;
        }
        let fresh = md5_hex(&bytes);
        *self.hash.write().await = fresh.clone();
        println!("launcher hash refreshed, {} bytes", bytes.len());
        Some(fresh)
    }

    async fn post_action<T: for<'de> Deserialize<'de>>(
        &self,
        action: &str,
        fields: &[(&str, &str)],
    ) -> Result<T, Fault> {
        let mut form: Vec<(&str, &str)> = vec![("action", action)];
        form.extend_from_slice(fields);
        let url = self.auth_url();
        let text = self
            .client
            .post(&url)
            .form(&form)
            .send()
            .await
            .map_err(|e| Fault::Unreachable(format!("{url}: {e}")))?
            .text()
            .await
            .map_err(|e| Fault::Unreachable(format!("{url}: {e}")))?;
        parse(&text)
    }

    /// The session out of a login answer, with the token their scheme derives.
    fn session_of(&self, answer: LoginAnswer, login: &str) -> Result<Session, Fault> {
        let uid = answer
            .uid
            .ok_or(Fault::Unreadable("a sign-in with no session id"))?;
        let encrypted = answer
            .session
            .ok_or(Fault::Unreadable("a sign-in with no session"))?;
        let token = game_token(&uid, &encrypted).ok_or(Fault::Unreadable(
            "a session that did not decrypt into a token",
        ))?;
        Ok(Session {
            player_name: answer
                .playername
                .ok_or(Fault::Unreadable("a sign-in with no player name"))?,
            uuid: answer
                .uuid
                .ok_or(Fault::Unreadable("a sign-in with no uuid"))?,
            token,
            uid,
            login: login.to_string(),
            hd: answer.hd != 0,
            money: answer.money,
            clan: answer.clan,
            cape: answer.cape,
            skin_changed_at: answer.skintime,
            cape_changed_at: answer.capetime,
            files: answer.client,
        })
    }
}

fn parse<T: for<'de> Deserialize<'de>>(text: &str) -> Result<T, Fault> {
    // They answer JSON under a text/html content type, so the body is read rather than the header.
    let body = text.trim();
    if !body.starts_with('{') {
        return Err(Fault::Unreadable("an answer that is not an object"));
    }
    serde_json::from_str(body)
        .map_err(|_| Fault::Unreadable("an answer in a shape this service does not know"))
}

/// What a join was answered with, or nothing where it is none of the answers they are known to give.
///
/// Measured, since the status is 200 for all of them: a profile for a session that stands, an error in
/// JSON for one that was ended, and bare words for one that never was. The id of that profile is not
/// the uuid a sign-in answers with, one account has two of them, so the two are not compared: a uuid
/// that is not the session's is refused with the bare words.
fn standing_in(text: &str) -> Option<Standing> {
    let text = text.trim();
    if text == "Bad UUID" {
        return Some(Standing::Over);
    }
    let answer: JoinAnswer = parse(text).ok()?;
    if answer.error.as_deref() == Some("Bad session") {
        return Some(Standing::Over);
    }
    let named = |value: &Option<String>| value.as_deref().is_some_and(|text| !text.is_empty());
    (answer.error.is_none() && named(&answer.id) && named(&answer.name)).then_some(Standing::Stands)
}

/// `MD5(timeBucket | uid | login | ...)`, their signature over a signed action.
fn signature(parts: &[&str]) -> String {
    md5_hex(parts.join("|").as_bytes())
}

/// Their ten-second window, which is also what keeps a signature from being replayed later.
fn bucket() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() / 10)
        .unwrap_or(0)
}

/// The token the game is handed: `MD5(MD5(decrypted) + its last three)`, where the session is
/// AES-128-ECB under the first sixteen characters of `MD5(uid + salt)`. Theirs, start to end.
fn game_token(uid: &str, session: &str) -> Option<String> {
    type Decryptor = ecb::Decryptor<aes::Aes128>;
    let key_hash = md5_hex(format!("{uid}{}", theirs::AUTH_SALT).as_bytes());
    let key = key_hash.get(..16)?.as_bytes();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(session)
        .ok()?;
    let decrypted = Decryptor::new_from_slice(key)
        .ok()?
        .decrypt_padded_vec_mut::<Pkcs7>(&bytes)
        .ok()?;
    let first = md5_hex(&decrypted);
    let tail = first.get(first.len().saturating_sub(3)..).unwrap_or("");
    Some(md5_hex(format!("{first}{tail}").as_bytes()))
}

/// An opaque value of ours, derived from whatever is handed in. Used for a continuation, which means
/// nothing upstream and lives for minutes.
pub fn opaque(seed: &str) -> String {
    md5_hex(seed.as_bytes())
}

/// What a later call on an account carries back: the session id and the login, together.
///
/// It is not encrypted and it is not a new secret. The session id is what every signed action
/// upstream is signed with, and the launcher held exactly that before this service existed, in its
/// vault, redacted from every log. Keeping it in the launcher's hands rather than in a table here is
/// what lets this service hold nothing about who is signed in: a restart of it costs nobody a
/// sign-in, and there is no list of players anywhere to read.
pub fn write_ticket(uid: &str, login: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("{uid}|{login}"))
}

/// The two values back out of a ticket, or nothing where it is not one.
pub fn read_ticket(ticket: &str) -> Option<(String, String)> {
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(ticket)
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (uid, login) = text.split_once('|')?;
    if uid.is_empty() || login.is_empty() {
        return None;
    }
    Some((uid.to_string(), login.to_string()))
}

/// A nick in an address. Their nicks are ASCII letters, digits and an underscore, so anything else
/// is escaped rather than trusted to pass through a path.
fn urlencode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn md5_hex(bytes: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What a request carries, as a JSON object.
///
/// **The order of the fields is part of the contract, and this is why these are structs rather than a
/// `json!` map.** Measured against the live API on 2026-12-08: `twoauth` sent as
/// `{"login":...,"code":...}` is answered `CODE`, the same call sent as `{"code":...,"login":...}` is
/// answered `ERROR` with the same uid, the same signature and the same second. Their handler reads
/// that body positionally, so an alphabetical map refuses before the code is ever looked at.
/// `serde_json::json!` builds a `BTreeMap`, which sorts, so it cannot be used for anything they read.
/// Serde emits a struct's fields in declaration order, and the order below is the official launcher's,
/// field for field.
fn ask<T: Serialize>(shape: &T) -> Result<String, Fault> {
    serde_json::to_string(shape)
        .map_err(|_| Fault::Unreadable("a request this service could not write"))
}

#[derive(Serialize)]
struct LoginAsk<'a> {
    session: String,
    login: &'a str,
    password: String,
    server: &'a str,
    mac: String,
    #[serde(rename = "osName")]
    os_name: &'a str,
    #[serde(rename = "osBitness")]
    os_bitness: u8,
    #[serde(rename = "javaVersion")]
    java_version: &'a str,
    #[serde(rename = "javaBitness")]
    java_bitness: u8,
    #[serde(rename = "javaHome")]
    java_home: &'a str,
    #[serde(rename = "classPath")]
    class_path: &'a str,
    #[serde(rename = "rtCheckSum")]
    rt_check_sum: &'a str,
}

#[derive(Serialize)]
struct TwoAuthAsk<'a> {
    login: &'a str,
    code: &'a str,
}

/// What a game sends as it joins a server.
#[derive(Serialize)]
struct JoinAsk<'a> {
    #[serde(rename = "accessToken")]
    token: &'a str,
    #[serde(rename = "selectedProfile")]
    uuid: &'a str,
    #[serde(rename = "serverId")]
    server: String,
}

#[derive(Serialize)]
struct UploadAsk<'a> {
    login: &'a str,
}

#[derive(Serialize)]
struct LoaderAsk<'a> {
    version: &'a str,
    /// Their spelling, which their backend expects exactly.
    cheksum: String,
    format: &'a str,
    #[serde(rename = "testModeKey")]
    test_mode_key: &'a str,
    debug: &'a str,
}

/// A random 32 hex characters, which is what their session field is on any launcher.
fn session_id() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    md5_hex(format!("{now}{:p}", &now as *const _).as_bytes())
}

/// A random MAC, as their own launcher sends one. The first byte is cleared of the multicast bit.
fn random_mac() -> String {
    let seed = md5_hex(session_id().as_bytes());
    let mut parts: Vec<String> = Vec::with_capacity(6);
    for i in 0..6 {
        let byte = u8::from_str_radix(&seed[i * 2..i * 2 + 2], 16).unwrap_or(0);
        parts.push(format!("{:02X}", if i == 0 { byte & 0xFE } else { byte }));
    }
    parts.join(":")
}

// ── Their shapes, read and then left behind ─────────────────────────────────────────────────────

#[derive(Deserialize)]
struct LoginAnswer {
    status: String,
    playername: Option<String>,
    uid: Option<String>,
    uuid: Option<String>,
    session: Option<String>,
    #[serde(default)]
    money: i64,
    #[serde(default)]
    hd: i64,
    clan: Option<String>,
    cape: Option<String>,
    #[serde(default)]
    skintime: i64,
    capetime: Option<i64>,
    client: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct StatusAnswer {
    status: String,
}

#[derive(Deserialize)]
struct JoinAnswer {
    id: Option<String>,
    name: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct LoaderAnswer {
    status: String,
    #[serde(default)]
    news: Vec<NewsAnswer>,
}

#[derive(Deserialize)]
struct NewsAnswer {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    image: String,
    #[serde(default)]
    date: i64,
    #[serde(default)]
    views: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a fault says is written to the journal, and the address of a player's page is their name.
    #[tokio::test]
    async fn a_player_page_out_of_reach_is_told_without_the_name() {
        let upstream = Upstream::new(
            "http://127.0.0.1:1".to_string(),
            "https://bridge.example".to_string(),
            std::time::Duration::from_secs(2),
        )
        .unwrap();

        let Err(Fault::Unreachable(said)) = upstream.player("SomebodyByName").await else {
            panic!("nothing listens there, so the page cannot be read");
        };
        assert!(
            !said.contains("SomebodyByName"),
            "the journal would keep: {said}"
        );
    }

    #[test]
    fn the_signature_is_md5_over_the_fields_joined_by_a_pipe() {
        // Independently derived rather than taken from the implementation: this is the one thing in
        // here that their server recomputes and compares, so a drift in field order or separator
        // breaks every signed action and nothing else would say so.
        let expected = md5_hex(b"17966456|a921e0ba|Steve|123456");
        assert_eq!(
            expected,
            signature(&["17966456", "a921e0ba", "Steve", "123456"])
        );
    }

    #[test]
    fn the_token_chain_is_what_their_launcher_derives() {
        // A session encrypted under the key their scheme derives, decrypted and chained back. The
        // fixture is built here with the same key so the test holds the chain rather than the cipher.
        let uid = "a921e0baf5d4c4454774b09586a32d94";
        let key_hash = md5_hex(format!("{uid}{}", theirs::AUTH_SALT).as_bytes());
        let key = &key_hash.as_bytes()[..16];
        type Encryptor = ecb::Encryptor<aes::Aes128>;
        use aes::cipher::BlockEncryptMut;
        let cipher = Encryptor::new_from_slice(key).unwrap();
        let encrypted = cipher.encrypt_padded_vec_mut::<Pkcs7>(b"the-session-bytes");
        let session = base64::engine::general_purpose::STANDARD.encode(&encrypted);

        let first = md5_hex(b"the-session-bytes");
        let tail = &first[first.len() - 3..];
        let expected = md5_hex(format!("{first}{tail}").as_bytes());

        assert_eq!(Some(expected), game_token(uid, &session));
    }

    #[test]
    fn a_session_that_does_not_decrypt_is_no_token_at_all() {
        assert_eq!(None, game_token("a921e0ba", "not base64 at all"));
        assert_eq!(None, game_token("a921e0ba", "AAAA"));
    }

    #[test]
    fn a_random_mac_is_six_bytes_and_never_multicast() {
        for _ in 0..16 {
            let mac = random_mac();
            let bytes: Vec<&str> = mac.split(':').collect();
            assert_eq!(6, bytes.len(), "{mac}");
            let first = u8::from_str_radix(bytes[0], 16).unwrap();
            assert_eq!(0, first & 1, "the multicast bit is set in {mac}");
        }
    }

    #[test]
    fn a_ticket_carries_the_two_values_and_nothing_else_reads_as_one() {
        let ticket = write_ticket("a921e0baf5d4c445", "Steve");
        assert_eq!(
            Some(("a921e0baf5d4c445".to_string(), "Steve".to_string())),
            read_ticket(&ticket)
        );
        assert_eq!(None, read_ticket("not base64"));
        assert_eq!(
            None,
            read_ticket(&write_ticket("", "Steve")),
            "half a ticket is no ticket"
        );
    }

    #[test]
    fn a_join_says_whether_the_session_stands_by_what_is_in_its_answer() {
        for (text, means) in [
            (
                r#"{"id":"1e86dc3ad14dc24f4706915bb7d8593a","name":"Steve"}"#,
                Some(Standing::Stands),
            ),
            (
                r#"{"error":"Bad session","errorMessage":"Bad session"}"#,
                Some(Standing::Over),
            ),
            ("Bad UUID\n", Some(Standing::Over)),
            // A request they could not read, a profile of nobody, a page in place of an answer.
            (r#"{"error":"Bad data","errorMessage":"Bad data"}"#, None),
            (r#"{"id":"","name":""}"#, None),
            ("{}", None),
            ("<html>Bad session</html>", None),
            ("", None),
        ] {
            assert_eq!(means, standing_in(text), "{text}");
        }
    }

    #[test]
    fn an_answer_that_is_not_an_object_is_unreadable_rather_than_empty() {
        // Their site answers a maintenance page with a 200, so the body decides and not the status.
        assert!(matches!(
            parse::<StatusAnswer>("<html>maintenance</html>"),
            Err(Fault::Unreadable(_))
        ));
        assert!(matches!(
            parse::<StatusAnswer>(""),
            Err(Fault::Unreadable(_))
        ));
        assert!(parse::<StatusAnswer>(r#"{"status":"OK"}"#).is_ok());
    }
}
