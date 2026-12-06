//! Finding the PC on the local network without typing its address: the app
//! broadcasts [`QUERY`] over UDP to the stream port, and every host answers
//! the sender with a JSON [`Announce`].

use crate::protocol::PROTO_VERSION;
use serde::{Deserialize, Serialize};
use std::net::UdpSocket;
use std::thread;

pub const QUERY: &[u8] = b"bredvid?";

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Announce {
    pub proto: u32,
    /// The PC's name, shown in the app's list.
    pub name: String,
    /// TCP port to connect to.
    pub port: u16,
    /// The host's stable ID (hex), the same as in its CHALLENGE; the app
    /// uses it to mark PCs it's already paired with.
    pub id: String,
}

/// Answers discovery queries on UDP `port` in the background.
pub fn listen(port: u16, host_id: String) {
    let socket = match UdpSocket::bind(("0.0.0.0", port)) {
        Ok(s) => s,
        Err(e) => {
            crate::log::say(format!(
                "discovery: can't listen on UDP port {port} ({e}); connect by IP instead"
            ));
            return;
        }
    };
    let announce = Announce {
        proto: PROTO_VERSION,
        name: computer_name(),
        port,
        id: host_id,
    };
    thread::spawn(move || answer(&socket, &announce));
}

/// Replies to every query that arrives on `socket`. Returns only on a socket error.
pub fn answer(socket: &UdpSocket, announce: &Announce) {
    let reply = serde_json::to_vec(announce).expect("plain struct");
    let mut buf = [0u8; 64];
    while let Ok((n, from)) = socket.recv_from(&mut buf) {
        if buf[..n].starts_with(QUERY) {
            let _ = socket.send_to(&reply, from);
        }
    }
}

/// The PC's name as shown on the tablet.
pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "PC".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn answers_queries_and_ignores_noise() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        thread::spawn(move || {
            answer(
                &server,
                &Announce {
                    proto: PROTO_VERSION,
                    name: "DESKTOP-TEST".into(),
                    port: 7373,
                    id: "00112233445566778899aabbccddeeff".into(),
                },
            )
        });
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let mut buf = [0u8; 256];

        client.send_to(b"hello?", addr).unwrap();
        assert!(
            client.recv_from(&mut buf).is_err(),
            "noise must not be answered"
        );

        client.send_to(QUERY, addr).unwrap();
        let (n, _) = client.recv_from(&mut buf).unwrap();
        let got: Announce = serde_json::from_slice(&buf[..n]).unwrap();
        assert_eq!(
            got,
            Announce {
                proto: PROTO_VERSION,
                name: "DESKTOP-TEST".into(),
                port: 7373,
                id: "00112233445566778899aabbccddeeff".into(),
            }
        );
    }
}
