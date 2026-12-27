//! Carries a Minecraft connection to a SmartyCraft server for a player whose provider does not
//! route to it.
//!
//! One listener per server, on the port that server answers on, so the address a player keeps is
//! the real one with the host swapped. The bridge reads the first packet to put the server's own
//! name back in it and copies every byte after that without looking. A route may ask for the
//! datagrams on its port as well, which is where a voice chat speaks.
//!
//! It keeps nothing. No connection is recorded, no address is written down, and the only lines it
//! prints are about itself: a listener that came up, and an upstream that would not answer.

mod api;
mod datagram;
mod protocol;
mod site;
mod smartycraft;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::timeout;

/// What the bridge carries, read from a file so a server can be added or moved without a release.
#[derive(Deserialize)]
struct Config {
    /// The address the listeners bind to. All of them, since a route names only its port.
    #[serde(default = "default_bind")]
    bind: String,
    /// The port the HTTP surface answers on, always on the loopback: nginx holds the certificate and
    /// is the only thing that reaches it. A password crosses this port, so it is never bound wider.
    #[serde(default = "default_api_port")]
    api_port: u16,
    /// Where SmartyCraft answers. A staging one is named here rather than compiled in.
    #[serde(default = "default_upstream")]
    upstream: String,
    /// This service's own public address, which every picture a launcher is handed is built against:
    /// the host their markup names is the one a player cannot reach.
    #[serde(default = "default_public")]
    public: String,
    /// How long one call upstream has before it is given up on.
    #[serde(default = "default_upstream_timeout_ms")]
    upstream_timeout_ms: u64,
    /// How long a connection has to send its handshake before it is dropped. A client that opens a
    /// socket and says nothing otherwise holds a route open for as long as it likes.
    #[serde(default = "default_handshake_ms")]
    handshake_timeout_ms: u64,
    routes: Vec<Route>,
}

#[derive(Deserialize, Clone)]
struct Route {
    /// The port this bridge answers on, which is the port the server itself answers on, so the
    /// player's address keeps its port and changes only its host.
    listen_port: u16,
    /// The server as `host:port`.
    upstream: String,
    /// Whether the game is carried on this port. A voice chat on a port of its own has no game there.
    #[serde(default = "yes")]
    tcp: bool,
    /// Whether datagrams are carried on this port. Asked for by the route, since a server without a
    /// voice chat has nothing listening there.
    #[serde(default)]
    udp: bool,
}

fn yes() -> bool {
    true
}

fn default_bind() -> String {
    "0.0.0.0".to_string()
}

fn default_handshake_ms() -> u64 {
    5_000
}

fn default_api_port() -> u16 {
    8787
}

fn default_upstream() -> String {
    "https://www.smartycraft.ru".to_string()
}

fn default_public() -> String {
    "https://smartycraft-api-bridge.hivens.dev".to_string()
}

fn default_upstream_timeout_ms() -> u64 {
    30_000
}

/// Split once at load, so a malformed target is a startup failure and never a failed connection.
#[derive(Clone)]
struct Target {
    host: String,
    port: u16,
    address: String,
}

impl Target {
    fn parse(upstream: &str) -> Option<Target> {
        let (host, port) = upstream.rsplit_once(':')?;
        if host.is_empty() {
            return None;
        }
        Some(Target {
            host: host.to_string(),
            port: port.parse().ok()?,
            address: upstream.to_string(),
        })
    }
}

/// What the bridge says about itself. Counted rather than logged per connection, because a line
/// per player would be a record of who played and when, which this does not keep.
#[derive(Default)]
struct Counts {
    refused: AtomicU64,
    carried: AtomicU64,
}

