//! Wake-on-LAN: wake the machine of a storage (a NAS that sleeps) before an operation on it,
//! then wait until it answers on its port, or for a while when its port cannot be known.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

/// The port the magic packet goes to.
const WAKE_PORT: u16 = 9;
/// How often a waking machine is asked whether it answers.
const POLL: Duration = Duration::from_secs(5);
/// How long one try to connect may take.
const CONNECT: Duration = Duration::from_secs(3);

// ---------------------------
//   parse_mac
// ---------------------------
/// The six bytes of a MAC address written with ':' or '-' (aa:bb:cc:dd:ee:ff).
pub fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let parts: Vec<&str> = text.split([':', '-']).collect();
    if parts.len() != 6 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (byte, part) in mac.iter_mut().zip(parts) {
        // from_str_radix takes a sign: only two hexadecimal digits.
        if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *byte = u8::from_str_radix(part, 16).ok()?;
    }
    Some(mac)
}

// ---------------------------
//   magic_packet
// ---------------------------
/// The magic packet that wakes mac: six bytes 0xFF, then the address sixteen times.
pub fn magic_packet(mac: [u8; 6]) -> Vec<u8> {
    let mut packet = vec![0xFF; 6];
    for _ in 0..16 {
        packet.extend_from_slice(&mac);
    }
    packet
}

// ---------------------------
//   send
// ---------------------------
/// Send the magic packet of mac to broadcast (an IPv4 broadcast address) on port 9.
pub fn send(mac: [u8; 6], broadcast: Ipv4Addr) -> std::io::Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_broadcast(true)?;
    socket.send_to(&magic_packet(mac), (broadcast, WAKE_PORT))?;
    Ok(())
}

// ---------------------------
//   wait_for
// ---------------------------
/// Wait until host answers on port (a TCP connection opens), at most wait; true when it did.
/// Without an address, wait the whole time and say true. A cancel ends the wait (false).
pub async fn wait_for(address: Option<(String, u16)>, wait: Duration, cancel: &CancellationToken) -> bool {
    let deadline = tokio::time::Instant::now() + wait;
    let Some((host, port)) = address else {
        return tokio::select! {
            () = tokio::time::sleep_until(deadline) => true,
            () = cancel.cancelled() => false,
        };
    };
    loop {
        if answers(&host, port).await {
            return true;
        }
        if tokio::time::Instant::now() + POLL > deadline {
            return false;
        }
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            () = cancel.cancelled() => return false,
        }
    }
}

// ---------------------------
//   answers
// ---------------------------
/// Whether a TCP connection to host:port opens within CONNECT.
async fn answers(host: &str, port: u16) -> bool {
    let Ok(addresses) = tokio::net::lookup_host((host, port)).await else {
        return false;
    };
    let addresses: Vec<SocketAddr> = addresses.collect();
    for address in addresses {
        if let Ok(Ok(_)) = tokio::time::timeout(CONNECT, tokio::net::TcpStream::connect(address)).await {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macs_and_packets() {
        assert_eq!(parse_mac("aa:BB:0c:dd:ee:01"), Some([0xAA, 0xBB, 0x0C, 0xDD, 0xEE, 0x01]));
        assert_eq!(parse_mac("aa-bb-cc-dd-ee-ff"), Some([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]));
        for bad in [
            "",
            "aa:bb:cc:dd:ee",
            "aa:bb:cc:dd:ee:ff:00",
            "aa:bb:cc:dd:ee:gg",
            "a:bb:cc:dd:ee:ff",
            "+a:bb:cc:dd:ee:ff",
        ] {
            assert_eq!(parse_mac(bad), None, "{bad}");
        }
        let packet = magic_packet([1, 2, 3, 4, 5, 6]);
        assert_eq!(packet.len(), 102);
        assert_eq!(&packet[..6], &[0xFF; 6]);
        assert_eq!(&packet[96..], &[1, 2, 3, 4, 5, 6]);
        // To this machine instead of a broadcast: sent.
        send([1, 2, 3, 4, 5, 6], Ipv4Addr::LOCALHOST).unwrap();
    }

    #[tokio::test]
    async fn waits_until_it_answers() {
        let cancel = CancellationToken::new();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(wait_for(Some(("127.0.0.1".into(), port)), Duration::from_secs(1), &cancel).await);
        drop(listener);
        // A port nothing listens on, kept taken: the one just freed could be opened by
        // another test meanwhile, and would then answer.
        let taken = tokio::net::TcpSocket::new_v4().unwrap();
        taken.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = taken.local_addr().unwrap().port();
        assert!(!wait_for(Some(("127.0.0.1".into(), port)), Duration::from_millis(10), &cancel).await);
        assert!(!wait_for(Some(("name.invalid".into(), 1)), Duration::from_millis(10), &cancel).await);
        assert!(wait_for(None, Duration::from_millis(10), &cancel).await);
        cancel.cancel();
        assert!(!wait_for(None, Duration::from_secs(60), &cancel).await);
        assert!(!wait_for(Some(("127.0.0.1".into(), port)), Duration::from_secs(60), &cancel).await);
    }
}
