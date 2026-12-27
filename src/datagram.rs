//! The datagrams of a game server, for a route that asks for them.
//!
//! A voice chat speaks UDP, on the port of the game or on one of its own, so a bridge that carries
//! only the game leaves its players silent. A datagram names no connection, so here a sender is one: each
//! address that sends gets a socket of its own towards the server, and what comes back on that
//! socket goes to that address. Nothing inside a datagram is read.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use std::vec::IntoIter;

use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::{sleep, sleep_until, Instant};

use crate::Target;

/// The most a datagram can hold, so that none is ever cut short.
const LARGEST: usize = 65_535;

/// How many datagrams wait for one sender's socket before the next is dropped. Voice that comes
/// late is worth less than none.
const WAITING: usize = 64;

#[derive(Clone, Copy)]
pub struct Limits {
    /// How long a sender the server has answered may be quiet before its socket is closed.
    pub idle: Duration,
    /// The same for a sender the server has not answered. The address on a datagram may be made up,
    /// and a made up one should not hold a socket for as long as a player does. The addresses of the
    /// server share this time.
    pub unanswered: Duration,
    /// How many senders a route carries at once. One more is dropped until another goes quiet.
    pub senders: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            idle: Duration::from_secs(60),
            unanswered: Duration::from_secs(10),
            senders: 512,
        }
    }
}

type Senders = Arc<Mutex<HashMap<SocketAddr, mpsc::Sender<Vec<u8>>>>>;

/// Nothing is left half done under this lock, so a panic elsewhere does not make the map unusable.
fn held(senders: &Senders) -> MutexGuard<'_, HashMap<SocketAddr, mpsc::Sender<Vec<u8>>>> {
    senders.lock().unwrap_or_else(PoisonError::into_inner)
}

pub async fn serve(listener: UdpSocket, target: Target, limits: Limits) {
    let listener = Arc::new(listener);
    let senders = Senders::default();
    let mut buffer = vec![0u8; LARGEST];
    loop {
        let Ok((length, from)) = listener.recv_from(&mut buffer).await else {
            // As with an accept: the failure is about this machine, so the loop goes on.
            sleep(Duration::from_millis(50)).await;
            continue;
        };
        let mut known = held(&senders);
        if let Some(sender) = known.get(&from).filter(|sender| !sender.is_closed()) {
            let _ = sender.try_send(buffer[..length].to_vec());
            continue;
        }
        if known.len() >= limits.senders && !known.contains_key(&from) {
            continue;
        }
        let (sender, waiting) = mpsc::channel(WAITING);
        let _ = sender.try_send(buffer[..length].to_vec());
        known.insert(from, sender.clone());
        drop(known);

        let (listener, target, senders) =
            (Arc::clone(&listener), target.clone(), Arc::clone(&senders));
        tokio::spawn(async move {
            if let Err(reason) = carry(&listener, from, waiting, &target, limits).await {
                // Which server, and never who was sending.
                eprintln!("{} over udp: {reason}", target.address);
            }
            // The place may have gone to a newer socket of the same address by now.
            let mut known = held(&senders);
            if known
                .get(&from)
                .is_some_and(|now| now.same_channel(&sender))
            {
                known.remove(&from);
            }
        });
    }
}

/// One sender, until it and the server have both been quiet for long enough.
async fn carry(
    listener: &UdpSocket,
    client: SocketAddr,
    mut waiting: mpsc::Receiver<Vec<u8>>,
    target: &Target,
    limits: Limits,
) -> Result<(), String> {
    let mut addresses = tokio::net::lookup_host((target.host.as_str(), target.port))
        .await
        .map_err(|reason| format!("the name does not resolve: {reason}"))?
        .collect::<Vec<SocketAddr>>()
        .into_iter();
    // There is no handshake to tell a silent address from a working one, so each has its share of
    // the time to answer. A server may take one family and drop the other without a word.
    let share = limits.unanswered / u32::try_from(addresses.len().max(1)).unwrap_or(1);
    let mut upstream = next(&mut addresses)
        .await?
        .ok_or_else(|| "the name resolves to no address".to_string())?;
    let mut buffer = vec![0u8; LARGEST];
    let mut heard = false;
    let mut until = Instant::now() + share;
    loop {
        tokio::select! {
            sent = waiting.recv() => {
                let Some(datagram) = sent else { return Ok(()) };
                let _ = upstream.send(&datagram).await;
                // An address that was never answered does not live longer by sending more.
                if heard {
                    until = Instant::now() + limits.idle;
                }
            }
            answered = upstream.recv(&mut buffer) => {
                // An error here is a server that is not listening at the moment, told by the
                // machine it is on. It may be back before the sender gives up.
                let Ok(length) = answered else { continue };
                let _ = listener.send_to(&buffer[..length], client).await;
                heard = true;
                until = Instant::now() + limits.idle;
            }
            _ = sleep_until(until) => {
                if heard {
                    return Ok(());
                }
                let Some(other) = next(&mut addresses).await? else { return Ok(()) };
                upstream = other;
                until = Instant::now() + share;
            }
        }
    }
}

/// A socket towards the next address that takes one, or None where no address is left. A machine
/// without a route for one family refuses it at once, and only the last refusal is a fault.
async fn next(addresses: &mut IntoIter<SocketAddr>) -> Result<Option<UdpSocket>, String> {
    let mut last = Ok(None);
    for address in addresses.by_ref() {
        match connect(address).await {
            Ok(socket) => return Ok(Some(socket)),
            Err(reason) => last = Err(reason),
        }
    }
    last
}