#[tokio::main]
async fn main() -> ExitCode {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/etc/smartycraft-api-bridge/config.json".to_string());
    let config: Config = match std::fs::read(&path)
        .map_err(|e| e.to_string())
        .and_then(|raw| serde_json::from_slice(&raw).map_err(|e| e.to_string()))
    {
        Ok(config) => config,
        Err(reason) => {
            eprintln!("config {path} could not be read: {reason}");
            return ExitCode::FAILURE;
        }
    };
    if config.routes.is_empty() {
        eprintln!("config {path} names no routes, so there is nothing to carry");
        return ExitCode::FAILURE;
    }

    // The HTTP surface, on the loopback. Nothing of SmartyCraft's protocol is spoken anywhere but
    // here, which is the whole point: a launcher asks these five calls and performs no ritual.
    let upstream = match smartycraft::Upstream::new(
        config.upstream.clone(),
        config.public.clone(),
        Duration::from_millis(config.upstream_timeout_ms),
    ) {
        Ok(upstream) => Arc::new(upstream),
        Err(reason) => {
            eprintln!("the upstream client could not be built: {reason}");
            return ExitCode::FAILURE;
        }
    };
    let api_at = format!("127.0.0.1:{}", config.api_port);
    let api = match TcpListener::bind(&api_at).await {
        Ok(listener) => listener,
        Err(reason) => {
            eprintln!("could not listen on {api_at}: {reason}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "answering the api on {api_at}, upstream {}",
        config.upstream
    );
    let surface = tokio::spawn(api::serve(api, upstream, Arc::new(api::Pending::new())));

    let mut targets: HashMap<u16, (Target, bool, bool)> = HashMap::new();
    for route in &config.routes {
        let Some(target) = Target::parse(&route.upstream) else {
            eprintln!(
                "route on port {} names {} which is not host:port",
                route.listen_port, route.upstream
            );
            return ExitCode::FAILURE;
        };
        if !route.tcp && !route.udp {
            eprintln!(
                "route on port {} carries neither tcp nor udp",
                route.listen_port
            );
            return ExitCode::FAILURE;
        }
        if targets
            .insert(route.listen_port, (target, route.tcp, route.udp))
            .is_some()
        {
            eprintln!("port {} is named by two routes", route.listen_port);
            return ExitCode::FAILURE;
        }
    }

    let counts = Arc::new(Counts::default());
    let handshake = Duration::from_millis(config.handshake_timeout_ms);
    let mut listeners = Vec::new();
    for (port, (target, tcp, udp)) in targets {
        // The address and the port are put together as values rather than as text, so `bind` may be
        // an IPv6 address. Written as a string it could not: `::` and a port join into `::25566`,
        // which is not an address at all, and the listener would have been refused with that as the
        // reason. On this kernel `::` carries IPv4 as well (net.ipv6.bindv6only is 0), so one
        // listener serves both and nobody has to be chosen over the other.
        let address: IpAddr = match config.bind.parse() {
            Ok(address) => address,
            Err(reason) => {
                eprintln!("{} is not an address to listen on: {reason}", config.bind);
                return ExitCode::FAILURE;
            }
        };
        let bound = SocketAddr::new(address, port);
        if tcp {
            let listener = match TcpListener::bind(bound).await {
                Ok(listener) => listener,
                Err(reason) => {
                    eprintln!("could not listen on {bound}: {reason}");
                    return ExitCode::FAILURE;
                }
            };
            println!("carrying {bound} to {}", target.address);
            listeners.push(tokio::spawn(serve(
                listener,
                target.clone(),
                handshake,
                Arc::clone(&counts),
            )));
        }
        if udp {
            let datagrams = match UdpSocket::bind(bound).await {
                Ok(datagrams) => datagrams,
                Err(reason) => {
                    eprintln!("could not listen on {bound} over udp: {reason}");
                    return ExitCode::FAILURE;
                }
            };
            println!("carrying {bound} over udp to {}", target.address);
            listeners.push(tokio::spawn(datagram::serve(
                datagrams,
                target,
                datagram::Limits::default(),
            )));
        }
    }

    let _ = tokio::signal::ctrl_c().await;
    println!(
        "stopping, {} connections carried and {} upstream refusals",
        counts.carried.load(Ordering::Relaxed),
        counts.refused.load(Ordering::Relaxed),
    );
    surface.abort();
    for listener in listeners {
        listener.abort();
    }
    ExitCode::SUCCESS
}

async fn serve(listener: TcpListener, target: Target, handshake: Duration, counts: Arc<Counts>) {
    loop {
        let Ok((client, _)) = listener.accept().await else {
            // An accept that fails is about this process or the machine, never about the client
            // that is not there yet, so the loop goes on.
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let target = target.clone();
        let counts = Arc::clone(&counts);
        tokio::spawn(async move {
            if let Err(reason) = carry(client, &target, handshake, &counts).await {
                // No client address here on purpose. What is useful is which server would not take
                // the connection, and that is what the person running the bridge needs to see.
                eprintln!("{}: {reason}", target.address);
            }
        });
    }
}

async fn carry(
    client: TcpStream,
    target: &Target,
    handshake: Duration,
    counts: &Counts,
) -> Result<(), String> {
    let _ = client.set_nodelay(true);
    let (client_read, mut client_write) = client.into_split();
    let mut client_read = BufReader::new(client_read);

    // The first packet, and the only one read. Anything that arrived behind it stays in this
    // buffer and goes on with the rest of the stream.
    let opening = timeout(handshake, read_opening(&mut client_read, target))
        .await
        .map_err(|_| "a connection sent no handshake".to_string())??;

    let upstream = connect(target).await.map_err(|reason| {
        counts.refused.fetch_add(1, Ordering::Relaxed);
        format!("will not take connections: {reason}")
    })?;
    let _ = upstream.set_nodelay(true);
    let (mut upstream_read, mut upstream_write) = upstream.into_split();

    upstream_write
        .write_all(&opening)
        .await
        .map_err(|reason| format!("closed while the handshake was sent: {reason}"))?;
    counts.carried.fetch_add(1, Ordering::Relaxed);

    // From here the bridge is a pipe. The encryption that follows is agreed between the two ends
    // and means nothing to anything in between.
    let up = async {
        let _ = tokio::io::copy(&mut client_read, &mut upstream_write).await;
        let _ = upstream_write.shutdown().await;
    };
    let down = async {
        let _ = tokio::io::copy(&mut upstream_read, &mut client_write).await;
        let _ = client_write.shutdown().await;
    };
    tokio::join!(up, down);
    Ok(())
}

/// How long one address of a server has to accept before the next one is tried.
///
/// A server may answer on one family and drop the other without refusing it: 25672 takes IPv4 and
/// lets an IPv6 SYN go unanswered. Tried in turn with nothing but the kernel's own limit, the IPv6
/// address held a connection for two minutes, longer than a game client waits.
const CONNECT_PER_ADDRESS: Duration = Duration::from_secs(3);

/// How long the last address has, with no other left to give way to. The kernel sends a lost SYN
/// again after one, three and seven seconds, so a path that loses two of them still connects in
/// this, where the per-address limit would have given it up.
const CONNECT_LAST_ADDRESS: Duration = Duration::from_secs(15);

async fn connect(target: &Target) -> Result<TcpStream, String> {
    let addresses = tokio::net::lookup_host((target.host.as_str(), target.port))
        .await
        .map_err(|reason| format!("the name does not resolve: {reason}"))?;
    connect_any(addresses, CONNECT_PER_ADDRESS, CONNECT_LAST_ADDRESS).await
}

/// The first of `addresses` that accepts, in the resolver's order: within `each` while another
/// address is left to try, within `last_one` for the last.
async fn connect_any(
    addresses: impl IntoIterator<Item = SocketAddr>,
    each: Duration,
    last_one: Duration,
) -> Result<TcpStream, String> {
    let addresses: Vec<SocketAddr> = addresses.into_iter().collect();
    let mut last = "the name resolves to no address".to_string();
    for (index, address) in addresses.iter().enumerate() {
        let limit = if index + 1 == addresses.len() {
            last_one
        } else {
            each
        };
        match timeout(limit, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(reason)) => last = format!("{address}: {reason}"),
            Err(_) => last = format!("{address}: no answer in {} ms", limit.as_millis()),
        }
    }
    Err(last)
}

/// The bytes to send upstream first: the handshake with the server's own name in it, or nothing
/// where the opening is not a handshake at all.
///
/// Nothing means nothing was consumed. A client from before the protocol carried a handshake opens
/// with 0xFE, and the peek below leaves it where it is, so the copy that follows carries it along
/// with the rest. That costs the address swap and keeps the connection, which is the right way
/// round for an opening this does not understand.
async fn read_opening(
    client: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    target: &Target,
) -> Result<Vec<u8>, String> {
    let first = {
        let peeked = client
            .fill_buf()
            .await
            .map_err(|reason| format!("a connection could not be read: {reason}"))?;
        *peeked
            .first()
            .ok_or_else(|| "a connection closed before it said anything".to_string())?
    };
    if first == 0xFE {
        return Ok(Vec::new());
    }

    let mut length_bytes = Vec::new();
    let length = loop {
        if length_bytes.len() == 5 {
            return Err("a connection opened with a length that never ended".to_string());
        }
        let byte = client
            .read_u8()
            .await
            .map_err(|reason| format!("a connection could not be read: {reason}"))?;
        length_bytes.push(byte);
        if let Some((length, _)) = protocol::read_varint(&length_bytes, 0) {
            break length;
        }
    };
    let length = usize::try_from(length)
        .map_err(|_| "a connection asked for a packet of no size".to_string())?;
    if length == 0 || length > protocol::MAX_PACKET {
        return Err(format!("a connection asked for a packet of {length} bytes"));
    }

    let mut body = vec![0u8; length];
    client
        .read_exact(&mut body)
        .await
        .map_err(|reason| format!("a connection closed inside its first packet: {reason}"))?;
    // A packet that is the right shape but not a handshake is forwarded as it came. The bridge
    // has already consumed it by here, so it cannot be left to the copy the way 0xFE is.
    let body = protocol::rewrite(&body, &target.host, target.port).unwrap_or(body);
    Ok(protocol::framed(&body))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server that takes one connection, keeps what it was told first, and answers.
    async fn upstream(reply: &'static [u8]) -> (u16, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut seen = vec![0u8; 64];
            let read = stream.read(&mut seen).await.unwrap();
            seen.truncate(read);
            stream.write_all(reply).await.unwrap();
            let _ = stream.shutdown().await;
            seen
        });
        (port, handle)
    }

    fn handshake(address: &str, port: u16) -> Vec<u8> {
        let mut body = Vec::new();
        protocol::write_varint(&mut body, 0);
        protocol::write_varint(&mut body, 767);
        protocol::write_varint(&mut body, address.len() as i32);
        body.extend_from_slice(address.as_bytes());
        body.extend_from_slice(&port.to_be_bytes());
        protocol::write_varint(&mut body, 2);
        protocol::framed(&body)
    }

    async fn through_bridge(opening: &[u8], host: &str) -> (Vec<u8>, Vec<u8>) {
        let (port, server) = upstream(b"answered").await;
        let target = Target {
            host: host.to_string(),
            port,
            address: format!("{host}:{port}"),
        };
        let bridge = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = bridge.local_addr().unwrap();
        let counts = Arc::new(Counts::default());
        tokio::spawn(serve(bridge, target, Duration::from_secs(5), counts));

        let mut client = TcpStream::connect(at).await.unwrap();
        client.write_all(opening).await.unwrap();
        let mut answer = Vec::new();
        client.read_to_end(&mut answer).await.unwrap();
        (server.await.unwrap(), answer)
    }

    #[tokio::test]
    async fn the_server_is_told_its_own_name_and_the_answer_comes_back() {
        // 127.0.0.1 because the test's upstream is local, and the swap is what is under test.
        let (seen, answer) = through_bridge(
            &handshake("smartycraft-api-bridge.hivens.dev", 25565),
            "127.0.0.1",
        )
        .await;
        let (length, taken) = protocol::read_varint(&seen, 0).unwrap();
        let read = protocol::parse(&seen[taken..taken + length as usize]).unwrap();
        assert_eq!(read.address, "127.0.0.1");
        assert_eq!(read.next_state, 2);
        assert_eq!(answer, b"answered");
    }

    #[tokio::test]
    async fn what_follows_the_handshake_in_the_same_write_is_carried() {
        let mut opening = handshake("smartycraft-api-bridge.hivens.dev", 25565);
        opening.extend_from_slice(b"login packet");
        let (seen, _) = through_bridge(&opening, "127.0.0.1").await;
        assert!(
            seen.ends_with(b"login packet"),
            "the second packet did not arrive: {seen:?}"
        );
    }

    #[tokio::test]
    async fn an_opening_that_is_not_a_handshake_is_carried_untouched() {
        let (seen, answer) = through_bridge(&[0xFE, 0x01], "127.0.0.1").await;
        assert_eq!(seen, vec![0xFE, 0x01]);
        assert_eq!(answer, b"answered");
    }

    #[tokio::test]
    async fn a_connection_that_says_nothing_is_dropped_rather_than_held() {
        let (port, _server) = upstream(b"").await;
        let target = Target {
            host: "127.0.0.1".to_string(),
            port,
            address: format!("127.0.0.1:{port}"),
        };
        let bridge = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = bridge.local_addr().unwrap();
        tokio::spawn(serve(
            bridge,
            target,
            Duration::from_millis(100),
            Arc::new(Counts::default()),
        ));

        let mut client = TcpStream::connect(at).await.unwrap();
        let mut answer = Vec::new();
        let read = timeout(Duration::from_secs(5), client.read_to_end(&mut answer)).await;
        assert!(read.is_ok(), "the bridge held a silent connection open");
        assert!(answer.is_empty());
    }

    #[tokio::test]
    async fn an_address_that_does_not_answer_gives_way_to_the_next() {
        let open = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let working = open.local_addr().unwrap();
        // A port just released refuses, and TEST-NET-1 either drops the SYN or is unreachable: the
        // two ways an address can fail, and neither may hold the connection.
        let refused = {
            let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
            closed.local_addr().unwrap()
        };
        let silent: SocketAddr = "192.0.2.1:25672".parse().unwrap();
        let connected = timeout(
            Duration::from_secs(5),
            connect_any(
                [silent, refused, working],
                Duration::from_millis(300),
                Duration::from_millis(300),
            ),
        )
        .await
        .expect("an address held the connection past its own limit");
        assert_eq!(connected.unwrap().peer_addr().unwrap(), working);
    }

    #[tokio::test]
    async fn no_address_that_answers_is_a_refusal() {
        let silent: SocketAddr = "192.0.2.1:25672".parse().unwrap();
        let result = connect_any(
            [silent],
            Duration::from_millis(300),
            Duration::from_millis(300),
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn the_last_address_is_given_its_own_longer_limit() {
        let silent: SocketAddr = "192.0.2.1:25672".parse().unwrap();
        let started = std::time::Instant::now();
        let result = connect_any(
            [silent],
            Duration::from_millis(100),
            Duration::from_millis(600),
        )
        .await;
        // A network with no route to TEST-NET-1 refuses at once, and then there is no limit to see.
        let reason = result.expect_err("TEST-NET-1 accepted a connection");
        if reason.contains("no answer") {
            assert!(reason.contains("600 ms"), "{reason}");
            assert!(started.elapsed() >= Duration::from_millis(550));
        }
    }

    #[test]
    fn a_target_is_split_once_and_a_bad_one_is_refused() {
        let target = Target::parse("skyblock.smartycraft.ru:25571").unwrap();
        assert_eq!(target.host, "skyblock.smartycraft.ru");
        assert_eq!(target.port, 25571);
        assert!(Target::parse("skyblock.smartycraft.ru").is_none());
        assert!(Target::parse(":25571").is_none());
        assert!(Target::parse("skyblock.smartycraft.ru:nope").is_none());
    }

    #[test]
    fn a_route_carries_datagrams_only_where_it_says_so() {
        let read = |raw: &str| {
            let route: Route = serde_json::from_str(raw).unwrap();
            (route.tcp, route.udp)
        };
        assert_eq!(
            read(r#"{"listen_port": 1, "upstream": "a:1"}"#),
            (true, false)
        );
        assert_eq!(
            read(r#"{"listen_port": 1, "upstream": "a:1", "udp": true}"#),
            (true, true)
        );
        assert_eq!(
            read(r#"{"listen_port": 1, "upstream": "a:1", "tcp": false, "udp": true}"#),
            (false, true)
        );
    }
}
