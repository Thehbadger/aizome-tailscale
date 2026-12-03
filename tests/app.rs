//! The window against a fake tailscaled: what it shows, and what its
//! controls ask tailscaled for.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use aizome_kit::testing::Harness;
use serde_json::json;
use sukumo_tailscale::app::App;
use sukumo_tailscale::tailscale::Client;
use support::{FakeDaemon, NEEDS_LOGIN, RUNNING, body, prefs_with, reply};

/// A connected daemon whose prefs are `prefs`, answering changes with
/// `change`.
fn connected(prefs: String, change: fn() -> String) -> FakeDaemon {
    FakeDaemon::start(move |method, path| match (method, path) {
        ("GET", "status") => reply(200, RUNNING),
        ("GET", "prefs") => reply(200, &prefs),
        _ => change(),
    })
}

fn open(client: Client) -> Harness<App> {
    Harness::new(App::new(client))
}

/// The window's texts once `ready` holds for them, handling what
/// tailscaled's answers send meanwhile.
fn wait_for(h: &mut Harness<App>, ready: impl Fn(&[String]) -> bool) -> Vec<String> {
    for _ in 0..50 {
        let texts = h.texts(h.window());
        if ready(&texts) {
            return texts;
        }
        h.settle(Duration::from_millis(100), |_| false);
    }
    panic!("never ready: {:?}", h.texts(h.window()));
}

fn shows(wanted: &'static str) -> impl Fn(&[String]) -> bool {
    move |texts| texts.iter().any(|t| t == wanted)
}

fn position(texts: &[String], wanted: &str) -> usize {
    texts
        .iter()
        .position(|t| t == wanted)
        .unwrap_or_else(|| panic!("no {wanted:?} in {texts:?}"))
}

#[test]
fn says_when_tailscaled_isnt_running() {
    let mut h = open(Client::new(support::socket_path("missing")));
    wait_for(&mut h, shows("Tailscale isn't available"));
    wait_for(&mut h, shows("tailscaled isn't running"));
}

#[test]
fn shows_this_device_and_peers_online_first() {
    let daemon = connected(prefs_with(json!({})), || reply(500, ""));
    let mut h = open(daemon.client.clone());
    let texts = wait_for(&mut h, shows("Connected"));
    position(&texts, "alice@example.com");
    position(&texts, "100.101.102.103");
    position(&texts, "1 OF 2 ONLINE");
    assert!(position(&texts, "router") < position(&texts, "alices-iphone"));
    position(&texts, "Exit node");
    position(&texts, "Key expired");
}

#[test]
fn the_switch_disconnects_keeping_settings() {
    let daemon = connected(prefs_with(json!({})), || {
        reply(200, &prefs_with(json!({ "WantRunning": false })))
    });
    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Connected"));
    let w = h.window();
    let switch = h.find_id(w, "connect").expect("the connection's switch");
    h.click(w, switch.center());
    h.settle(Duration::from_secs(5), |_| !daemon.changes().is_empty());
    let changes = daemon.changes();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert!(changes[0].starts_with("PATCH /localapi/v0/prefs "));
    assert_eq!(
        body(&changes[0]),
        json!({"WantRunning": false, "WantRunningSet": true})
    );
}

#[test]
fn settings_show_the_exit_node_in_use() {
    let prefs = prefs_with(json!({ "ExitNodeID": "nExit2CNTRL", "AdvertiseRoutes": null }));
    let daemon = connected(prefs, || reply(500, ""));
    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Connected"));
    let w = h.window();
    // Settings is the right half of the tabs.
    let tabs = h.find_id(w, "tabs").unwrap();
    h.click(w, (tabs.x0 + tabs.width() * 0.75, tabs.center().y).into());
    let texts = wait_for(&mut h, shows("Use exit node"));
    // The dropdown shows the device in use, and the peer list is gone.
    position(&texts, "router");
    assert!(!texts.iter().any(|t| t == "alices-iphone"), "{texts:?}");
    position(&texts, "Run as exit node");
}

#[test]
fn explains_how_to_become_the_operator() {
    let daemon = connected(prefs_with(json!({})), || reply(403, "access denied\n"));
    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Connected"));
    let w = h.window();
    let switch = h.find_id(w, "connect").unwrap();
    h.click(w, switch.center());
    let command = "sudo tailscale set --operator=$USER";
    wait_for(&mut h, shows(command));
    assert!(h.click_text(w, "Copy"));
    assert_eq!(h.platform.clipboard.as_deref(), Some(command));
}

#[test]
fn logging_in_opens_the_login_page() {
    let url = "https://login.tailscale.com/a/0123456789abc";
    let started = Arc::new(AtomicBool::new(false));
    let seen = started.clone();
    let daemon = FakeDaemon::start(move |method, path| match (method, path) {
        ("GET", "status") => {
            // No login page until a login starts.
            let mut status: serde_json::Value = serde_json::from_str(NEEDS_LOGIN).unwrap();
            if !seen.load(Ordering::SeqCst) {
                status["AuthURL"] = json!("");
            }
            reply(200, &status.to_string())
        }
        ("GET", "prefs") => reply(200, &prefs_with(json!({}))),
        ("POST", "login-interactive") => {
            seen.store(true, Ordering::SeqCst);
            reply(204, "")
        }
        _ => reply(500, ""),
    });
    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Log in to join a tailnet."));
    let w = h.window();
    assert!(h.platform.opened_urls.is_empty());
    assert!(h.click_text(w, "Log in"));
    wait_for(&mut h, shows(url));
    assert!(started.load(Ordering::SeqCst));
    assert_eq!(h.platform.opened_urls, [url]);
}
