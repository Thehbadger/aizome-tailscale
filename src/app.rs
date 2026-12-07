//! The window: the connection's state and switch, this device, the
//! tailnet's other devices, the exit node and settings, kept in step with
//! tailscaled by polling.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use aizome_kit::WindowState;
use aizome_kit::prelude::*;
use aizome_kit::widgets::layout;
use aizome_kit::{column, row};

use crate::tailscale::{BackendState, Client, Error, Peer, Prefs, Profile, Setting, Status};

/// How often the status is asked for.
const POLL: Duration = Duration::from_millis(2500);
/// How long a clicked IP shows that it was copied.
const COPIED_FOR: Duration = Duration::from_millis(1500);
const PEER_ROW: f64 = 30.0;
/// What makes the user tailscaled's operator, so they can change things.
const OPERATOR_COMMAND: &str = "sudo tailscale set --operator=$USER";

/// What a poll gets from tailscaled.
#[derive(Clone, Debug)]
pub struct Snapshot {
    status: Status,
    prefs: Prefs,
    /// The accounts this device can switch between.
    profiles: Vec<Profile>,
    /// The account in use, by [`Profile::id`].
    current: String,
}

/// A snapshot, or why there isn't one.
type PolledState = Result<Arc<Snapshot>, Arc<Error>>;

pub struct App {
    client: Client,
    /// The last status and settings, or why there aren't any; `None`
    /// before the first.
    state: Option<PolledState>,
    /// The peers, online first, then by name.
    peers: Arc<Vec<Peer>>,
    /// 0 for the devices, 1 for the settings.
    tab: usize,
    /// Denotes if a state request is already in flight.
    asking: bool,
    acting: bool,
    /// How many actions have finished: a poll asked before the last one
    /// finished may be from before it, and is asked again.
    action_counter: u64,
    /// Why the last action failed, until the next one or a dismissal.
    failure: Option<Arc<Error>>,
    /// Open the login page as soon as tailscaled has one.
    open_login: bool,
    /// The IP just copied, while the confirmation is showing.
    copied: Option<String>,
    /// Timer clearing [`Self::copied`].
    copied_timer: Option<TimerHandle>,
    /// Timer asking tailscaled for updates while the window is shown.
    poll_timer: Option<TimerHandle>,
    /// Whether the desktop isn't showing the window.
    suspended: bool,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Poll,
    Polled(u64, PolledState),
    Connect(bool),
    Set(Setting),
    /// Switch to the account with this [`Profile::id`].
    Switch(String),
    Login,
    Done(Result<Option<Prefs>, Arc<Error>>),
    OpenUrl(String),
    Copy(String),
    CopyIp(String),
    ClearCopied,
    Tab(usize),
    Dismiss,
}

impl App {
    pub fn new(client: Client) -> Self {
        App {
            client,
            state: None,
            peers: Arc::default(),
            tab: 0,
            asking: false,
            acting: false,
            action_counter: 0,
            failure: None,
            open_login: false,
            copied: None,
            copied_timer: None,
            poll_timer: None,
            suspended: false,
        }
    }

    /// Keep the poll timer running only while the window is shown, or while
    /// waiting for a login URL to open. This needs to be updates everytime `self.suspended` or `self.open_login` is modified.
    fn sync_poll_timer(&mut self, cx: &mut Cx<Msg>) {
        let should_poll = !self.suspended || self.open_login;
        match (should_poll, self.poll_timer) {
            (true, None) => self.poll_timer = Some(cx.every(POLL, Msg::Poll)),
            (false, Some(timer)) => {
                cx.cancel(timer);
                self.poll_timer = None;
            }
            _ => {}
        }
    }

    /// Ask for the status and settings, unless that's already being asked:
    /// a slow daemon isn't asked again until it answers.
    fn poll(&mut self, cx: &mut Cx<Msg>) {
        if self.asking {
            return;
        }
        self.asking = true;
        let (client, actions) = (self.client.clone(), self.action_counter);
        cx.spawn(move || {
            let polled = (|| {
                Ok(Snapshot {
                    status: client.status()?,
                    prefs: client.prefs()?,
                    profiles: client.profiles()?,
                    current: client.current_profile()?.id,
                })
            })();
            Msg::Polled(actions, polled.map(Arc::new).map_err(Arc::new))
        });
    }

