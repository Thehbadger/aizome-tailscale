//! What tailscaled's LocalAPI sends back, as far as the app uses it. The
//! names follow tailscale's Go types (`ipnstate.Status`, `ipn.Prefs`,
//! `ipn.LoginProfile`); fields the app doesn't use are ignored, and fields
//! a daemon leaves out or sends as `null` come out empty.

use std::collections::HashMap;
use std::net::IpAddr;

use serde::{Deserialize, Deserializer};

/// `GET /localapi/v0/status`, the same JSON as `tailscale status --json`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Status {
    #[serde(rename = "Version")]
    pub version: String,
    #[serde(rename = "BackendState")]
    pub backend_state: BackendState,
    /// Where to log in, while a login is waiting for the user. Normally this is an empty string, as we don't need to perform the login flow.
    #[serde(rename = "AuthURL")]
    pub auth_url: String,
    #[serde(rename = "TailscaleIPs", deserialize_with = "nullable")]
    pub tailscale_ips: Vec<IpAddr>,
    /// This device.
    #[serde(rename = "Self")]
    pub this_device: Option<Peer>,
    /// The exit node traffic goes through, when one is in use.
    #[serde(rename = "ExitNodeStatus")]
    pub exit_node: Option<ExitNodeStatus>,
    /// Problems the daemon reports, in words for people.
    #[serde(rename = "Health", deserialize_with = "nullable")]
    pub health: Vec<String>,
    #[serde(rename = "CurrentTailnet")]
    pub tailnet: Option<Tailnet>,
    /// The other devices, by node key.
    #[serde(rename = "Peer", deserialize_with = "nullable")]
    pub peers: HashMap<String, Peer>,
    /// The owners of this device and its peers, by user ID.
    #[serde(rename = "User", deserialize_with = "nullable")]
    pub users: HashMap<i64, User>,
}

/// Where the daemon is between logged out and connected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub enum BackendState {
    #[default]
    NoState,
    NeedsLogin,
    /// Logged in, waiting for an admin to approve the device.
    NeedsMachineAuth,
    /// Logged in, disconnected.
    Stopped,
    Starting,
    Running,
    /// A state from a newer daemon.
    #[serde(other)]
    Unknown,
}

/// A device on the tailnet (`ipnstate.PeerStatus`).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Peer {
    /// The stable node ID, which exit nodes are chosen by.
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(rename = "HostName")]
    pub host_name: String,
    /// The MagicDNS name, with a trailing dot.
    #[serde(rename = "DNSName")]
    pub dns_name: String,
    #[serde(rename = "OS")]
    pub os: String,
    #[serde(rename = "UserID")]
    pub user_id: i64,
    #[serde(rename = "TailscaleIPs", deserialize_with = "nullable")]
    pub tailscale_ips: Vec<IpAddr>,
    #[serde(rename = "Tags", deserialize_with = "nullable")]
    pub tags: Vec<String>,
    /// Subnets it routes for the tailnet.
    #[serde(rename = "PrimaryRoutes", deserialize_with = "nullable")]
    pub primary_routes: Vec<String>,
    /// The address it's reached at directly, if any.
    #[serde(rename = "CurAddr")]
    pub cur_addr: String,
    /// The DERP region it's relayed through otherwise.
    #[serde(rename = "Relay")]
    pub relay: String,
    #[serde(rename = "RxBytes")]
    pub rx_bytes: i64,
    #[serde(rename = "TxBytes")]
    pub tx_bytes: i64,
    /// RFC 3339; year 1 while it's online.
    #[serde(rename = "LastSeen")]
    pub last_seen: String,
    #[serde(rename = "Online")]
    pub online: bool,
    /// Whether it's the exit node in use.
    #[serde(rename = "ExitNode")]
    pub exit_node: bool,
    /// Whether it may be used as an exit node.
    #[serde(rename = "ExitNodeOption")]
    pub exit_node_option: bool,
    #[serde(rename = "Active")]
    pub active: bool,
    #[serde(rename = "Expired")]
    pub expired: bool,
    #[serde(rename = "KeyExpiry")]
    pub key_expiry: Option<String>,
    /// Geographic location, populated for location-based exit nodes such as
    /// Mullvad VPN servers (`tailcfg.Location`).
    #[serde(rename = "Location")]
    pub location: Option<Location>,
}

