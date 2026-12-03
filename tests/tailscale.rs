//! The LocalAPI client: its parsing of what tailscaled sends, against
//! replies captured from tailscaled 1.104 (and a connected one written to
//! its schema), and its requests, against a fake tailscaled on a socket.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::IpAddr;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::thread::JoinHandle;

use sukumo_tailscale::tailscale::{BackendState, Client, Error, Prefs, Setting, Status};

const RUNNING: &str = include_str!("fixtures/status-running.json");
const NEEDS_LOGIN: &str = include_str!("fixtures/status-needs-login.json");
const PREFS: &str = include_str!("fixtures/prefs.json");

#[test]
fn parses_a_connected_status() {
    let s: Status = serde_json::from_str(RUNNING).unwrap();
    assert_eq!(s.backend_state, BackendState::Running);
    assert_eq!(
        s.tailscale_ips[0],
        "100.101.102.103".parse::<IpAddr>().unwrap()
    );
    let this = s.this.as_ref().unwrap();
    assert_eq!(this.dns_name, "laptop.example-tailnet.ts.net.");
    assert_eq!(s.tailnet.as_ref().unwrap().name, "alice@example.com");
    assert_eq!(s.exit_node.as_ref().unwrap().id, "nExit2CNTRL");

    assert_eq!(s.peers.len(), 2);
    let router = s.peers.values().find(|p| p.host_name == "router").unwrap();
    assert!(router.online && router.exit_node && router.exit_node_option);
    assert_eq!(router.tags, ["tag:exit"]);
    assert_eq!(router.primary_routes, ["192.168.1.0/24"]);
    assert_eq!(s.users[&router.user_id].login_name, "tagged-devices");

    let phone = s.peers.values().find(|p| p.os == "iOS").unwrap();
    assert!(!phone.online && phone.expired);
    assert_eq!(phone.last_seen, "2026-11-30T22:15:00Z");
    assert!(phone.tags.is_empty());
    assert_eq!(s.users[&phone.user_id].display_name, "Alice Example");
}

#[test]
fn parses_a_logged_out_status_full_of_nulls() {
    let s: Status = serde_json::from_str(NEEDS_LOGIN).unwrap();
    assert_eq!(s.backend_state, BackendState::NeedsLogin);
    assert_eq!(s.auth_url, "https://login.tailscale.com/a/0123456789abc");
    assert!(s.tailscale_ips.is_empty() && s.peers.is_empty() && s.users.is_empty());
    assert!(s.tailnet.is_none() && s.exit_node.is_none());
    assert_eq!(s.health, ["Tailscale is stopped."]);
}

