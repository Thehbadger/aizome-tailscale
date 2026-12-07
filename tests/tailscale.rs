//! The LocalAPI client: its parsing of what tailscaled sends, against
//! replies captured from tailscaled 1.104 (and a connected one written to
//! its schema), and its requests, against a fake tailscaled on a socket.

mod support;

use std::net::IpAddr;

use aizome_tailscale::tailscale::{BackendState, Client, Error, Prefs, Setting, Status};
use support::{FakeDaemon, NEEDS_LOGIN, PREFS, RUNNING, body, reply, socket_path};

#[test]
fn parses_a_connected_status() {
    let s: Status = serde_json::from_str(RUNNING).unwrap();
    assert_eq!(s.backend_state, BackendState::Running);
    assert_eq!(
        s.tailscale_ips[0],
        "100.101.102.103".parse::<IpAddr>().unwrap()
    );
    let this = s.this_device.as_ref().unwrap();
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
    assert!(!router.is_mullvad() && !phone.is_mullvad());
    assert_eq!(s.users[&phone.user_id].display_name, "Alice Example");
}

#[test]
fn parses_mullvad_exit_nodes_and_their_locations() {
    let mut raw: serde_json::Value = serde_json::from_str(RUNNING).unwrap();
    raw["Peer"]["nodekey:4444444444444444444444444444444444444444444444444444444444444444"] = serde_json::json!({
        "ID": "nMullvadUS1",
        "HostName": "us-lax-wg-102",
        "DNSName": "us-lax-wg-102.mullvad.ts.net.",
        "OS": "linux",
        "TailscaleIPs": ["100.108.108.45"],
        "Tags": ["tag:mullvad-exit-node"],
        "Online": true,
        "ExitNodeOption": true,
        "Location": {
            "Country": "United States",
            "CountryCode": "US",
            "City": "Los Angeles, CA",
            "CityCode": "LAX",
            "Priority": 100
        }
    });
    let s: Status = serde_json::from_value(raw).unwrap();
    let mullvad = s
        .peers
        .values()
        .find(|p| p.id == "nMullvadUS1")
        .expect("mullvad peer");
    assert!(mullvad.is_mullvad());
    let loc = mullvad.location.as_ref().expect("location");
    assert_eq!(loc.country, "United States");
    assert_eq!(loc.country_code, "US");
    assert_eq!(loc.city, "Los Angeles, CA");
    assert_eq!(loc.city_code, "LAX");
    assert_eq!(loc.priority, 100);

    // Non-ASCII characters (like curly apostrophes in iOS/macOS hostnames)
    // must not panic when checking the Mullvad suffix.
    let unicode_peer: aizome_tailscale::tailscale::Peer =
        serde_json::from_value(serde_json::json!({
            "HostName": "Alice\u{2019}s MacBook Pro",
            "DNSName": "alices-macbook-pro.example-tailnet.ts.net.",
        }))
        .unwrap();
    assert!(!unicode_peer.is_mullvad());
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
    let daemon = FakeDaemon::start(|_, _| reply(200, RUNNING));
    let s = daemon.client.status().unwrap();
    assert_eq!(s.peers.len(), 2);
    let requests = daemon.requests();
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
    let daemon = FakeDaemon::start(|method, path| match (method, path) {
        ("PATCH", _) => reply(403, "access denied\n"),
        ("POST", "login-interactive") => reply(
            400,
            r#"{"Error":"Cannot advertise an exit node and use an exit node at the same time."}"#,
        ),
        _ => reply(404, "profile not found\n"),
    });
    assert!(matches!(
        daemon.client.disconnect(),
        Err(Error::AccessDenied)
    ));
    match daemon.client.login() {
        Err(Error::Api { code: 400, message }) => assert_eq!(
            message,
            "Cannot advertise an exit node and use an exit node at the same time."
        ),
        other => panic!("{other:?}"),
    }
    match daemon.client.switch_profile("zzz") {
        Err(Error::Api { code: 404, message }) => assert_eq!(message, "profile not found"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn connecting_only_changes_want_running() {
    let daemon = FakeDaemon::start(|_, _| reply(200, PREFS));
    daemon.client.connect().unwrap();
    let requests = daemon.requests();
    assert!(requests[0].starts_with("PATCH /localapi/v0/prefs HTTP/1.0\r\n"));
    assert_eq!(
        body(&requests[0]),
        serde_json::json!({"WantRunning": true, "WantRunningSet": true})
    );
}

#[test]
fn choosing_an_exit_node_replaces_one_chosen_by_ip() {
    let daemon = FakeDaemon::start(|_, _| reply(200, PREFS));
    daemon
        .client
        .set(&Setting::ExitNode(Some("nExit2CNTRL".into())))
        .unwrap();
    assert_eq!(
        body(&daemon.requests()[0]),
        serde_json::json!({"ExitNodeID": "nExit2CNTRL", "ExitNodeIDSet": true, "ExitNodeIP": "", "ExitNodeIPSet": true})
    );
}

#[test]
fn advertising_an_exit_node_keeps_other_subnets() {
    let advertised = |routes: serde_json::Value| {
        let prefs = serde_json::json!({ "AdvertiseRoutes": routes }).to_string();
        FakeDaemon::start(move |_, _| reply(200, &prefs))
    };

    let daemon = advertised(serde_json::json!(["::/0", "10.0.0.0/8", "0.0.0.0/0"]));
    daemon
        .client
        .set(&Setting::AdvertiseExitNode(false))
        .unwrap();
    let requests = daemon.requests();
    assert!(requests[0].starts_with("GET /localapi/v0/prefs "));
    assert_eq!(
        body(&requests[1]),
        serde_json::json!({"AdvertiseRoutes": ["10.0.0.0/8"], "AdvertiseRoutesSet": true})
    );

    let daemon = advertised(serde_json::json!(["10.0.0.0/8"]));
    daemon
        .client
        .set(&Setting::AdvertiseExitNode(true))
        .unwrap();
    assert_eq!(
        body(&daemon.requests()[1]),
        serde_json::json!({"AdvertiseRoutes": ["10.0.0.0/8", "0.0.0.0/0", "::/0"], "AdvertiseRoutesSet": true})
    );
}

#[test]
fn suggests_an_exit_node_and_handles_empty_suggestion() {
    let daemon = FakeDaemon::start(|_, path| match path {
        "suggest-exit-node" => reply(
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
        "suggest-exit-node?probe=true" => reply(200, r#"{"ID": "", "Name": ""}"#),
        _ => reply(404, ""),
    });

    let suggestion = daemon
        .client
        .suggest_exit_node()
        .unwrap()
        .expect("suggestion");
    assert_eq!(suggestion.id, "nMullvadNYC");
    assert_eq!(suggestion.name, "us-nyc-wg-301.mullvad.ts.net.");
    let loc = suggestion.location.expect("location");
    assert_eq!(loc.city, "New York, NY");
    assert_eq!(loc.country, "United States");

    assert_eq!(daemon.client.suggest_exit_node_with_probe().unwrap(), None);

    let requests = daemon.requests();
    assert!(requests[0].starts_with("GET /localapi/v0/suggest-exit-node HTTP/1.0\r\n"));
    assert!(requests[1].starts_with("GET /localapi/v0/suggest-exit-node?probe=true HTTP/1.0\r\n"));
}
