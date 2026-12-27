//! The HTTP half's own surface: what a launcher asks of this service, in shapes of ours.
//!
//! Six calls, and none of SmartyCraft's wire format in any of them. A sign-in answers one of three
//! states rather than a status string to switch on, a second factor carries a continuation that means
//! nothing upstream, and a failure of theirs is `503` with the call named and no body echoed.
//!
//! nginx is the only thing that reaches this port, which is why the request reading below is as small
//! as it is: one request per connection, a content length or nothing, and a refusal for anything with
//! a transfer encoding. Nothing is pipelined, so two requests can never be framed into one, which is
//! the failure that would matter on a call carrying a password.
//!
//! What is held, and it is the whole of it: a sign-in that demanded a code keeps the session that code
//! unlocks, in memory, against a continuation, for [PENDING_SECONDS]. Nothing is written down.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

use crate::smartycraft::{CodeCheck, Fault, Session, SignIn, Standing, Upstream};

/// How long a demanded code has to arrive before the sign-in behind it is let go of.
const PENDING_SECONDS: u64 = 300;

/// How often what has waited longer than that is looked for.
const SWEEP_EVERY: Duration = Duration::from_secs(10);

/// The most a request head may be. nginx caps the body itself; this caps the lines before it.
const MAX_HEAD: usize = 8 * 1024;

/// The most a body may be. A skin is two kilobytes and nginx is configured at a megabyte.
const MAX_BODY: usize = 1024 * 1024;

/// Sign-ins waiting for a code, by continuation.
pub struct Pending {
    held: Mutex<HashMap<String, (Session, Instant)>>,
    minted: AtomicU64,
}

impl Pending {
    pub fn new() -> Pending {
        Pending {
            held: Mutex::new(HashMap::new()),
            minted: AtomicU64::new(0),
        }
    }

    /// Holds [session] and answers the continuation it is held against.
    async fn hold(&self, session: Session) -> String {
        let continuation = self.mint();
        self.held
            .lock()
            .await
            .insert(continuation.clone(), (session, Instant::now()));
        continuation
    }

    /// Lets go of every sign-in that has waited [allowed]. A clock calls it, since a sign-in nobody
    /// comes back to is ended by no call.
    async fn sweep(&self, allowed: Duration) {
        self.held
            .lock()
            .await
            .retain(|_, (_, since)| since.elapsed() < allowed);
    }

    /// What is held under [continuation], without letting go of it.
    ///
    /// Reading rather than taking is what lets a wrong code be typed again. The sign-in is let go of
    /// by [done] once the code is answered, and only for an answer that ends the flow: a wrong code
    /// does not end it, and holding on is what the person needs to try again. The earlier shape took
    /// the sign-in before the code was checked, on the reading that a wrong code retires the session
    /// their side. That was never measured, and what WAS measured is narrower: a second `login`
    /// retires it. So a wrong code now costs nothing but the attempt.
    async fn peek(&self, continuation: &str) -> Option<Session> {
        let held = self.held.lock().await;
        let (session, since) = held.get(continuation)?;
        if Instant::now().duration_since(*since) >= Duration::from_secs(PENDING_SECONDS) {
            return None;
        }
        Some(session.clone())
    }

    /// Lets go of a sign-in whose flow has ended, either way.
    async fn done(&self, continuation: &str) {
        self.held.lock().await.remove(continuation);
    }

    fn mint(&self) -> String {
        let count = self.minted.fetch_add(1, Ordering::Relaxed);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        crate::smartycraft::opaque(&format!("{now}:{count}"))
    }
}

/// Answers the surface until the process ends.
pub async fn serve(listener: TcpListener, upstream: Arc<Upstream>, pending: Arc<Pending>) {
    let swept = Arc::clone(&pending);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP_EVERY);
        loop {
            tick.tick().await;
            swept.sweep(Duration::from_secs(PENDING_SECONDS)).await;
        }
    });
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let upstream = Arc::clone(&upstream);
        let pending = Arc::clone(&pending);
        tokio::spawn(async move {
            if let Err(reason) = answer(stream, upstream, pending).await {
                // The call, never the caller and never a body.
                eprintln!("api: {reason}");
            }
        });
    }
}

async fn answer(
    stream: TcpStream,
    upstream: Arc<Upstream>,
    pending: Arc<Pending>,
) -> Result<(), String> {
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    let request = match Request::read(&mut read).await {
        Ok(request) => request,
        Err(refusal) => {
            send(
                &mut write,
                400,
                &serde_json::json!({ "state": "refused", "reason": "malformed" }),
            )
            .await?;
            return Err(refusal);
        }
    };

    let (status, body) = route(&request, &upstream, &pending).await;
    send(&mut write, status, &body).await
}

