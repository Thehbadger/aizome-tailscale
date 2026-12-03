//! The window: the connection's state, this device, and the tailnet's
//! other devices, polled from tailscaled.

use std::sync::Arc;
use std::time::Duration;

use aizome_kit::prelude::*;
use aizome_kit::{column, row};

use crate::tailscale::{BackendState, Client, Peer, Status};

/// How often the status is asked for.
const POLL: Duration = Duration::from_millis(2500);
const PEER_ROW: f64 = 30.0;

pub struct App {
    client: Client,
    /// The last status, or why there isn't one; `None` before the first.
    status: Option<Result<Arc<Status>, String>>,
    /// The peers, online first, then by name.
    peers: Arc<Vec<Peer>>,
    asking: bool,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Poll,
    Status(Result<Arc<Status>, String>),
}

impl App {
    pub fn new(client: Client) -> Self {
        App {
            client,
            status: None,
            peers: Arc::default(),
            asking: false,
        }
    }
}

impl Program for App {
    type Msg = Msg;

    fn info(&self) -> AppInfo {
        AppInfo::new("dev.hbadger.SukumoTailscale", "Tailscale", "VPN").icon(Icon::Network)
    }

    fn launched(&mut self, cx: &mut Cx<Msg>) {
        cx.open_window(
            WindowSpec::new("Tailscale")
                .size(460.0, 560.0)
                .min_size(360.0, 320.0),
        );
        cx.send(Msg::Poll);
        cx.every(POLL, Msg::Poll);
    }

    fn update(&mut self, msg: Msg, cx: &mut Cx<Msg>) {
        match msg {
            Msg::Poll => {
                // One request at a time: a slow daemon isn't asked again
                // until it answers.
                if !self.asking {
                    self.asking = true;
                    let client = self.client.clone();
                    cx.spawn(move || {
                        Msg::Status(client.status().map(Arc::new).map_err(|e| e.to_string()))
                    });
                }
                cx.skip_view_refresh();
            }
            Msg::Status(status) => {
                self.asking = false;
                let mut peers: Vec<Peer> = status
                    .as_ref()
                    .map(|s| s.peers.values().cloned().collect())
                    .unwrap_or_default();
                peers.sort_by_cached_key(|p| (!p.online, name(p).to_lowercase()));
                self.peers = Arc::new(peers);
                self.status = Some(status);
            }
        }
    }

    fn view(&self, _window: WindowKey) -> Element<Msg> {
        let body: Element<Msg> = match &self.status {
            None => text("Asking tailscaled…").role(Role::Text3).into(),
            Some(Err(why)) => header(
                Icon::CircleX,
                Role::Danger,
                "Tailscale isn't available",
                why,
                None,
            ),
            Some(Ok(s)) => self.connected(s),
        };
        container(body)
            .padding(16.0)
            .width(Fill)
            .height(Fill)
            .into()
    }
}

impl App {
    fn connected(&self, s: &Status) -> Element<Msg> {
        let (state_icon, role, state) = match s.backend_state {
            BackendState::Running => (Icon::CircleCheck, Role::Success, "Connected"),
            BackendState::Starting => (Icon::CircleDot, Role::Warning, "Connecting…"),
            BackendState::Stopped => (Icon::CircleMinus, Role::Text3, "Disconnected"),
            BackendState::NeedsLogin => (Icon::CircleMinus, Role::Text3, "Logged out"),
            BackendState::NeedsMachineAuth => {
                (Icon::CircleAlert, Role::Warning, "Waiting for approval")
            }
            BackendState::NoState => (Icon::CircleDot, Role::Text3, "Starting…"),
            BackendState::Unknown => (Icon::CircleQuestionMark, Role::Text3, "Unknown state"),
        };
        let tailnet = s.tailnet.as_ref().map_or("", |t| t.name.as_str());
        let this = s
            .this
            .as_ref()
            .filter(|_| !s.tailscale_ips.is_empty())
            .map(|p| {
                let ipv4 = s
                    .tailscale_ips
                    .iter()
                    .find(|ip| ip.is_ipv4())
                    .or(s.tailscale_ips.first());
                (
                    name(p).to_owned(),
                    ipv4.map(ToString::to_string).unwrap_or_default(),
                )
            });
        let mut parts = vec![header(state_icon, role, state, tailnet, this)];

        match s.backend_state {
            BackendState::NeedsLogin if !s.auth_url.is_empty() => {
                parts.push(
                    text("Log in to finish connecting:")
                        .role(Role::Text2)
                        .into(),
                );
                parts.push(text(s.auth_url.clone()).mono().selectable().into());
            }
            BackendState::NeedsLogin => {
                parts.push(text("Log in to join a tailnet.").role(Role::Text2).into());
            }
            BackendState::NeedsMachineAuth => {
                parts.push(
                    text("An admin of the tailnet has to approve this device.")
                        .role(Role::Text2)
                        .wrap()
                        .into(),
                );
            }
            BackendState::Running | BackendState::Starting => {
                for warning in &s.health {
                    parts.push(
                        row![
                            icon(Icon::TriangleAlert).role(Role::Warning),
                            text(warning.clone()).wrap()
                        ]
                        .spacing(8.0)
                        .into(),
                    );
                }
            }
            _ => {}
        }

        if matches!(
            s.backend_state,
            BackendState::Running | BackendState::Stopped
        ) {
            let online = self.peers.iter().filter(|p| p.online).count();
            parts.push(caption(format!(
                "Devices · {online} of {} online",
                self.peers.len()
            )));
            if self.peers.is_empty() {
                parts.push(text("No other devices yet.").role(Role::Text3).into());
            } else {
                let peers = self.peers.clone();
                parts.push(
                    virtual_list(peers.len(), PEER_ROW, move |i| peer_row(&peers[i]))
                        .height(Fill)
                        .into(),
                );
            }
        }
        aizome_kit::widgets::layout::column(parts)
            .spacing(12.0)
            .into()
    }
}

