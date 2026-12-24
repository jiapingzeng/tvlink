//! Wake-on-LAN, the only way to turn an LG TV on over the network.

use std::{io, net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket}};

pub fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let hex: String = text.chars().filter(|c| !matches!(c, ':' | '-' | '.' | ' ')).collect();
    if hex.len() != 12 || !hex.is_ascii() {
        return None;
    }
    let mut mac = [0; 6];
    for (i, byte) in mac.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    (mac != [0; 6]).then_some(mac)
}

pub fn magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut packet = [0xff; 102];
    for chunk in packet[6..].as_chunks_mut::<6>().0 {
        *chunk = mac;
    }
    packet
}

/// IPv4 interfaces that could have a TV behind them, with their broadcast address.
pub(crate) fn interfaces() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(a) if !a.ip.is_loopback() && !a.ip.is_link_local() => {
                let mask = u32::from(a.netmask);
                Some((a.ip, Ipv4Addr::from(u32::from(a.ip) | !mask)))
            }
            _ => None,
        })
        .collect()
}

/// Sends one round of wake packets.
///
/// Every interface gets its own socket: a PC running WSL or Hyper-V has several,
/// and the OS would send a plain broadcast out of only one of them.
pub fn send(macs: &[[u8; 6]], tv: Option<Ipv4Addr>) -> io::Result<()> {
    let mut sent = false;
    let mut last = io::Error::new(io::ErrorKind::NetworkUnreachable, "no network interface is up");
    for (ip, broadcast) in interfaces() {
        let socket = match UdpSocket::bind(SocketAddrV4::new(ip, 0))
            .and_then(|s| s.set_broadcast(true).map(|()| s))
        {
            Ok(socket) => socket,
            Err(e) => {
                last = e;
                continue;
            }
        };
        for mac in macs {
            let packet = magic_packet(*mac);
            for target in [Some(broadcast), Some(Ipv4Addr::BROADCAST), tv].into_iter().flatten() {
                match socket.send_to(&packet, SocketAddr::from((target, 9))) {
                    Ok(_) => sent = true,
                    Err(e) => last = e,
                }
            }
        }
    }
    if sent { Ok(()) } else { Err(last) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_mac_formats() {
        let mac = Some([0xa8, 0x23, 0xfe, 1, 2, 3]);
        assert_eq!(parse_mac("A8:23:FE:01:02:03"), mac);
        assert_eq!(parse_mac("a8-23-fe-01-02-03"), mac);
        assert_eq!(parse_mac("a823.fe01.0203"), mac);
        for bad in ["", "a8:23", "zz:23:fe:01:02:03", "00:00:00:00:00:00", "é823fe010203"] {
            assert_eq!(parse_mac(bad), None, "{bad}");
        }
    }

    #[test]
    fn packet_is_six_ff_then_sixteen_macs() {
        let mac = [1, 2, 3, 4, 5, 6];
        let p = magic_packet(mac);
        assert_eq!(p[..6], [0xff; 6]);
        assert!(p[6..].chunks(6).all(|c| c == mac));
        assert_eq!(p[6..].len() / 6, 16);
    }
}