async fn route(
    request: &Request,
    upstream: &Upstream,
    pending: &Pending,
) -> (u16, serde_json::Value) {
    match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/v1/session") => match serde_json::from_slice::<SignInAsk>(&request.body) {
            Ok(ask) => match upstream.sign_in(&ask.login, &ask.password).await {
                Ok(SignIn::Done(session)) => (200, signed_in(&session)),
                Ok(SignIn::NeedsCode(session)) => {
                    let continuation = pending.hold(session).await;
                    (
                        200,
                        serde_json::json!({ "state": "needs-code", "continuation": continuation }),
                    )
                }
                Ok(SignIn::Refused(reason)) => (200, refused(reason)),
                Err(fault) => faulted("the sign-in", fault),
            },
            Err(_) => (400, refused("malformed")),
        },

        ("POST", "/v1/session/code") => match serde_json::from_slice::<CodeAsk>(&request.body) {
            Ok(ask) => {
                // Three outcomes, three reasons. They used to be one, `code`, so a person was told
                // their code was wrong when the flow had died and no code could have worked, and the
                // launcher's own branch for "sign in again" was never reached.
                let Some(session) = pending.peek(&ask.continuation).await else {
                    eprintln!("a code arrived for a sign-in that is not held any more");
                    return (200, refused("expired"));
                };
                match upstream
                    .confirm_code(&session.uid, &session.login, &ask.code)
                    .await
                {
                    Ok(CodeCheck::Taken) => {
                        pending.done(&ask.continuation).await;
                        eprintln!("a second factor was confirmed");
                        (200, signed_in(&session))
                    }
                    // Held on to: the next code typed against the same continuation is tried.
                    Ok(CodeCheck::Wrong) => {
                        eprintln!("a second factor was answered with the wrong code");
                        (200, refused("code"))
                    }
                    Ok(CodeCheck::Expired) => {
                        pending.done(&ask.continuation).await;
                        eprintln!("a second factor died upstream and wants a fresh sign-in");
                        (200, refused("expired"))
                    }
                    Err(fault) => {
                        pending.done(&ask.continuation).await;
                        faulted("the code", fault)
                    }
                }
            }
            Err(_) => (400, refused("malformed")),
        },

        // Whether a session somebody holds still opens a server. Another sign-in would answer that by
        // ending it, so a client asks here first and signs in only where it is over.
        ("POST", "/v1/session/check") => match serde_json::from_slice::<CheckAsk>(&request.body) {
            Ok(ask) => match upstream.standing(&ask.token, &ask.uuid).await {
                Ok(Standing::Stands) => (200, serde_json::json!({ "state": "stands" })),
                Ok(Standing::Over) => (200, serde_json::json!({ "state": "over" })),
                Err(fault) => faulted("the check of a session", fault),
            },
            Err(_) => (400, refused("malformed")),
        },

        // A page of the archive, the dashboard's own entries standing in for the first one where
        // their index cannot be read. The launcher asked their site for this itself until now, which
        // is one more thing a player who cannot reach them simply did not have.
        ("GET", "/v1/news") => match upstream
            .news_page(request.number("page").unwrap_or(1))
            .await
        {
            Ok(page) => (200, news(&page)),
            Err(fault) => faulted("the news", fault),
        },

        ("GET", path) if path.starts_with("/v1/player/") => {
            let nick = path.trim_start_matches("/v1/player/");
            if nick.is_empty() || nick.contains('/') {
                return (
                    404,
                    serde_json::json!({ "state": "refused", "reason": "no such player" }),
                );
            }
            match upstream.player(nick).await {
                Ok(player) => (
                    200,
                    serde_json::json!({
                        "clanRole": match player.role {
                            crate::site::ClanRole::Leader => "leader",
                            crate::site::ClanRole::NotLeader => "member",
                            crate::site::ClanRole::NoClan => "none",
                            crate::site::ClanRole::Unknown => "unknown",
                        },
                        "skin": player.skin,
                        "cape": player.cape,
                    }),
                ),
                Err(fault) => faulted("the player page", fault),
            }
        }

        ("PUT", "/v1/player/skin") => upload(request, upstream, false).await,
        ("PUT", "/v1/player/cape") => upload(request, upstream, true).await,

        _ => (
            404,
            serde_json::json!({ "state": "refused", "reason": "no such call" }),
        ),
    }
}