    /// Change something, one change at a time.
    fn act(
        &mut self,
        cx: &mut Cx<Msg>,
        change: impl FnOnce(&Client) -> Result<Option<Prefs>, Error> + Send + 'static,
    ) {
        if self.acting {
            return;
        }
        self.acting = true;
        self.failure = None;
        let client = self.client.clone();
        cx.spawn(move || Msg::Done(change(&client).map_err(Arc::new)));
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
                .size(480.0, 600.0)
                .min_size(380.0, 360.0),
        );
        cx.send(Msg::Poll);
        self.sync_poll_timer(cx);
    }

    fn window_state(&mut self, _window: WindowKey, state: WindowState, cx: &mut Cx<Msg>) {
        if self.suspended == state.suspended {
            return;
        }
        self.suspended = state.suspended;
        self.sync_poll_timer(cx);
        if !self.suspended {
            self.poll(cx);
        }
    }

    fn update(&mut self, msg: Msg, cx: &mut Cx<Msg>) {
        match msg {
            Msg::Poll => {
                if !self.suspended || self.open_login {
                    self.poll(cx);
                }
                cx.skip_view_refresh();
            }
            Msg::Polled(actions, polled) => {
                self.asking = false;
                if actions != self.action_counter {
                    self.poll(cx);
                    cx.skip_view_refresh();
                    return;
                }
                if let Ok(snapshot) = &polled {
                    let s = &snapshot.status;
                    if s.backend_state == BackendState::Running {
                        self.open_login = false;
                        self.sync_poll_timer(cx);
                    } else if self.open_login && !s.auth_url.is_empty() {
                        self.open_login = false;
                        self.sync_poll_timer(cx);
                        cx.open_url(&s.auth_url);
                    }
                }
                let mut peers: Vec<Peer> = polled
                    .as_ref()
                    .map(|snapshot| snapshot.status.peers.values().cloned().collect())
                    .unwrap_or_default();
                peers.sort_by_cached_key(|p| (!p.online, name(p).to_lowercase(), p.id.clone()));
                if self
                    .state
                    .as_ref()
                    .is_some_and(|old| same_polled(old, &self.peers, &polled, &peers))
                {
                    cx.skip_view_refresh();
                    return;
                }

                self.peers = Arc::new(peers);
                self.state = Some(polled);
            }
            Msg::Connect(on) => self.act(cx, move |c| {
                if on { c.connect() } else { c.disconnect() }.map(Some)
            }),
            Msg::Set(setting) => self.act(cx, move |c| c.set(&setting).map(Some)),
            Msg::Switch(id) => {
                let current = matches!(&self.state, Some(Ok(snapshot)) if snapshot.current == id);
                if !current {
                    self.act(cx, move |c| c.switch_profile(&id).map(|()| None));
                }
            }
            Msg::Login => {
                self.open_login = true;
                self.sync_poll_timer(cx);
                self.act(cx, |c| c.login().map(|()| None));
            }
            Msg::Done(done) => {
                self.acting = false;
                self.action_counter += 1;
                match done {
                    Ok(prefs) => {
                        if let (Some(new), Some(Ok(snapshot))) = (prefs, &mut self.state) {
                            Arc::make_mut(snapshot).prefs = new;
                        }
                    }
                    Err(e) => {
                        self.failure = Some(e);
                        self.open_login = false;
                        self.sync_poll_timer(cx);
                    }
                }
                self.poll(cx);
            }
            Msg::OpenUrl(url) => cx.open_url(&url),
            Msg::Copy(text) => cx.set_clipboard_text(&text),
            Msg::CopyIp(ip) => {
                cx.set_clipboard_text(&ip);
                if let Some(timer) = self.copied_timer.take() {
                    cx.cancel(timer);
                }
                self.copied = Some(ip);
                self.copied_timer = Some(cx.after(COPIED_FOR, Msg::ClearCopied));
            }
            Msg::ClearCopied => {
                self.copied = None;
                self.copied_timer = None;
            }
            Msg::Tab(tab) => self.tab = tab,
            Msg::Dismiss => self.failure = None,
        }
    }

    fn view(&self, _window: WindowKey) -> Element<Msg> {
        let body: Element<Msg> = match &self.state {
            None => text("Asking tailscaled…").role(Role::Text3).into(),
            Some(Err(why)) => header(
                Icon::CircleX,
                Role::Danger,
                "Tailscale isn't available",
                &why.to_string(),
                None,
                None,
            ),
            Some(Ok(snapshot)) => self.render_main_view(snapshot),
        };
        container(body)
            .padding(16.0)
            .width(Fill)
            .height(Fill)
            .into()
    }
}

