//! The window against a fake tailscaled: what it shows, and what its
//! controls ask tailscaled for.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use aizome_kit::WindowState;
use aizome_kit::sidestep_ui::{Modifiers, NamedKey, PointerButton};
use aizome_kit::testing::Harness;
use aizome_tailscale::app::App;
use aizome_tailscale::tailscale::Client;
use serde_json::json;
use support::{FakeDaemon, NEEDS_LOGIN, RUNNING, body, prefs_with, profiles, reply};

/// A connected daemon whose prefs are `prefs`, answering changes with
/// `change`.
fn connected(prefs: String, change: fn() -> String) -> FakeDaemon {
    FakeDaemon::start(move |method, path| match (method, path) {
        ("GET", "status") => reply(200, RUNNING),
        ("GET", "prefs") => reply(200, &prefs),
        ("GET", accounts) if accounts.starts_with("profiles/") => profiles(accounts).unwrap(),
        ("GET", "suggest-exit-node") => reply(200, "{}"),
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

/// Open the exit node picker from Settings.
fn open_exit_node_picker(h: &mut Harness<App>) {
    let w = h.window();
    let button = h.find_id(w, "exit-node").expect("exit-node button");
    h.click(w, button.center());
}

/// Switch the exit node picker's source (`0` for Tailnet, `1` for Mullvad).
fn select_exit_node_source(h: &mut Harness<App>, index: usize) {
    let w = h.window();
    let seg = h
        .find_id(w, "exit-node-source")
        .expect("exit-node-source segmented control");
    let fraction = if index == 0 { 0.25 } else { 0.75 };
    h.click(w, (seg.x0 + seg.width() * fraction, seg.center().y).into());
}

/// `RUNNING` status augmented with several Mullvad VPN exit nodes.
fn running_with_mullvad() -> String {
    let mut status: serde_json::Value = serde_json::from_str(RUNNING).unwrap();
    let peers = status["Peer"].as_object_mut().unwrap();
    let mullvad_nodes = [
        (
            "nodekey:m1",
            "nMullvadLAXLow",
            "us-lax-wg-101",
            "100.108.108.1",
            "United States",
            "US",
            "Los Angeles, CA",
            "LAX",
            50,
        ),
        (
            "nodekey:m2",
            "nMullvadLAXHigh",
            "us-lax-wg-102",
            "100.108.108.2",
            "United States",
            "US",
            "Los Angeles, CA",
            "LAX",
            100,
        ),
        (
            "nodekey:m3",
            "nMullvadNYC",
            "us-nyc-wg-301",
            "100.108.108.3",
            "United States",
            "US",
            "New York, NY",
            "NYC",
            100,
        ),
        (
            "nodekey:m4",
            "nMullvadJP",
            "jp-tyo-wg-201",
            "100.108.108.4",
            "Japan",
            "JP",
            "Tokyo",
            "TYO",
            100,
        ),
        (
            "nodekey:m5",
            "nMullvadNL",
            "nl-ams-wg-001",
            "100.108.108.5",
            "Netherlands",
            "NL",
            "Amsterdam",
            "AMS",
            100,
        ),
    ];
    for (key, id, host, ip, country, cc, city, city_code, priority) in mullvad_nodes {
        peers.insert(
            key.to_owned(),
            json!({
                "ID": id,
                "HostName": host,
                "DNSName": format!("{host}.mullvad.ts.net."),
                "OS": "linux",
                "TailscaleIPs": [ip],
                "Tags": ["tag:mullvad-exit-node"],
                "Online": true,
                "ExitNode": false,
                "ExitNodeOption": true,
                "Location": {
                    "Country": country,
                    "CountryCode": cc,
                    "City": city,
                    "CityCode": city_code,
                    "Priority": priority,
                }
            }),
        );
    }
    status.to_string()
}

/// A connected daemon with a custom status JSON and prefs JSON.
fn connected_with(status: String, prefs: String, change: fn() -> String) -> FakeDaemon {
    FakeDaemon::start(move |method, path| match (method, path) {
        ("GET", "status") => reply(200, &status),
        ("GET", "prefs") => reply(200, &prefs),
        ("GET", accounts) if accounts.starts_with("profiles/") => profiles(accounts).unwrap(),
        ("GET", "suggest-exit-node") => reply(200, "{}"),
        _ => change(),
    })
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
    open_exit_node_picker(&mut h);
    wait_for(&mut h, shows("router"));
    let w = h.window();
    assert!(h.click_text(w, "router"));
    h.settle(Duration::from_secs(5), |_| !daemon.changes().is_empty());
    let changes = daemon.changes();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(body(&changes[0])["ExitNodeID"], "nExit2CNTRL");
}

#[test]
fn mullvad_exit_nodes_do_not_pollute_devices_or_tailnet_exit_nodes() {
    let daemon = connected_with(
        running_with_mullvad(),
        prefs_with(json!({ "AdvertiseRoutes": null })),
        || reply(500, ""),
    );
    let mut h = open(daemon.client.clone());
    let texts = wait_for(&mut h, shows("Connected"));

    // Devices tab only counts and shows tailnet devices, never Mullvad VPN nodes.
    position(&texts, "1 OF 2 ONLINE");
    position(&texts, "router");
    position(&texts, "alices-iphone");
    assert!(
        !texts
            .iter()
            .any(|t| t.contains("mullvad") || t.contains("us-lax") || t.contains("jp-tyo")),
        "Mullvad nodes leaked into Devices tab: {texts:?}"
    );

    // Exit node picker defaults to Tailnet exit nodes so Mullvad nodes don't
    // pollute the user's own exit nodes list.
    open_settings(&mut h);
    wait_for(&mut h, shows("Use exit node"));
    open_exit_node_picker(&mut h);
    let texts = wait_for(&mut h, shows("1 TAILNET EXIT NODE"));
    position(&texts, "router");
    position(&texts, "None");
    assert!(
        !texts
            .iter()
            .any(|t| t.contains("us-lax") || t.contains("Tokyo") || t.contains("Amsterdam")),
        "Mullvad nodes leaked into Tailnet exit nodes: {texts:?}"
    );
}

#[test]
fn filtering_mullvad_exit_nodes_by_country_city_and_search() {
    let daemon = connected_with(
        running_with_mullvad(),
        prefs_with(json!({ "AdvertiseRoutes": null })),
        || reply(200, &prefs_with(json!({ "ExitNodeID": "nMullvadJP" }))),
    );
    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Connected"));
    open_settings(&mut h);
    wait_for(&mut h, shows("Use exit node"));
    open_exit_node_picker(&mut h);
    wait_for(&mut h, shows("1 TAILNET EXIT NODE"));

    // Switch to Mullvad exit nodes: highest priority comes first within a city.
    select_exit_node_source(&mut h, 1);
    let texts = wait_for(&mut h, shows("5 MULLVAD EXIT NODES"));
    assert!(
        position(&texts, "us-lax-wg-102") < position(&texts, "us-lax-wg-101"),
        "expected higher-priority server first: {texts:?}"
    );

    // Filter by country: "All countries", "Japan", "Netherlands", "United States" (index 3).
    choose(&mut h, "exit-node-country", 3);
    let texts = wait_for(&mut h, shows("3 OF 5 MATCHING"));
    position(&texts, "us-lax-wg-102");
    position(&texts, "us-nyc-wg-301");
    assert!(!texts.iter().any(|t| t == "jp-tyo-wg-201"), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "nl-ams-wg-001"), "{texts:?}");

    // Filter by city within United States: "All cities", "Los Angeles, CA", "New York, NY" (index 2).
    choose(&mut h, "exit-node-city", 2);
    let texts = wait_for(&mut h, shows("1 OF 5 MATCHING"));
    position(&texts, "us-nyc-wg-301");
    assert!(!texts.iter().any(|t| t == "us-lax-wg-102"), "{texts:?}");

    // Reset filters by typing a non-matching query and pressing Clear filters.
    let w = h.window();
    let search = h.find_id(w, "exit-node-search").expect("search field");
    h.click(w, search.center());
    h.type_text(w, "mars");
    wait_for(&mut h, shows("No matching exit nodes."));
    assert!(h.click_text(w, "Clear filters"));
    wait_for(&mut h, shows("5 MULLVAD EXIT NODES"));

    // Filter by search text (city + country code) and click the result.
    let search = h.find_id(w, "exit-node-search").expect("search field");
    h.click(w, search.center());
    h.type_text(w, "jp tokyo");
    let texts = wait_for(&mut h, shows("1 OF 5 MATCHING"));
    position(&texts, "Tokyo, Japan");
    position(&texts, "jp-tyo-wg-201");
    assert!(h.click_text(w, "jp-tyo-wg-201"));

    h.settle(Duration::from_secs(5), |_| !daemon.changes().is_empty());
    let changes = daemon.changes();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(body(&changes[0])["ExitNodeID"], "nMullvadJP");
}

#[test]
fn submitting_search_selects_top_match_and_turn_off_clears_active_mullvad_node() {
    let daemon = connected_with(
        running_with_mullvad(),
        prefs_with(json!({ "AdvertiseRoutes": null })),
        || reply(200, &prefs_with(json!({ "ExitNodeID": "nMullvadNL" }))),
    );
    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Connected"));
    open_settings(&mut h);
    wait_for(&mut h, shows("Use exit node"));
    open_exit_node_picker(&mut h);
    wait_for(&mut h, shows("1 TAILNET EXIT NODE"));
    select_exit_node_source(&mut h, 1);
    wait_for(&mut h, shows("5 MULLVAD EXIT NODES"));

    // Wait for the background suggestion lookup to finish before clicking controls.
    assert!(h.settle(Duration::from_secs(5), |_| {
        daemon
            .requests()
            .iter()
            .any(|r| r.starts_with("GET /localapi/v0/suggest-exit-node "))
    }));

    let w = h.window();
    let search = h.find_id(w, "exit-node-search").expect("search field");
    h.click(w, search.center());
    h.type_text(w, "amsterdam");
    wait_for(&mut h, shows("1 OF 5 MATCHING"));
    h.named(w, NamedKey::Enter, Modifiers::NONE);

    h.settle(Duration::from_secs(5), |_| !daemon.changes().is_empty());
    assert_eq!(body(&daemon.changes()[0])["ExitNodeID"], "nMullvadNL");

    // With a Mullvad exit node active, Settings shows its city + node name,
    // opening the picker starts on the Mullvad source, and Turn off clears it.
    let daemon = connected_with(
        running_with_mullvad(),
        prefs_with(json!({ "ExitNodeID": "nMullvadJP", "AdvertiseRoutes": null })),
        || reply(200, &prefs_with(json!({ "ExitNodeID": "" }))),
    );
    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Connected"));
    open_settings(&mut h);
    wait_for(&mut h, shows("Tokyo · jp-tyo-wg-201"));
    open_exit_node_picker(&mut h);
    wait_for(&mut h, shows("5 MULLVAD EXIT NODES"));
    let w = h.window();
    assert!(h.click_text(w, "Turn off"));
    h.settle(Duration::from_secs(5), |_| !daemon.changes().is_empty());
    assert_eq!(body(&daemon.changes()[0])["ExitNodeID"], "");
}

#[test]
fn exit_node_picker_shows_suggested_exit_node_and_can_use_or_refresh_it() {
    let status = running_with_mullvad();
    let prefs = prefs_with(json!({ "AdvertiseRoutes": null }));
    let daemon = FakeDaemon::start(move |method, path| match (method, path) {
        ("GET", "status") => reply(200, &status),
        ("GET", "prefs") => reply(200, &prefs),
        ("GET", accounts) if accounts.starts_with("profiles/") => profiles(accounts).unwrap(),
        ("GET", "suggest-exit-node") => reply(
            200,
            r#"{
                "ID": "nMullvadNYC",
                "Name": "us-nyc-wg-301.mullvad.ts.net.",
                "Location": {
                    "Country": "United States",
                    "CountryCode": "US",
                    "City": "New York, NY",
                    "CityCode": "NYC",
                    "Priority": 100
                }
            }"#,
        ),
        ("GET", "suggest-exit-node?probe=true") => reply(
            200,
            r#"{
                "ID": "nMullvadJP",
                "Name": "jp-tyo-wg-201.mullvad.ts.net.",
                "Location": {
                    "Country": "Japan",
                    "CountryCode": "JP",
                    "City": "Tokyo",
                    "CityCode": "TYO",
                    "Priority": 100
                }
            }"#,
        ),
        ("PATCH", "prefs") => reply(200, &prefs_with(json!({ "ExitNodeID": "nMullvadJP" }))),
        _ => reply(500, ""),
    });

    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Connected"));
    open_settings(&mut h);
    wait_for(&mut h, shows("Use exit node"));
    open_exit_node_picker(&mut h);

    // Initial suggestion loads automatically when opening the picker.
    let texts = wait_for(&mut h, shows("Suggested"));
    position(&texts, "New York, NY, United States");
    position(&texts, "us-nyc-wg-301");
    position(&texts, "Use");

    // Refresh probes tailscaled for an updated suggestion.
    let w = h.window();
    let refresh = h
        .find_id(w, "exit-node-suggest-refresh")
        .expect("refresh suggestion button");
    h.click(w, refresh.center());
    let texts = wait_for(&mut h, shows("Tokyo, Japan"));
    position(&texts, "jp-tyo-wg-201");

    // Clicking Use selects the suggested exit node.
    let use_btn = h
        .find_id(w, "use-suggested-exit-node")
        .expect("use suggested button");
    h.click(w, use_btn.center());
    h.settle(Duration::from_secs(5), |_| !daemon.changes().is_empty());
    assert_eq!(body(&daemon.changes()[0])["ExitNodeID"], "nMullvadJP");

    // When the suggested node is already active, the card shows Active instead of Use.
    let status = running_with_mullvad();
    let prefs = prefs_with(json!({ "ExitNodeID": "nMullvadNYC", "AdvertiseRoutes": null }));
    let daemon = FakeDaemon::start(move |method, path| match (method, path) {
        ("GET", "status") => reply(200, &status),
        ("GET", "prefs") => reply(200, &prefs),
        ("GET", accounts) if accounts.starts_with("profiles/") => profiles(accounts).unwrap(),
        ("GET", "suggest-exit-node") => reply(
            200,
            r#"{"ID": "nMullvadNYC", "Name": "us-nyc-wg-301.mullvad.ts.net."}"#,
        ),
        _ => reply(500, ""),
    });
    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Connected"));
    open_settings(&mut h);
    wait_for(&mut h, shows("New York, NY · us-nyc-wg-301"));
    open_exit_node_picker(&mut h);
    let texts = wait_for(&mut h, shows("Active"));
    position(&texts, "Suggested");
    assert!(!texts.iter().any(|t| t == "Use"), "{texts:?}");
}