/// A picture, on the account the ticket names.
async fn upload(request: &Request, upstream: &Upstream, cape: bool) -> (u16, serde_json::Value) {
    let Some(ticket) = request.bearer() else {
        return (401, refused("no ticket"));
    };
    let Some((uid, login)) = crate::smartycraft::read_ticket(&ticket) else {
        return (401, refused("no ticket"));
    };
    if request.body.is_empty() {
        return (400, refused("format"));
    }
    match upstream
        .put_picture(&uid, &login, cape, request.body.clone())
        .await
    {
        Ok("accepted") => (200, serde_json::json!({ "state": "accepted" })),
        Ok(reason) => (200, refused(reason)),
        Err(fault) => faulted("the upload", fault),
    }
}

fn signed_in(session: &Session) -> serde_json::Value {
    serde_json::json!({
        "state": "signed-in",
        "session": {
            "playerName": session.player_name,
            "uuid": session.uuid,
            "token": session.token,
            "ticket": crate::smartycraft::write_ticket(&session.uid, &session.login),
            "hd": session.hd,
            "money": session.money,
            "clan": session.clan,
            "cape": session.cape,
            "skinChangedAt": session.skin_changed_at,
            "capeChangedAt": session.cape_changed_at,
            "files": session.files,
        }
    })
}

fn news(page: &crate::site::Page) -> serde_json::Value {
    serde_json::json!({
        "page": page.page,
        "totalPages": page.total_pages,
        "fallback": page.fallback,
        "entries": page
            .entries
            .iter()
            .map(|entry| serde_json::json!({
                "id": entry.id,
                "title": entry.title,
                "views": entry.views,
                "postedAt": entry.posted_at,
                "image": entry.image,
                "thumbnail": entry.thumbnail,
            }))
            .collect::<Vec<_>>()
    })
}

fn refused(reason: &str) -> serde_json::Value {
    serde_json::json!({ "state": "refused", "reason": reason })
}

/// Their side answered something this service could not read, which is a deploy here to repair.
fn faulted(call: &str, fault: Fault) -> (u16, serde_json::Value) {
    match fault {
        Fault::Unreachable(where_) => {
            eprintln!("upstream unreachable for {call}: {where_}");
            (
                503,
                serde_json::json!({ "state": "upstream-unreadable", "detail": call }),
            )
        }
        Fault::Unreadable(what) => {
            eprintln!("upstream unreadable for {call}: {what}");
            (
                503,
                serde_json::json!({ "state": "upstream-unreadable", "detail": call }),
            )
        }
    }
}

async fn send<W: AsyncWriteExt + Unpin>(
    write: &mut W,
    status: u16,
    body: &serde_json::Value,
) -> Result<(), String> {
    let body = body.to_string();
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reason(status),
        body.len(),
    );
    write
        .write_all(head.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    write
        .write_all(body.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let _ = write.shutdown().await;
    Ok(())
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// One request, as much of one as this needs: what was asked, where, who with, and the body.
struct Request {
    method: String,
    path: String,
    query: String,
    authorization: Option<String>,
    body: Vec<u8>,
}

impl Request {
    /// One value out of the query, where it is there and reads as a number.
    fn number(&self, name: &str) -> Option<u32> {
        self.query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value.parse().ok())
    }

    fn bearer(&self) -> Option<String> {
        self.authorization
            .as_ref()?
            .strip_prefix("Bearer ")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    }

    async fn read(read: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) -> Result<Request, String> {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() >= MAX_HEAD {
                return Err("a request head past the limit".to_string());
            }
            let read_bytes = read.read(&mut byte).await.map_err(|e| e.to_string())?;
            if read_bytes == 0 {
                return Err("a request that ended inside its head".to_string());
            }
            head.push(byte[0]);
        }
        let head =
            String::from_utf8(head).map_err(|_| "a request head that is not text".to_string())?;
        let mut lines = head.lines();
        let start = lines.next().ok_or("a request with no start line")?;
        let mut parts = start.split(' ');
        let method = parts
            .next()
            .ok_or("a start line with no method")?
            .to_string();
        let target = parts.next().ok_or("a start line with no target")?;

        let mut length = 0usize;
        let mut authorization = None;
        for line in lines {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            match name.as_str() {
                // Refused rather than handled: nginx sends a length, and a body framed any other way
                // on this port is something nobody here put there.
                "transfer-encoding" => return Err("a request with a transfer encoding".to_string()),
                "content-length" => {
                    length = value
                        .parse()
                        .map_err(|_| "a content length that is not a number")?
                }
                "authorization" => authorization = Some(value.to_string()),
                _ => {}
            }
        }
        if length > MAX_BODY {
            return Err(format!("a body of {length} bytes"));
        }
        let mut body = vec![0u8; length];
        if length > 0 {
            read.read_exact(&mut body)
                .await
                .map_err(|e| e.to_string())?;
        }

        // A path is compared whole, so the query is kept beside it rather than left on the end of it.
        let (path, query) = match target.split_once('?') {
            Some((path, query)) => (path.to_string(), query.to_string()),
            None => (target.to_string(), String::new()),
        };
        Ok(Request {
            method,
            path,
            query,
            authorization,
            body,
        })
    }
}

