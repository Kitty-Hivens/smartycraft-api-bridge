//! The first packet a Minecraft client sends, and the one field in it the bridge changes.
//!
//! A client that reaches the bridge names the bridge in its handshake, and the server routes on
//! that name, so the name has to be the server's own before the packet goes on. Nothing else in
//! the stream is read or changed: what follows, encryption included, is agreed between the client
//! and the server, and neither of them needs this to understand it.

/// The largest handshake accepted, so a client that claims a huge one cannot make the bridge
/// allocate for it. The real packet is a hostname and three small numbers.
pub const MAX_PACKET: usize = 4096;

/// The protocol's variable length integer: groups of seven bits, high bit set while more follow.
/// Answers the value and how many bytes it took.
pub fn read_varint(buf: &[u8], at: usize) -> Option<(i32, usize)> {
    let mut value: u32 = 0;
    let mut taken = 0usize;
    loop {
        if taken == 5 {
            return None;
        }
        let byte = *buf.get(at + taken)?;
        value |= ((byte & 0x7F) as u32) << (7 * taken);
        taken += 1;
        if byte & 0x80 == 0 {
            return Some((value as i32, taken));
        }
    }
}

/// Appends [value] in the same format.
pub fn write_varint(out: &mut Vec<u8>, value: i32) {
    let mut rest = value as u32;
    loop {
        let byte = (rest & 0x7F) as u8;
        rest >>= 7;
        if rest == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// What the bridge reads out of a handshake. The address is kept whole, tail and all.
#[derive(Debug, PartialEq, Eq)]
pub struct Handshake {
    pub protocol: i32,
    pub address: String,
    pub port: u16,
    pub next_state: i32,
}

/// Reads a handshake from a packet body, which is everything after the length that preceded it.
/// Answers None for anything that is not one, and the caller then passes the stream through
/// untouched rather than guessing.
pub fn parse(body: &[u8]) -> Option<Handshake> {
    let (packet_id, mut at) = read_varint(body, 0)?;
    if packet_id != 0 {
        return None;
    }
    let (protocol, taken) = read_varint(body, at)?;
    at += taken;
    let (length, taken) = read_varint(body, at)?;
    at += taken;
    let length = usize::try_from(length).ok()?;
    let bytes = body.get(at..at.checked_add(length)?)?;
    let address = String::from_utf8(bytes.to_vec()).ok()?;
    at += length;
    let port = u16::from_be_bytes([*body.get(at)?, *body.get(at + 1)?]);
    at += 2;
    let (next_state, _) = read_varint(body, at)?;
    Some(Handshake {
        protocol,
        address,
        port,
        next_state,
    })
}

/// The address with its first segment replaced by [host].
///
/// Everything from the first NUL on is left alone, because that tail is not an address: Forge
/// appends its own marker there and a proxy appends the address it forwarded for. Replacing the
/// whole field drops that tail, and a Forge client then fails the handshake it would have passed.
pub fn swap_host(address: &str, host: &str) -> String {
    match address.find('\0') {
        Some(cut) => format!("{host}{}", &address[cut..]),
        None => host.to_string(),
    }
}

/// The same handshake addressed to [host] and [port], ready to send with its length in front.
///
/// The port goes with the name because the two are one answer to "which server did you ask for",
/// and a server reading one of them should not find the bridge's half of the pair.
pub fn rewrite(body: &[u8], host: &str, port: u16) -> Option<Vec<u8>> {
    let handshake = parse(body)?;
    let address = swap_host(&handshake.address, host);
    let bytes = address.as_bytes();
    let mut out = Vec::with_capacity(body.len() + host.len());
    write_varint(&mut out, 0);
    write_varint(&mut out, handshake.protocol);
    write_varint(&mut out, i32::try_from(bytes.len()).ok()?);
    out.extend_from_slice(bytes);
    out.extend_from_slice(&port.to_be_bytes());
    write_varint(&mut out, handshake.next_state);
    Some(out)
}

/// A packet body with its length in front, which is how it goes on the wire.
pub fn framed(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 3);
    write_varint(&mut out, body.len() as i32);
    out.extend_from_slice(body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handshake(address: &str, port: u16, next_state: i32) -> Vec<u8> {
        let mut body = Vec::new();
        write_varint(&mut body, 0);
        write_varint(&mut body, 767);
        write_varint(&mut body, address.len() as i32);
        body.extend_from_slice(address.as_bytes());
        body.extend_from_slice(&port.to_be_bytes());
        write_varint(&mut body, next_state);
        body
    }

    #[test]
    fn varints_round_trip() {
        for value in [0, 1, 127, 128, 255, 2097151, 2147483647, -1] {
            let mut out = Vec::new();
            write_varint(&mut out, value);
            assert_eq!(
                read_varint(&out, 0),
                Some((value, out.len())),
                "value {value}"
            );
        }
    }

    #[test]
    fn a_varint_that_never_ends_is_refused() {
        assert_eq!(read_varint(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x80], 0), None);
    }

    #[test]
    fn a_handshake_is_read_back_as_it_was_written() {
        let body = handshake("skyblock.smartycraft-api.hivens.dev", 25571, 2);
        assert_eq!(
            parse(&body),
            Some(Handshake {
                protocol: 767,
                address: "skyblock.smartycraft-api.hivens.dev".to_string(),
                port: 25571,
                next_state: 2,
            }),
        );
    }

    #[test]
    fn anything_that_is_not_a_handshake_is_refused() {
        let mut body = Vec::new();
        write_varint(&mut body, 1);
        assert_eq!(parse(&body), None);
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&[0x00, 0xFF]), None);
    }

    #[test]
    fn the_host_is_replaced_and_the_name_alone() {
        let body = handshake("skyblock.smartycraft-api.hivens.dev", 25565, 2);
        let out = rewrite(&body, "skyblock.smartycraft.ru", 25571).unwrap();
        let read = parse(&out).unwrap();
        assert_eq!(read.address, "skyblock.smartycraft.ru");
        assert_eq!(read.port, 25571);
        assert_eq!(read.protocol, 767);
        assert_eq!(read.next_state, 2);
    }

    #[test]
    fn a_forge_client_keeps_its_marker() {
        for tail in ["\0FML\0", "\0FML2\0", "\x00127.0.0.1\0uuid\0[]"] {
            let address = format!("skyblock.smartycraft-api.hivens.dev{tail}");
            let body = handshake(&address, 25565, 2);
            let out = rewrite(&body, "skyblock.smartycraft.ru", 25571).unwrap();
            assert_eq!(
                parse(&out).unwrap().address,
                format!("skyblock.smartycraft.ru{tail}")
            );
        }
    }

    #[test]
    fn a_status_ping_is_carried_like_a_login() {
        let body = handshake("skyblock.smartycraft-api.hivens.dev", 25565, 1);
        let out = rewrite(&body, "skyblock.smartycraft.ru", 25571).unwrap();
        assert_eq!(parse(&out).unwrap().next_state, 1);
    }

    #[test]
    fn a_framed_packet_carries_its_own_length() {
        let body = handshake("a", 1, 1);
        let framed = framed(&body);
        let (length, taken) = read_varint(&framed, 0).unwrap();
        assert_eq!(length as usize, body.len());
        assert_eq!(&framed[taken..], &body[..]);
    }
}
