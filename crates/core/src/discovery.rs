//! Finds LG TVs on the local network with SSDP.

use std::{collections::BTreeMap, net::{IpAddr, Ipv4Addr, SocketAddr}, time::Duration};

use serde::{Deserialize, Serialize};
use tokio::{net::UdpSocket, time::{Instant, timeout_at}};

const TARGET: &str = "urn:lge-com:service:webos-second-screen:1";
const GROUP: (Ipv4Addr, u16) = (Ipv4Addr::new(239, 255, 255, 250), 1900);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub name: String,
    pub host: String,
}

pub async fn discover(wait: Duration) -> Vec<Found> {
    let request = format!(
        "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {TARGET}\r\n\r\n"
    );
    let deadline = Instant::now() + wait;
    let mut tasks = tokio::task::JoinSet::new();
    for (ip, _) in crate::wol::interfaces() {
        let request = request.clone();
        tasks.spawn(async move {
            let mut found = BTreeMap::new();
            let Ok(socket) = UdpSocket::bind((ip, 0)).await else { return found };
            // Multicast is lossy; asking twice is the usual remedy.
            for _ in 0..2 {
                if let Err(error) = socket.send_to(request.as_bytes(), GROUP).await {
                    tracing::debug!(%ip, %error, "discovery send failed");
                    return found;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let mut buf = [0; 2048];
            while let Ok(received) = timeout_at(deadline, socket.recv_from(&mut buf)).await {
                // Windows reports ICMP errors from earlier sends here; keep listening.
                let Ok((n, from)) = received else { continue };
                if let Some(tv) = parse(&String::from_utf8_lossy(&buf[..n]), from) {
                    found.insert(from.ip(), tv);
                }
            }
            found
        });
    }
    let mut all: BTreeMap<IpAddr, Found> = BTreeMap::new();
    while let Some(Ok(found)) = tasks.join_next().await {
        all.extend(found);
    }
    all.into_values().collect()
}

fn parse(reply: &str, from: SocketAddr) -> Option<Found> {
    let headers: BTreeMap<String, &str> = reply
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim()))
        .collect();
    if headers.get("st") != Some(&TARGET) {
        return None;
    }
    let name = headers.get("dlnadevicename.lge.com").map(|n| percent_decode(n));
    Some(Found {
        name: name.filter(|n| !n.is_empty()).unwrap_or_else(|| "LG TV".into()),
        host: from.ip().to_string(),
    })
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(escaped.unwrap_or(bytes[i]));
        i += if escaped.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_tv_reply_and_ignores_others() {
        let from = "192.168.1.20:1900".parse().unwrap();
        let reply = format!(
            "HTTP/1.1 200 OK\r\nST: {TARGET}\r\nDLNADeviceName.lge.com: %5bLG%5d%20webOS%20TV\r\n\r\n"
        );
        let tv = parse(&reply, from).unwrap();
        assert_eq!((tv.name.as_str(), tv.host.as_str()), ("[LG] webOS TV", "192.168.1.20"));
        assert!(parse("HTTP/1.1 200 OK\r\nST: upnp:rootdevice\r\n\r\n", from).is_none());
    }

    #[test]
    fn percent_decoding_survives_malformed_input() {
        assert_eq!(percent_decode("a%2"), "a%2");
        assert_eq!(percent_decode("%é%41"), "%éA");
    }
}