/// A socket that speaks to one address and hears nobody else.
async fn connect(address: SocketAddr) -> Result<UdpSocket, String> {
    let any: SocketAddr = if address.is_ipv4() {
        (Ipv4Addr::UNSPECIFIED, 0).into()
    } else {
        (Ipv6Addr::UNSPECIFIED, 0).into()
    };
    let socket = UdpSocket::bind(any)
        .await
        .map_err(|reason| format!("no socket could be opened: {reason}"))?;
    socket
        .connect(address)
        .await
        .map_err(|reason| format!("{address}: {reason}"))?;
    Ok(socket)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    const QUICK: Limits = Limits {
        idle: Duration::from_millis(300),
        unanswered: Duration::from_millis(300),
        senders: 2,
    };

    /// A server that answers every datagram with the port it came from and the bytes it held.
    async fn server() -> u16 {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = socket.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buffer = vec![0u8; LARGEST];
            loop {
                let (length, from) = socket.recv_from(&mut buffer).await.unwrap();
                let mut answer = from.port().to_be_bytes().to_vec();
                answer.extend_from_slice(&buffer[..length]);
                socket.send_to(&answer, from).await.unwrap();
            }
        });
        port
    }

    async fn bridge(port: u16, limits: Limits) -> SocketAddr {
        let listener = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let target = Target::parse(&format!("127.0.0.1:{port}")).unwrap();
        tokio::spawn(serve(listener, target, limits));
        at
    }

    async fn client(at: SocketAddr) -> UdpSocket {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        socket.connect(at).await.unwrap();
        socket
    }

    /// The port the server saw and the bytes it was sent, or None where nothing came back.
    async fn ask(client: &UdpSocket, said: &[u8]) -> Option<(u16, Vec<u8>)> {
        client.send(said).await.unwrap();
        let mut buffer = vec![0u8; LARGEST];
        let length = timeout(Duration::from_millis(200), client.recv(&mut buffer))
            .await
            .ok()?
            .unwrap();
        Some((
            u16::from_be_bytes([buffer[0], buffer[1]]),
            buffer[2..length].to_vec(),
        ))
    }

    #[tokio::test]
    async fn two_senders_are_two_to_the_server_and_each_hears_its_own_answer() {
        let at = bridge(server().await, QUICK).await;
        let (one, two) = (client(at).await, client(at).await);
        let (first, heard) = ask(&one, b"one").await.unwrap();
        assert_eq!(heard, b"one");
        let (second, heard) = ask(&two, b"two").await.unwrap();
        assert_eq!(heard, b"two");
        assert_ne!(first, second);
        let (again, _) = ask(&one, b"more").await.unwrap();
        assert_eq!(again, first, "a sender lost its place while it was talking");
    }

    #[tokio::test]
    async fn a_large_datagram_arrives_whole() {
        let at = bridge(server().await, QUICK).await;
        let said: Vec<u8> = (0..9_000).map(|n| n as u8).collect();
        let (_, heard) = ask(&client(at).await, &said).await.unwrap();
        assert_eq!(heard, said);
    }

    #[tokio::test]
    async fn one_sender_too_many_waits_until_another_goes_quiet() {
        let at = bridge(server().await, QUICK).await;
        let (one, two, three) = (client(at).await, client(at).await, client(at).await);
        assert!(ask(&one, b"one").await.is_some());
        assert!(ask(&two, b"two").await.is_some());
        assert!(ask(&three, b"three").await.is_none());
        sleep(Duration::from_millis(500)).await;
        assert!(ask(&three, b"three").await.is_some());
    }

    #[tokio::test]
    async fn a_sender_nobody_answers_is_let_go_however_much_it_sends() {
        let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = silent.local_addr().unwrap().port();
        let at = bridge(port, QUICK).await;
        let one = client(at).await;
        let mut seen = std::collections::HashSet::new();
        let mut buffer = [0u8; 16];
        for _ in 0..10 {
            one.send(b"anyone").await.unwrap();
            let (_, from) = silent.recv_from(&mut buffer).await.unwrap();
            seen.insert(from);
            sleep(Duration::from_millis(100)).await;
        }
        assert!(seen.len() > 1, "one socket was held the whole time");
    }

    #[tokio::test]
    async fn a_server_that_comes_up_late_is_reached() {
        let port = {
            let closed = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            closed.local_addr().unwrap().port()
        };
        let limits = Limits {
            unanswered: Duration::from_secs(5),
            ..QUICK
        };
        let one = client(bridge(port, limits).await).await;
        assert!(ask(&one, b"early").await.is_none());
        let server = UdpSocket::bind(("127.0.0.1", port)).await.unwrap();
        one.send(b"late").await.unwrap();
        let mut buffer = [0u8; 16];
        let (length, _) = timeout(Duration::from_secs(2), server.recv_from(&mut buffer))
            .await
            .expect("the refusal closed the sender's socket")
            .unwrap();
        assert_eq!(&buffer[..length], b"late");
    }

    #[tokio::test]
    async fn an_address_that_stays_silent_gives_way_to_the_next() {
        // The name has two addresses on most machines and the server answers on one of them.
        let listener = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let target = Target::parse(&format!("localhost:{}", server().await)).unwrap();
        let limits = Limits {
            unanswered: Duration::from_millis(600),
            ..QUICK
        };
        tokio::spawn(serve(listener, target, limits));
        let one = client(at).await;
        for _ in 0..10 {
            if ask(&one, b"anyone").await.is_some() {
                return;
            }
        }
        panic!("the second address was never tried");
    }
}
