//! The window against a fake tailscaled: what it shows, and what its
//! controls ask tailscaled for.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use aizome_kit::WindowState;
use aizome_kit::sidestep_ui::{Modifiers, NamedKey};
use aizome_kit::testing::Harness;
use serde_json::json;
use sukumo_tailscale::app::App;
use sukumo_tailscale::tailscale::Client;
use support::{FakeDaemon, NEEDS_LOGIN, RUNNING, body, prefs_with, profiles, reply};

/// A connected daemon whose prefs are `prefs`, answering changes with
/// `change`.
fn connected(prefs: String, change: fn() -> String) -> FakeDaemon {
    FakeDaemon::start(move |method, path| match (method, path) {
        ("GET", "status") => reply(200, RUNNING),
        ("GET", "prefs") => reply(200, &prefs),
        ("GET", accounts) if accounts.starts_with("profiles/") => profiles(accounts).unwrap(),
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

/// Show the settings, the right half of the tabs.
fn open_settings(h: &mut Harness<App>) {
    let w = h.window();
    let tabs = h.find_id(w, "tabs").unwrap();
    h.click(w, (tabs.x0 + tabs.width() * 0.75, tabs.center().y).into());
}

/// Choose the item `down` places below the chosen one in dropdown `id`.
fn choose(h: &mut Harness<App>, id: &str, down: usize) {
    let w = h.window();
    let dropdown = h.find_id(w, id).unwrap_or_else(|| panic!("no {id}"));
    h.click(w, dropdown.center());
    // The first arrow lands on the chosen item.
    for _ in 0..=down {
        h.named(w, NamedKey::ArrowDown, Modifiers::NONE);
    }
    h.named(w, NamedKey::Enter, Modifiers::NONE);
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
    open_settings(&mut h);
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
        ("GET", accounts) if accounts.starts_with("profiles/") => profiles(accounts).unwrap(),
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

#[test]
fn choosing_an_exit_node_asks_for_that_device() {
    let daemon = connected(prefs_with(json!({ "AdvertiseRoutes": null })), || {
        reply(200, &prefs_with(json!({})))
    });
    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Connected"));
    open_settings(&mut h);
    wait_for(&mut h, shows("None"));
    // None, then router: the only device that may be an exit node.
    choose(&mut h, "exit-node", 1);
    h.settle(Duration::from_secs(5), |_| !daemon.changes().is_empty());
    let changes = daemon.changes();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(body(&changes[0])["ExitNodeID"], "nExit2CNTRL");
}

#[test]
fn switches_accounts() {
    let daemon = connected(prefs_with(json!({})), || reply(204, ""));
    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Connected"));
    open_settings(&mut h);
    wait_for(&mut h, shows("alice@example.com"));
    choose(&mut h, "accounts", 1);
    h.settle(Duration::from_secs(5), |_| !daemon.changes().is_empty());
    let changes = daemon.changes();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert!(
        changes[0].starts_with("POST /localapi/v0/profiles/c3d4 "),
        "{}",
        changes[0]
    );
}

#[test]
fn offers_other_accounts_when_logged_out() {
    let daemon = FakeDaemon::start(|method, path| match (method, path) {
        ("GET", "status") => reply(200, NEEDS_LOGIN),
        ("GET", "prefs") => reply(200, &prefs_with(json!({}))),
        // Logged out, the account in use is a new, empty one.
        ("GET", "profiles/current") => reply(200, r#"{"ID": ""}"#),
        ("GET", "profiles/") => profiles("profiles/").unwrap(),
        _ => reply(500, ""),
    });
    let mut h = open(daemon.client.clone());
    let texts = wait_for(&mut h, shows("Or switch to"));
    position(&texts, "Choose an account");
}

#[test]
fn clicking_this_devices_ip_copies_it() {
    let daemon = connected(prefs_with(json!({})), || reply(500, ""));
    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Connected"));
    let w = h.window();
    assert!(h.click_text(w, "100.101.102.103"));
    assert_eq!(h.platform.clipboard.as_deref(), Some("100.101.102.103"));
    let texts = h.texts(w);
    position(&texts, "Copied");
    assert!(!texts.iter().any(|t| t == "100.101.102.103"), "{texts:?}");

    h.advance(Duration::from_millis(1500));
    let texts = h.texts(w);
    position(&texts, "100.101.102.103");
    assert!(!texts.iter().any(|t| t == "Copied"), "{texts:?}");
}

#[test]
fn clicking_a_peers_ip_copies_it_and_resets_confirmation_timer() {
    let daemon = connected(prefs_with(json!({})), || reply(500, ""));
    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Connected"));
    let w = h.window();

    assert!(h.click_text(w, "100.64.0.2"));
    assert_eq!(h.platform.clipboard.as_deref(), Some("100.64.0.2"));
    position(&h.texts(w), "Copied");

    // Click another peer before the first confirmation expires: the first IP
    // comes back and the previous timer is cancelled so it doesn't clear early.
    h.advance(Duration::from_millis(1000));
    assert!(h.click_text(w, "100.64.0.3"));
    assert_eq!(h.platform.clipboard.as_deref(), Some("100.64.0.3"));
    let texts = h.texts(w);
    position(&texts, "100.64.0.2");
    position(&texts, "Copied");
    assert!(!texts.iter().any(|t| t == "100.64.0.3"), "{texts:?}");

    // Past the first timer's deadline, the second confirmation is still up.
    h.advance(Duration::from_millis(1000));
    let texts = h.texts(w);
    position(&texts, "Copied");
    assert!(!texts.iter().any(|t| t == "100.64.0.3"), "{texts:?}");

    // Once the second timer elapses, the IP returns.
    h.advance(Duration::from_millis(500));
    let texts = h.texts(w);
    position(&texts, "100.64.0.3");
    assert!(!texts.iter().any(|t| t == "Copied"), "{texts:?}");
}

#[test]
fn unchanged_polls_skip_view_refresh_even_when_traffic_counters_change() {
    let bytes = Arc::new(AtomicU64::new(0));
    let all_online = Arc::new(AtomicBool::new(false));
    let (bytes_seen, online_seen) = (bytes.clone(), all_online.clone());
    let daemon = FakeDaemon::start(move |method, path| match (method, path) {
        ("GET", "status") => {
            let mut status: serde_json::Value = serde_json::from_str(RUNNING).unwrap();
            let n = bytes_seen.fetch_add(1024, Ordering::SeqCst);
            status["Self"]["RxBytes"] = json!(n);
            status["Self"]["TxBytes"] = json!(n * 2);
            if let Some(peers) = status["Peer"].as_object_mut() {
                for peer in peers.values_mut() {
                    peer["RxBytes"] = json!(n);
                    peer["TxBytes"] = json!(n * 2);
                    if online_seen.load(Ordering::SeqCst) {
                        peer["Online"] = json!(true);
                    }
                }
            }
            reply(200, &status.to_string())
        }
        ("GET", "prefs") => reply(200, &prefs_with(json!({}))),
        ("GET", accounts) if accounts.starts_with("profiles/") => profiles(accounts).unwrap(),
        _ => reply(500, ""),
    });

    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("1 OF 2 ONLINE"));
    h.platform.damage.clear();

    // Advance through two full poll intervals: the second poll can only start
    // once the first one's Msg::Polled has been handled, proving at least one
    // unchanged poll completed without triggering any redraw damage.
    let before = daemon.requests().len();
    h.advance(Duration::from_millis(2500));
    assert!(h.settle(Duration::from_secs(5), |_| daemon.requests().len()
        >= before + 4));
    h.advance(Duration::from_millis(2500));
    assert!(h.settle(Duration::from_secs(5), |_| daemon.requests().len()
        >= before + 8));
    h.settle(Duration::from_millis(50), |_| false);
    assert!(h.platform.damage.is_empty(), "{:?}", h.platform.damage);

    // Once a rendered field actually changes, the next poll updates the view.
    all_online.store(true, Ordering::SeqCst);
    h.advance(Duration::from_millis(2500));
    wait_for(&mut h, shows("2 OF 2 ONLINE"));
    assert!(!h.platform.damage.is_empty());
}

#[test]
fn suspending_the_window_pauses_polling_and_resuming_polls_immediately() {
    let all_online = Arc::new(AtomicBool::new(false));
    let online_seen = all_online.clone();
    let daemon = FakeDaemon::start(move |method, path| match (method, path) {
        ("GET", "status") => {
            let mut status: serde_json::Value = serde_json::from_str(RUNNING).unwrap();
            if online_seen.load(Ordering::SeqCst)
                && let Some(peers) = status["Peer"].as_object_mut()
            {
                for peer in peers.values_mut() {
                    peer["Online"] = json!(true);
                }
            }
            reply(200, &status.to_string())
        }
        ("GET", "prefs") => reply(200, &prefs_with(json!({}))),
        ("GET", accounts) if accounts.starts_with("profiles/") => profiles(accounts).unwrap(),
        _ => reply(500, ""),
    });

    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("1 OF 2 ONLINE"));
    let w = h.window();
    assert_eq!(h.platform.pending_timers(), 1);

    // Suspending cancels the poll timer and stops further requests.
    h.window_state(
        w,
        WindowState {
            suspended: true,
            ..Default::default()
        },
    );
    assert_eq!(h.platform.pending_timers(), 0);
    let requests_before = daemon.requests().len();
    all_online.store(true, Ordering::SeqCst);
    h.advance(Duration::from_secs(10));
    h.settle(Duration::from_millis(50), |_| false);
    assert_eq!(daemon.requests().len(), requests_before);

    // Resuming restarts the timer and polls immediately without waiting for POLL.
    h.window_state(
        w,
        WindowState {
            suspended: false,
            ..Default::default()
        },
    );
    assert_eq!(h.platform.pending_timers(), 1);
    wait_for(&mut h, shows("2 OF 2 ONLINE"));
}