impl App {
    /// Renders the main view of the application.
    fn render_main_view(&self, snapshot: &Snapshot) -> Element<Msg> {
        let (status, prefs) = (&snapshot.status, &snapshot.prefs);
        let is_logged_in = matches!(
            status.backend_state,
            BackendState::Running | BackendState::Starting | BackendState::Stopped
        );

        let mut elements: Vec<Element<Msg>> = Vec::new();

        elements.push(self.render_header(status, prefs, is_logged_in));

        if let Some(failure) = &self.failure {
            elements.push(failure_banner(failure));
        }

        match status.backend_state {
            BackendState::NeedsLogin if !status.auth_url.is_empty() => {
                elements.push(
                    text("Log in to finish connecting:")
                        .role(Role::Text2)
                        .into(),
                );
                elements.push(text(status.auth_url.clone()).mono().selectable().into());
                elements.push(
                    row![
                        button("Open login page")
                            .primary()
                            .on_press(Msg::OpenUrl(status.auth_url.clone())),
                        button("Copy link").on_press(Msg::Copy(status.auth_url.clone())),
                    ]
                    .spacing(8.0)
                    .into(),
                );
            }
            BackendState::NeedsLogin => {
                elements.push(text("Log in to join a tailnet.").role(Role::Text2).into());
                elements.push(
                    button("Log in")
                        .primary()
                        .enabled(!self.acting)
                        .on_press(Msg::Login)
                        .into(),
                );
            }
            BackendState::NeedsMachineAuth => {
                elements.push(
                    text("An admin of the tailnet has to approve this device.")
                        .role(Role::Text2)
                        .wrap()
                        .into(),
                );
            }
            BackendState::Running | BackendState::Starting => {
                for warning in &status.health {
                    elements.push(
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

        // Logged out, other accounts are a switch away.
        if status.backend_state == BackendState::NeedsLogin
            && snapshot.profiles.iter().any(|p| p.id != snapshot.current)
        {
            elements.push(
                row![
                    text("Or switch to").role(Role::Text2),
                    self.render_accounts_list(snapshot)
                ]
                .spacing(8.0)
                .into(),
            );
        }

        if is_logged_in {
            elements.push(divider().into());
            elements.push(
                segmented(["Devices", "Settings"], self.tab)
                    .on_select(Msg::Tab)
                    .id("tabs")
                    .into(),
            );
            elements.push(if self.tab == 0 {
                self.render_devices_tab()
            } else {
                self.render_settings_tab(snapshot)
            });
        }
        layout::column(elements).spacing(12.0).into()
    }

    fn render_devices_tab(&self) -> Element<Msg> {
        let online = self.peers.iter().filter(|p| p.online).count();
        let count = caption(format!("{online} of {} online", self.peers.len()));
        if self.peers.is_empty() {
            return column![count, text("No other devices yet.").role(Role::Text3)]
                .spacing(12.0)
                .into();
        }
        let peers = self.peers.clone();
        let copied = self.copied.clone();
        column![
            count,
            virtual_list(peers.len(), PEER_ROW, move |i| {
                peer_row(&peers[i], copied.as_deref())
            })
            .height(Fill)
        ]
        .spacing(12.0)
        .height(Fill)
        .into()
    }

    /// The accounts, the one in use chosen.
    fn render_accounts_list(&self, snapshot: &Snapshot) -> Element<Msg> {
        let labels: Vec<String> = snapshot.profiles.iter().map(account).collect();
        let selected = snapshot
            .profiles
            .iter()
            .position(|p| p.id == snapshot.current);
        let ids: Vec<String> = snapshot.profiles.iter().map(|p| p.id.clone()).collect();
        dropdown(labels, selected)
            .placeholder("Choose an account")
            .on_select(move |i| Msg::Switch(ids[i].clone()))
            .enabled(!self.acting)
            .id("accounts")
            .into()
    }

    fn render_settings_tab(&self, snapshot: &Snapshot) -> Element<Msg> {
        let prefs = &snapshot.prefs;
        // "None", then the devices that may be exit nodes.
        let options: Vec<&Peer> = self.peers.iter().filter(|p| p.exit_node_option).collect();
        let mut labels = vec!["None".to_owned()];
        labels.extend(options.iter().map(|p| {
            if p.online {
                name(p).to_owned()
            } else {
                format!("{} (offline)", name(p))
            }
        }));
        let exit_set = !prefs.exit_node_id.is_empty() || !prefs.exit_node_ip.is_empty();
        let selected = if exit_set {
            options
                .iter()
                .position(|p| {
                    p.id == prefs.exit_node_id
                        || p.tailscale_ips
                            .iter()
                            .any(|ip| ip.to_string() == prefs.exit_node_ip)
                })
                .map(|i| i + 1)
        } else {
            Some(0)
        };
        let ids: Vec<Option<String>> = std::iter::once(None)
            .chain(options.iter().map(|p| Some(p.id.clone())))
            .collect();
        let exit_node = dropdown(labels, selected)
            .placeholder("Unavailable")
            .on_select(move |i| Msg::Set(Setting::ExitNode(ids[i].clone())))
            .id("exit-node")
            .enabled(!self.acting);

        let enabled = !self.acting;
        let switch = |on: bool, setting: fn(bool) -> Setting| {
            toggle(on)
                .on_toggle(move |on| Msg::Set(setting(on)))
                .enabled(enabled)
        };
        scroll(
            column![
                form_section(
                    "Account",
                    vec![
                        form_row("Account", self.render_accounts_list(snapshot))
                            .description(
                                "Switch between the accounts this device has logged in to."
                            )
                            .into(),
                    ],
                ),
                form_section(
                    "Exit node",
                    vec![
                        form_row("Use exit node", exit_node)
                            .description("Send internet traffic through another device.")
                            .into(),
                        form_row(
                            "Allow LAN access",
                            switch(
                                prefs.exit_node_allow_lan_access,
                                Setting::ExitNodeAllowLanAccess
                            )
                            .enabled(enabled && exit_set),
                        )
                        .description("Reach this network's devices while using an exit node.")
                        .into(),
                    ],
                ),
                form_section(
                    "Network",
                    vec![
                        form_row(
                            "Use subnet routes",
                            switch(prefs.route_all, Setting::AcceptRoutes)
                        )
                        .description("Reach the subnets other devices route for the tailnet.")
                        .into(),
                        form_row(
                            "Use Tailscale DNS",
                            switch(prefs.corp_dns, Setting::AcceptDns)
                        )
                        .description("MagicDNS names and the tailnet's DNS settings.")
                        .into(),
                        form_row("Shields up", switch(prefs.shields_up, Setting::ShieldsUp))
                            .description("Block incoming connections from other devices.")
                            .into(),
                        form_row(
                            "Run as exit node",
                            switch(prefs.advertises_exit_node(), Setting::AdvertiseExitNode),
                        )
                        .description("Offer this device's internet connection to the tailnet.")
                        .into(),
                    ],
                ),
            ]
            .spacing(16.0),
        )
        .height(Fill)
        .into()
    }

    fn render_header(&self, status: &Status, prefs: &Prefs, is_logged_in: bool) -> Element<Msg> {
        let (state_icon, role, state) = match status.backend_state {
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
        let tailnet = status.tailnet.as_ref().map_or("", |t| t.name.as_str());
        let this_device = status.this_device.as_ref().and_then(|p| {
            let ip = primary_ip(&status.tailscale_ips)?;
            let is_copied = self.copied.as_deref() == Some(ip.as_str());
            Some((name(p).to_owned(), ip_button(ip, is_copied)))
        });
        let switch = is_logged_in.then(|| {
            toggle(prefs.want_running)
                .on_toggle(Msg::Connect)
                .enabled(!self.acting)
                .id("connect")
                .label("Connected")
                .into()
        });
        header(state_icon, role, state, tailnet, this_device, switch)
    }
}

/// The state, the tailnet, this device's name and address, and the
/// connection's switch.
fn header(
    state_icon: Icon,
    role: Role,
    state: &str,
    detail: &str,
    this_device: Option<(String, Element<Msg>)>,
    switch: Option<Element<Msg>>,
) -> Element<Msg> {
    let mut left = vec![text(state.to_owned()).size(18.0).semibold().into()];
    if !detail.is_empty() {
        left.push(text(detail.to_owned()).role(Role::Text2).wrap().into());
    }
    let mut parts: Vec<Element<Msg>> = vec![
        icon(state_icon).size(24.0).role(role).into(),
        layout::column(left).spacing(2.0).width(Fill).into(),
    ];
    if let Some((name, ip)) = this_device {
        parts.push(
            column![text(name).semibold(), ip]
                .spacing(2.0)
                .align(Align::End)
                .into(),
        );
    }
    parts.extend(switch);
    layout::row(parts).spacing(12.0).into()
}

/// Why the last change didn't happen, with the way to make the user
/// tailscaled's operator when that's why.
fn failure_banner(failure: &Error) -> Element<Msg> {
    let mut lines: Vec<Element<Msg>> = Vec::new();
    if let Error::AccessDenied = failure {
        lines.push(
            text("Only Tailscale's operator can change this. To make yourself the operator, run once:")
                .wrap()
                .into(),
        );
        lines.push(
            row![
                text(OPERATOR_COMMAND).mono().selectable(),
                spacer(),
                button("Copy")
                    .compact()
                    .on_press(Msg::Copy(OPERATOR_COMMAND.to_owned())),
            ]
            .spacing(8.0)
            .into(),
        );
        lines.push(
            text("On NixOS, add \"--operator=<you>\" to services.tailscale.extraSetFlags.")
                .role(Role::Text2)
                .wrap()
                .into(),
        );
    } else {
        lines.push(text(failure.to_string()).wrap().into());
    }
    container(
        row![
            icon(Icon::TriangleAlert).role(Role::Danger),
            layout::column(lines).spacing(6.0).width(Fill),
            icon_button(Icon::X).on_press(Msg::Dismiss).label("Dismiss"),
        ]
        .spacing(10.0)
        .align(Align::Start),
    )
    .padding(10.0)
    .fill(Tone::Raised)
    .border(Edge::Line)
    .width(Fill)
    .into()
}

fn peer_row(p: &Peer, copied: Option<&str>) -> Element<Msg> {
    let (dot, name_role) = if p.online {
        (Role::Success, Role::Text)
    } else {
        (Role::Faint, Role::Text3)
    };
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
    if let Some(ip) = primary_ip(&p.tailscale_ips) {
        let is_copied = copied == Some(ip.as_str());
        parts.push(ip_button(ip, is_copied));
    }
    layout::row(parts).spacing(8.0).padding([0.0, 8.0]).into()
}

/// An IP address that copies itself to the clipboard when clicked.
fn ip_button(ip: String, copied: bool) -> Element<Msg> {
    if copied {
        button("Copied")
            .plain()
            .compact()
            .icon(Icon::Check)
            .on_press(Msg::CopyIp(ip))
            .tooltip("Copied")
            .into()
    } else {
        let label = format!("Copy {ip}");
        button(ip.clone())
            .plain()
            .compact()
            .mono()
            .on_press(Msg::CopyIp(ip))
            .tooltip("Click to copy")
            .label(label)
            .into()
    }
}

/// The IPv4 address if there is one, otherwise the first address.
fn primary_ip(ips: &[IpAddr]) -> Option<String> {
    ips.iter()
        .find(|ip| ip.is_ipv4())
        .or(ips.first())
        .map(ToString::to_string)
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

/// An account by its login and tailnet.
fn account(p: &Profile) -> String {
    let user = if p.user.login_name.is_empty() {
        &p.name
    } else {
        &p.user.login_name
    };
    let tailnet = &p.network.display_name;
    if tailnet.is_empty() || tailnet == user {
        user.clone()
    } else {
        format!("{user} · {tailnet}")
    }
}

/// Whether two polled results show the same thing in the window. Ignores
/// traffic and connection counters (such as `rx_bytes` and `tx_bytes`) that
/// change while Tailscale is active without affecting the view.
fn same_polled(
    old: &PolledState,
    old_peers: &[Peer],
    new: &PolledState,
    new_peers: &[Peer],
) -> bool {
    match (old, new) {
        (Ok(a), Ok(b)) => same_snapshot(a, old_peers, b, new_peers),
        (Err(a), Err(b)) => a.to_string() == b.to_string(),
        _ => false,
    }
}

fn same_snapshot(a: &Snapshot, a_peers: &[Peer], b: &Snapshot, b_peers: &[Peer]) -> bool {
    let (sa, sb) = (&a.status, &b.status);
    sa.backend_state == sb.backend_state
        && sa.auth_url == sb.auth_url
        && sa.tailscale_ips == sb.tailscale_ips
        && sa.this_device.as_ref().map(name) == sb.this_device.as_ref().map(name)
        && sa.tailnet.as_ref().map(|t| t.name.as_str())
            == sb.tailnet.as_ref().map(|t| t.name.as_str())
        && sa.health == sb.health
        && a.prefs == b.prefs
        && a.profiles == b.profiles
        && a.current == b.current
        && a_peers.len() == b_peers.len()
        && a_peers.iter().zip(b_peers).all(|(x, y)| same_peer(x, y))
}

fn same_peer(a: &Peer, b: &Peer) -> bool {
    a.id == b.id
        && a.dns_name == b.dns_name
        && a.host_name == b.host_name
        && a.os == b.os
        && a.tailscale_ips == b.tailscale_ips
        && a.online == b.online
        && a.exit_node == b.exit_node
        && a.exit_node_option == b.exit_node_option
        && a.expired == b.expired
}
