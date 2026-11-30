//! Drive traffic really goes through the configured proxy.
//!
//! A proxy setting that is saved but not honoured looks exactly like one that
//! works — until the network it exists for blocks the direct route. So this
//! runs a real SOCKS5 server (RFC 1928, with RFC 1929 username/password) and
//! checks what it was asked to do.
//!
//! One test function on purpose: the route is process-wide, so scenarios that
//! set it must not run in parallel with each other.

#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use axum::routing::get;
use axum::Router;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use spillway::drive::client::{Auth, DriveClient};
use spillway::drive::model::DriveId;
use spillway::net::{self, ProxyConfig, ProxyMode};

#[derive(Default, Debug)]
struct Seen {
    /// Connections that passed authentication and were relayed.
    relayed: usize,
    /// Credentials offered, correct or not.
    credentials: Vec<(String, String)>,
    /// Destinations as the client named them. A hostname here, rather than an
    /// address, proves the name was resolved at the proxy.
    targets: Vec<String>,
}

async fn socks5_server(user: &'static str, pass: &'static str) -> (u16, Arc<Mutex<Seen>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                return;
            };
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                let _ = serve_one(sock, user, pass, log).await;
            });
        }
    });
    (port, seen)
}

async fn serve_one(
    mut c: TcpStream,
    user: &str,
    pass: &str,
    seen: Arc<Mutex<Seen>>,
) -> std::io::Result<()> {
    // Greeting: VER NMETHODS METHODS...
    let mut head = [0u8; 2];
    c.read_exact(&mut head).await?;
    let mut methods = vec![0u8; head[1] as usize];
    c.read_exact(&mut methods).await?;
    if !methods.contains(&0x02) {
        // No acceptable method: this proxy insists on credentials.
        c.write_all(&[0x05, 0xFF]).await?;
        return Ok(());
    }
    c.write_all(&[0x05, 0x02]).await?;

    // Username/password: VER ULEN UNAME PLEN PASSWD
    let mut ver_ulen = [0u8; 2];
    c.read_exact(&mut ver_ulen).await?;
    let mut u = vec![0u8; ver_ulen[1] as usize];
    c.read_exact(&mut u).await?;
    let mut plen = [0u8; 1];
    c.read_exact(&mut plen).await?;
    let mut p = vec![0u8; plen[0] as usize];
    c.read_exact(&mut p).await?;
    let (u, p) = (
        String::from_utf8_lossy(&u).into_owned(),
        String::from_utf8_lossy(&p).into_owned(),
    );
    let ok = u == user && p == pass;
    seen.lock().unwrap().credentials.push((u, p));
    c.write_all(&[0x01, if ok { 0x00 } else { 0x01 }]).await?;
    if !ok {
        return Ok(());
    }

    // Request: VER CMD RSV ATYP DST.ADDR DST.PORT
    let mut req = [0u8; 4];
    c.read_exact(&mut req).await?;
    let host = match req[3] {
        0x01 => {
            let mut a = [0u8; 4];
            c.read_exact(&mut a).await?;
            std::net::Ipv4Addr::from(a).to_string()
        }
        0x03 => {
            let mut len = [0u8; 1];
            c.read_exact(&mut len).await?;
            let mut name = vec![0u8; len[0] as usize];
            c.read_exact(&mut name).await?;
            String::from_utf8_lossy(&name).into_owned()
        }
        _ => return Ok(()),
    };
    let mut port = [0u8; 2];
    c.read_exact(&mut port).await?;
    let port = u16::from_be_bytes(port);
    seen.lock().unwrap().targets.push(host.clone());

    let target = if host == "localhost" {
        "127.0.0.1".to_string()
    } else {
        host
    };
    let mut upstream = TcpStream::connect((target.as_str(), port)).await?;
    c.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await?;
    seen.lock().unwrap().relayed += 1;
    tokio::io::copy_bidirectional(&mut c, &mut upstream).await?;
    Ok(())
}

async fn drive_mock() -> u16 {
    let app = Router::new().route(
        "/files",
        get(|| async { axum::Json(serde_json::json!({ "files": [] })) }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    port
}

fn socks(port: u16, user: &str, pass: &str) -> ProxyConfig {
    ProxyConfig {
        mode: ProxyMode::Socks5,
        host: "127.0.0.1".into(),
        port,
        username: user.into(),
        password: Some(pass.into()),
    }
}

async fn list(drive_port: u16) -> Result<(), String> {
    // "localhost", not an address, so the test can see where it was resolved.
    let client = DriveClient::new(Auth::ApiKey("k".into()))
        .map_err(|e| e.to_string())?
        .with_base_url(format!("http://localhost:{drive_port}"));
    client
        .list_children(&DriveId::new("root"), None, None)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn drive_traffic_follows_the_configured_route() {
    let drive = drive_mock().await;
    // A password with URL syntax in it, which must survive the trip intact.
    let (proxy, seen) = socks5_server("spillway", "p@ss:w/rd").await;

    // 1. Right credentials: the request is relayed, and the proxy — not this
    //    machine — was handed the hostname to resolve.
    net::set_current(socks(proxy, "spillway", "p@ss:w/rd"));
    list(drive).await.unwrap();
    {
        let s = seen.lock().unwrap();
        assert!(s.relayed >= 1, "nothing went through the proxy: {s:?}");
        assert_eq!(
            s.credentials[0],
            ("spillway".to_string(), "p@ss:w/rd".to_string())
        );
        assert_eq!(
            s.targets[0], "localhost",
            "the name was resolved locally, not at the proxy"
        );
    }

    // 2. Wrong password: the request fails. It must not quietly go direct.
    let relayed_before = seen.lock().unwrap().relayed;
    net::set_current(socks(proxy, "spillway", "wrong"));
    assert!(
        list(drive).await.is_err(),
        "a refused proxy fell back to a direct connection"
    );
    assert_eq!(seen.lock().unwrap().relayed, relayed_before);

    // 3. No proxy: straight to the server, the proxy never hears of it.
    let asked_before = seen.lock().unwrap().credentials.len();
    net::set_current(ProxyConfig {
        mode: ProxyMode::None,
        ..Default::default()
    });
    list(drive).await.unwrap();
    assert_eq!(seen.lock().unwrap().credentials.len(), asked_before);
}