#[derive(Deserialize)]
struct SignInAsk {
    login: String,
    password: String,
}

#[derive(Deserialize)]
struct CheckAsk {
    token: String,
    uuid: String,
}

#[derive(Deserialize)]
struct CodeAsk {
    continuation: String,
    code: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(uid: &str) -> Session {
        Session {
            player_name: "Steve".to_string(),
            uuid: "1e86dc3a".to_string(),
            token: "game-token".to_string(),
            uid: uid.to_string(),
            login: "Steve".to_string(),
            hd: true,
            money: 0,
            clan: None,
            cape: None,
            skin_changed_at: 0,
            cape_changed_at: None,
            files: None,
        }
    }

    #[tokio::test]
    async fn a_held_sign_in_is_read_again_until_its_flow_ends() {
        let pending = Pending::new();
        let continuation = pending.hold(session("uid-1")).await;

        assert!(
            pending.peek(&continuation).await.is_some(),
            "the code arrived and the sign-in was there"
        );
        assert!(
            pending.peek(&continuation).await.is_some(),
            "a wrong code leaves it to be tried again, which is the whole point"
        );
        pending.done(&continuation).await;
        assert!(
            pending.peek(&continuation).await.is_none(),
            "and once the flow ends it is gone"
        );
    }

    #[tokio::test]
    async fn two_sign_ins_waiting_at_once_do_not_answer_each_other() {
        let pending = Pending::new();
        let first = pending.hold(session("uid-1")).await;
        let second = pending.hold(session("uid-2")).await;

        assert_ne!(first, second, "a continuation is minted per sign-in");
        assert_eq!("uid-2", pending.peek(&second).await.unwrap().uid);
        assert_eq!("uid-1", pending.peek(&first).await.unwrap().uid);
        pending.done(&second).await;
        assert!(
            pending.peek(&first).await.is_some(),
            "ending one flow leaves the other waiting"
        );
    }

    #[tokio::test]
    async fn a_sign_in_nobody_came_back_to_is_let_go_of_by_the_clock() {
        let pending = Pending::new();
        let continuation = pending.hold(session("uid-1")).await;

        pending.sweep(Duration::from_secs(PENDING_SECONDS)).await;
        assert!(
            pending.peek(&continuation).await.is_some(),
            "one still in its time waits on"
        );
        pending.sweep(Duration::ZERO).await;
        assert!(
            pending.held.lock().await.is_empty(),
            "one past it is out of memory and not only out of reach"
        );
    }

    #[tokio::test]
    async fn a_continuation_nobody_minted_is_not_a_sign_in() {
        let pending = Pending::new();
        assert!(pending.peek("invented").await.is_none());
    }

    /// The body is framed by its length and nothing else, which is what makes two requests on one
    /// connection impossible. A password is in one of these bodies.
    #[tokio::test]
    async fn a_request_is_read_by_its_length_and_a_transfer_encoding_is_refused() {
        async fn read_through(raw: &[u8]) -> Result<Request, String> {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = listener.local_addr().unwrap();
            let raw = raw.to_vec();
            tokio::spawn(async move {
                let mut client = TcpStream::connect(at).await.unwrap();
                client.write_all(&raw).await.unwrap();
                let _ = client.shutdown().await;
            });
            let (stream, _) = listener.accept().await.unwrap();
            let (read, _write) = stream.into_split();
            Request::read(&mut BufReader::new(read)).await
        }

        let good = read_through(
            b"POST /v1/session?ignored=1 HTTP/1.1\r\nContent-Length: 4\r\nAuthorization: Bearer tok\r\n\r\nbody",
        )
        .await
        .unwrap();
        assert_eq!("POST", good.method);
        assert_eq!(
            "/v1/session", good.path,
            "the query is cut off rather than compared"
        );
        assert_eq!(b"body".to_vec(), good.body);
        assert_eq!(Some("tok".to_string()), good.bearer());

        let chunked = read_through(
            b"POST /v1/session HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        )
        .await;
        assert!(
            chunked.is_err(),
            "a chunked body must be refused, not framed"
        );
    }
}