#[test]
fn dragging_exit_node_scrollbar_scrolls_without_selecting_a_node() {
    let mut status: serde_json::Value = serde_json::from_str(RUNNING).unwrap();
    let peers = status["Peer"].as_object_mut().unwrap();
    for i in 0..40 {
        let host = format!("se-sto-wg-{i:02}");
        peers.insert(
            format!("nodekey:scroll-{i}"),
            json!({
                "ID": format!("nScroll{i:02}"),
                "HostName": host,
                "DNSName": format!("{host}.mullvad.ts.net."),
                "OS": "linux",
                "TailscaleIPs": [format!("100.108.1.{i}")],
                "Tags": ["tag:mullvad-exit-node"],
                "Online": true,
                "ExitNode": false,
                "ExitNodeOption": true,
                "Location": {
                    "Country": "Sweden",
                    "CountryCode": "SE",
                    "City": "Stockholm",
                    "CityCode": "STO",
                    "Priority": 100 - i,
                }
            }),
        );
    }

    let daemon = connected_with(
        status.to_string(),
        prefs_with(json!({ "AdvertiseRoutes": null })),
        || reply(200, &prefs_with(json!({}))),
    );
    let mut h = open(daemon.client.clone());
    wait_for(&mut h, shows("Connected"));
    open_settings(&mut h);
    wait_for(&mut h, shows("Use exit node"));
    open_exit_node_picker(&mut h);
    select_exit_node_source(&mut h, 1);
    let initial = wait_for(&mut h, shows("40 MULLVAD EXIT NODES"));
    position(&initial, "se-sto-wg-00");
    assert!(!initial.iter().any(|t| t == "se-sto-wg-39"), "{initial:?}");

    // Drag the vertical scrollbar thumb from the top of the list to the bottom.
    let w = h.window();
    let list = h.find_id(w, "exit-node-list").expect("exit-node-list");
    let bar_x = list.x1 - 5.0;
    h.press(w, (bar_x, list.y0 + 10.0).into(), PointerButton::Left, 1);
    h.move_to(w, (bar_x, list.y1 - 10.0).into());
    h.release(w, (bar_x, list.y1 - 10.0).into(), PointerButton::Left);
    h.settle(Duration::from_millis(50), |_| false);

    // Dragging the scrollbar must not select any exit node and must scroll to the bottom.
    assert!(daemon.changes().is_empty(), "{:?}", daemon.changes());
    let scrolled = h.texts(w);
    position(&scrolled, "se-sto-wg-39");
    assert!(
        !scrolled.iter().any(|t| t == "se-sto-wg-00"),
        "{scrolled:?}"
    );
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