#[test]
fn parses_a_backend_state_from_a_newer_daemon() {
    let s: Status = serde_json::from_str(r#"{"BackendState": "Hibernating"}"#).unwrap();
    assert_eq!(s.backend_state, BackendState::Unknown);
}

#[test]
fn parses_prefs() {
    let p: Prefs = serde_json::from_str(PREFS).unwrap();
    assert!(p.want_running && p.route_all && p.corp_dns && !p.shields_up);
    assert_eq!(p.hostname, "laptop");
    assert!(p.advertises_exit_node());
    let one_route = Prefs {
        advertise_routes: vec!["0.0.0.0/0".into()],
        ..p
    };
    assert!(!one_route.advertises_exit_node());
}

#[test]
fn gets_status_over_the_socket() {
    let (client, daemon) = fake_daemon(vec![reply(200, RUNNING)]);
    let s = client.status().unwrap();
    assert_eq!(s.peers.len(), 2);
    let requests = daemon.join().unwrap();
    assert!(
        requests[0].starts_with("GET /localapi/v0/status HTTP/1.0\r\n"),
        "{}",
        requests[0]
    );
}

#[test]
fn reports_a_missing_daemon() {
    let client = Client::new(socket_path("missing"));
    assert!(matches!(client.status(), Err(Error::NotRunning)));
}

#[test]
fn reports_access_denied_and_refusals() {
    let (client, daemon) = fake_daemon(vec![
        reply(403, "access denied\n"),
        reply(
            400,
            r#"{"Error":"Cannot advertise an exit node and use an exit node at the same time."}"#,
        ),
        reply(404, "profile not found\n"),
    ]);
    assert!(matches!(client.disconnect(), Err(Error::AccessDenied)));
    match client.set(&Setting::ExitNode(Some("nExit2CNTRL".into()))) {
        Err(Error::Api { code: 400, message }) => {
            assert_eq!(
                message,
                "Cannot advertise an exit node and use an exit node at the same time."
            )
        }
        other => panic!("{other:?}"),
    }
    match client.switch_profile("zzz") {
        Err(Error::Api { code: 404, message }) => assert_eq!(message, "profile not found"),
        other => panic!("{other:?}"),
    }
    daemon.join().unwrap();
}

#[test]
fn connecting_only_changes_want_running() {
    let (client, daemon) = fake_daemon(vec![reply(200, PREFS)]);
    client.connect().unwrap();
    let requests = daemon.join().unwrap();
    assert!(requests[0].starts_with("PATCH /localapi/v0/prefs HTTP/1.0\r\n"));
    assert_eq!(
        body(&requests[0]),
        serde_json::json!({"WantRunning": true, "WantRunningSet": true})
    );
}

#[test]
fn choosing_an_exit_node_replaces_one_chosen_by_ip() {
    let (client, daemon) = fake_daemon(vec![reply(200, PREFS)]);
    client
        .set(&Setting::ExitNode(Some("nExit2CNTRL".into())))
        .unwrap();
    let requests = daemon.join().unwrap();
    assert_eq!(
        body(&requests[0]),
        serde_json::json!({"ExitNodeID": "nExit2CNTRL", "ExitNodeIDSet": true, "ExitNodeIP": "", "ExitNodeIPSet": true})
    );
}

#[test]
fn advertising_an_exit_node_keeps_other_subnets() {
    let prefs = r#"{"AdvertiseRoutes": ["::/0", "10.0.0.0/8", "0.0.0.0/0"]}"#;
    let (client, daemon) = fake_daemon(vec![
        reply(200, prefs),
        reply(200, "{}"),
        reply(200, r#"{"AdvertiseRoutes": ["10.0.0.0/8"]}"#),
        reply(200, "{}"),
    ]);
    client.set(&Setting::AdvertiseExitNode(false)).unwrap();
    client.set(&Setting::AdvertiseExitNode(true)).unwrap();
    let requests = daemon.join().unwrap();
    assert!(requests[0].starts_with("GET /localapi/v0/prefs "));
    assert_eq!(
        body(&requests[1]),
        serde_json::json!({"AdvertiseRoutes": ["10.0.0.0/8"], "AdvertiseRoutesSet": true})
    );
    assert_eq!(
        body(&requests[3]),
        serde_json::json!({"AdvertiseRoutes": ["10.0.0.0/8", "0.0.0.0/0", "::/0"], "AdvertiseRoutesSet": true})
    );
}

fn reply(code: u16, body: &str) -> String {
    format!("HTTP/1.0 {code} Whatever\r\nContent-Type: application/json\r\n\r\n{body}")
}

fn body(request: &str) -> serde_json::Value {
    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
}

fn socket_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "sukumo-tailscale-{}-{name}.sock",
        std::process::id()
    ))
}

/// A tailscaled that answers one connection per reply, in order, and gives
/// back the requests it got.
fn fake_daemon(replies: Vec<String>) -> (Client, JoinHandle<Vec<String>>) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = socket_path(
        &NEXT
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .to_string(),
    );
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let client = Client::new(&path);
    let daemon = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(n) = line.strip_prefix("Content-Length: ") {
                    length = n.trim().parse().unwrap();
                }
                request.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            request.push_str(std::str::from_utf8(&body).unwrap());
            reader.into_inner().write_all(reply.as_bytes()).unwrap();
            requests.push(request);
        }
        std::fs::remove_file(&path).unwrap();
        requests
    });
    (client, daemon)
}