impl Peer {
    /// Whether this peer is a Mullvad VPN exit node rather than a device on a
    /// tailnet.
    pub fn is_mullvad(&self) -> bool {
        let has_mullvad_suffix = |s: &str| {
            let bytes = s.trim_end_matches('.').as_bytes();
            const SUFFIX: &[u8] = b".mullvad.ts.net";
            bytes.len() > SUFFIX.len()
                && bytes[bytes.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX)
        };
        has_mullvad_suffix(&self.dns_name)
            || has_mullvad_suffix(&self.host_name)
            || self.tags.iter().any(|t| t == "tag:mullvad-exit-node")
            || self.os.eq_ignore_ascii_case("mullvad")
    }
}

/// Geographic metadata on a peer (`tailcfg.Location`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Location {
    #[serde(rename = "Country")]
    pub country: String,
    #[serde(rename = "CountryCode")]
    pub country_code: String,
    #[serde(rename = "City")]
    pub city: String,
    #[serde(rename = "CityCode")]
    pub city_code: String,
    #[serde(rename = "Priority")]
    pub priority: i32,
}

/// `GET /localapi/v0/suggest-exit-node` (`apitype.ExitNodeSuggestionResponse`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ExitNodeSuggestion {
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Location")]
    pub location: Option<Location>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ExitNodeStatus {
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(rename = "Online")]
    pub online: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Tailnet {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "MagicDNSSuffix")]
    pub magic_dns_suffix: String,
    #[serde(rename = "MagicDNSEnabled")]
    pub magic_dns_enabled: bool,
}

/// `tailcfg.UserProfile`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct User {
    #[serde(rename = "ID")]
    pub id: i64,
    #[serde(rename = "LoginName")]
    pub login_name: String,
    #[serde(rename = "DisplayName")]
    pub display_name: String,
}

/// `GET /localapi/v0/prefs`: the settings the app shows (`ipn.Prefs`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Prefs {
    #[serde(rename = "WantRunning")]
    pub want_running: bool,
    #[serde(rename = "LoggedOut")]
    pub logged_out: bool,
    /// Accept subnet routes other devices advertise (`--accept-routes`).
    #[serde(rename = "RouteAll")]
    pub route_all: bool,
    #[serde(rename = "ShieldsUp")]
    pub shields_up: bool,
    /// Accept the tailnet's DNS settings (`--accept-dns`).
    #[serde(rename = "CorpDNS")]
    pub corp_dns: bool,
    #[serde(rename = "ExitNodeID")]
    pub exit_node_id: String,
    #[serde(rename = "ExitNodeIP")]
    pub exit_node_ip: String,
    #[serde(rename = "ExitNodeAllowLANAccess")]
    pub exit_node_allow_lan_access: bool,
    #[serde(rename = "AdvertiseRoutes", deserialize_with = "nullable")]
    pub advertise_routes: Vec<String>,
    #[serde(rename = "Hostname")]
    pub hostname: String,
}

impl Prefs {
    /// Whether this device offers itself as an exit node: it advertises
    /// both default routes.
    pub fn advertises_exit_node(&self) -> bool {
        DEFAULT_ROUTES
            .iter()
            .all(|r| self.advertise_routes.iter().any(|a| a == r))
    }
}

/// The routes an exit node advertises.
pub(crate) const DEFAULT_ROUTES: [&str; 2] = ["0.0.0.0/0", "::/0"];

/// An account this device can switch to (`ipn.LoginProfile`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Profile {
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "NetworkProfile")]
    pub network: NetworkProfile,
    #[serde(rename = "UserProfile")]
    pub user: User,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct NetworkProfile {
    #[serde(rename = "MagicDNSName")]
    pub magic_dns_name: String,
    #[serde(rename = "DomainName")]
    pub domain_name: String,
    #[serde(rename = "DisplayName")]
    pub display_name: String,
}

/// `null` as the empty value: Go encodes empty slices and maps as `null`.
fn nullable<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}