/// The state, the tailnet, and this device's name and address.
fn header(
    icon_: Icon,
    role: Role,
    state: &str,
    detail: &str,
    this: Option<(String, String)>,
) -> Element<Msg> {
    let mut left = vec![text(state.to_owned()).size(18.0).semibold().into()];
    if !detail.is_empty() {
        left.push(text(detail.to_owned()).role(Role::Text2).wrap().into());
    }
    let mut parts: Vec<Element<Msg>> = vec![
        icon(icon_).size(24.0).role(role).into(),
        aizome_kit::widgets::layout::column(left)
            .spacing(2.0)
            .width(Fill)
            .into(),
    ];
    if let Some((name, ip)) = this {
        parts.push(
            column![
                text(name).semibold(),
                text(ip).mono().tabular().role(Role::Text2).selectable()
            ]
            .spacing(2.0)
            .align(Align::End)
            .into(),
        );
    }
    aizome_kit::widgets::layout::row(parts).spacing(12.0).into()
}

fn peer_row(p: &Peer) -> Element<Msg> {
    let (dot, name_role) = if p.online {
        (Role::Success, Role::Text)
    } else {
        (Role::Faint, Role::Text3)
    };
    let ip = p
        .tailscale_ips
        .iter()
        .find(|ip| ip.is_ipv4())
        .or(p.tailscale_ips.first());
    let mut parts: Vec<Element<Msg>> = vec![
        icon(Icon::Circle).size(10.0).role(dot).into(),
        text(name(p).to_owned()).role(name_role).into(),
        text(p.os.clone()).role(Role::Text3).into(),
        spacer().into(),
    ];
    if p.exit_node {
        parts.push(badge("Exit node").role(Role::Accent).into());
    }
    if p.expired {
        parts.push(badge("Key expired").role(Role::Warning).into());
    }
    parts.push(
        text(ip.map(ToString::to_string).unwrap_or_default())
            .mono()
            .tabular()
            .role(Role::Text2)
            .into(),
    );
    aizome_kit::widgets::layout::row(parts)
        .spacing(8.0)
        .padding([0.0, 8.0])
        .into()
}

/// A device's MagicDNS name without the tailnet's suffix, or its host
/// name if it has none.
fn name(p: &Peer) -> &str {
    p.dns_name
        .split('.')
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or(&p.host_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aizome_kit::testing::Harness;

    /// The app against no daemon, past its first answer.
    fn harness() -> Harness<App> {
        let mut h = Harness::new(App::new(Client::new("/nonexistent/tailscaled.sock")));
        assert!(h.settle(Duration::from_secs(5), |app| app.status.is_some()));
        h
    }

    fn fixture(json: &str) -> Msg {
        Msg::Status(Ok(Arc::new(serde_json::from_str(json).unwrap())))
    }

    fn position(texts: &[String], wanted: &str) -> usize {
        texts
            .iter()
            .position(|t| t == wanted)
            .unwrap_or_else(|| panic!("no {wanted:?} in {texts:?}"))
    }

    #[test]
    fn says_when_tailscaled_isnt_running() {
        let h = harness();
        let texts = h.texts(h.window());
        position(&texts, "Tailscale isn't available");
        position(&texts, "tailscaled isn't running");
    }

    #[test]
    fn shows_this_device_and_peers_online_first() {
        let mut h = harness();
        h.send(fixture(include_str!(
            "../tests/fixtures/status-running.json"
        )));
        let texts = h.texts(h.window());
        position(&texts, "Connected");
        position(&texts, "alice@example.com");
        position(&texts, "100.101.102.103");
        position(&texts, "DEVICES · 1 OF 2 ONLINE");
        assert!(position(&texts, "router") < position(&texts, "alices-iphone"));
        position(&texts, "Exit node");
        position(&texts, "Key expired");
    }

    #[test]
    fn shows_where_to_log_in() {
        let mut h = harness();
        h.send(fixture(include_str!(
            "../tests/fixtures/status-needs-login.json"
        )));
        let texts = h.texts(h.window());
        position(&texts, "Logged out");
        position(&texts, "https://login.tailscale.com/a/0123456789abc");
        assert!(!texts.iter().any(|t| t.starts_with("DEVICES")), "{texts:?}");
    }
}
