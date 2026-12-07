//! The window: the connection's state and switch, this device, the
//! tailnet's other devices, the exit node and settings, kept in step with
//! tailscaled by polling.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use aizome_kit::WindowState;
use aizome_kit::prelude::*;
use aizome_kit::sidestep_ui::Cursor;
use aizome_kit::widgets::layout;
use aizome_kit::{column, row};

use crate::tailscale::{
    BackendState, Client, Error, ExitNodeSuggestion, Peer, Prefs, Profile, Setting, Status,
};

/// How often the status is asked for.
const POLL: Duration = Duration::from_millis(2500);
/// How long a clicked IP shows that it was copied.
const COPIED_FOR: Duration = Duration::from_millis(1500);
const PEER_ROW: f64 = 30.0;
const EXIT_NODE_ROW: f64 = 32.0;
/// Right margin reserved on virtual list rows so clicks and hovers on the
/// vertical scrollbar (`BAR_WIDE + 2pt` track + `4pt` hover slop in aizome-kit)
/// pass through to the list's scroller rather than hitting the row's mouse area.
const SCROLLBAR_GUTTER: f64 = 14.0;
/// What makes the user tailscaled's operator, so they can change things.
const OPERATOR_COMMAND: &str = "sudo tailscale set --operator=$USER";

/// Which group of exit nodes the picker is browsing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ExitNodeSource {
    #[default]
    Tailnet,
    Mullvad,
}

/// One selectable row in the exit node picker: `None` disables the exit node,
/// `Peer(index)` refers to an entry in the active source's peer list.
#[derive(Clone, Copy)]
enum ExitNodeEntry {
    None,
    Peer(usize),
}

/// Result of asking tailscaled for a suggested exit node.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum SuggestionState {
    #[default]
    Idle,
    /// Initial background lookup when opening the picker; renders nothing so
    /// controls don't jump if tailscaled has no suggestion.
    Loading,
    /// Explicit refresh triggered by the user from an existing suggestion card.
    Refreshing,
    Ready(Option<ExitNodeSuggestion>),
}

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
    /// The tailnet's other devices (excluding external Mullvad VPN exit
    /// nodes), online first, then by name.
    peers: Arc<Vec<Peer>>,
    /// Tailnet devices that may be used as exit nodes.
    tailnet_exit_nodes: Arc<Vec<Peer>>,
    /// Mullvad VPN exit nodes, sorted by availability, location, and priority.
    mullvad_exit_nodes: Arc<Vec<Peer>>,
    /// 0 for the devices, 1 for the settings.
    current_tab: usize,
    /// Whether the Settings tab is showing the exit node picker.
    picking_exit_node: bool,
    /// Which set of exit nodes the picker is showing.
    exit_node_source: ExitNodeSource,
    /// Search filter typed in the exit node picker.
    exit_node_query: String,
    /// Country filter in the Mullvad exit node list.
    exit_node_country: Option<String>,
    /// City filter in the Mullvad exit node list.
    exit_node_city: Option<String>,
    /// Suggested exit node fetched from tailscaled while the picker is open.
    suggested_exit_node: SuggestionState,
    /// Generation counter to discard stale suggestion responses.
    suggestion_gen: u64,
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
    OpenExitNodePicker,
    CloseExitNodePicker,
    ExitNodeSource(usize),
    ExitNodeQuery(String),
    ExitNodeSubmit,
    ExitNodeCountry(Option<String>),
    ExitNodeCity(Option<String>),
    ClearExitNodeFilters,
    RefreshExitNodeSuggestion,
    ExitNodeSuggested(u64, Option<ExitNodeSuggestion>),
    SelectExitNode(Option<String>),
    Dismiss,
}

impl App {
    pub fn new(client: Client) -> Self {
        App {
            client,
            state: None,
            peers: Arc::default(),
            tailnet_exit_nodes: Arc::default(),
            mullvad_exit_nodes: Arc::default(),
            current_tab: 0,
            picking_exit_node: false,
            exit_node_source: ExitNodeSource::Tailnet,
            exit_node_query: String::new(),
            exit_node_country: None,
            exit_node_city: None,
            suggested_exit_node: SuggestionState::Idle,
            suggestion_gen: 0,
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

    /// Ask tailscaled for a suggested exit node in the background.
    fn request_exit_node_suggestion(&mut self, cx: &mut Cx<Msg>, probe: bool) {
        self.suggestion_gen += 1;
        if self.tailnet_exit_nodes.is_empty() && self.mullvad_exit_nodes.is_empty() {
            self.suggested_exit_node = SuggestionState::Ready(None);
            return;
        }
        self.suggested_exit_node = if probe {
            SuggestionState::Refreshing
        } else {
            SuggestionState::Loading
        };
        let (client, gen_id) = (self.client.clone(), self.suggestion_gen);
        cx.spawn(move || {
            let result = if probe {
                client.suggest_exit_node_with_probe()
            } else {
                client.suggest_exit_node()
            };
            Msg::ExitNodeSuggested(gen_id, result.ok().flatten())
        });
    }
}

impl Program for App {
    type Msg = Msg;

    fn info(&self) -> AppInfo {
        AppInfo::new("dev.hbadger.AizomeTailscale", "Tailscale", "VPN").icon(Icon::Network)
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
                let (peers, tailnet_exit_nodes, mullvad_exit_nodes) = polled
                    .as_ref()
                    .map(|snapshot| partition_peers(&snapshot.status))
                    .unwrap_or_default();
                if self.state.as_ref().is_some_and(|old| {
                    same_polled(
                        old,
                        &self.peers,
                        &self.tailnet_exit_nodes,
                        &self.mullvad_exit_nodes,
                        &polled,
                        &peers,
                        &tailnet_exit_nodes,
                        &mullvad_exit_nodes,
                    )
                }) {
                    cx.skip_view_refresh();
                    return;
                }

                if mullvad_exit_nodes.is_empty() && self.exit_node_source == ExitNodeSource::Mullvad
                {
                    self.exit_node_source = ExitNodeSource::Tailnet;
                    self.exit_node_country = None;
                    self.exit_node_city = None;
                }
                self.peers = Arc::new(peers);
                self.tailnet_exit_nodes = Arc::new(tailnet_exit_nodes);
                self.mullvad_exit_nodes = Arc::new(mullvad_exit_nodes);
                self.state = Some(polled);
            }
            Msg::Connect(on) => self.act(cx, move |c| {
                if on { c.connect() } else { c.disconnect() }.map(Some)
            }),
            Msg::Set(setting) => self.act(cx, move |c| c.set(&setting).map(Some)),
            Msg::Switch(id) => {
                let current = matches!(&self.state, Some(Ok(snapshot)) if snapshot.current == id);
                if !current {
                    self.suggestion_gen += 1;
                    self.suggested_exit_node = SuggestionState::Idle;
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
            Msg::Tab(tab) => {
                self.current_tab = tab;
                if tab != 1 {
                    self.picking_exit_node = false;
                }
            }
            Msg::OpenExitNodePicker => {
                if self.acting {
                    return;
                }
                self.picking_exit_node = true;
                self.exit_node_query.clear();
                self.exit_node_country = None;
                self.exit_node_city = None;
                let active_is_mullvad = matches!(&self.state, Some(Ok(snapshot)) if {
                    find_selected_exit_node(
                        &snapshot.prefs,
                        &self.tailnet_exit_nodes,
                        &self.mullvad_exit_nodes,
                        &snapshot.status,
                    )
                    .is_some_and(Peer::is_mullvad)
                });
                let active_is_tailnet = matches!(&self.state, Some(Ok(snapshot)) if {
                    find_selected_exit_node(
                        &snapshot.prefs,
                        &self.tailnet_exit_nodes,
                        &self.mullvad_exit_nodes,
                        &snapshot.status,
                    )
                    .is_some_and(|p| !p.is_mullvad())
                });
                self.exit_node_source = if active_is_mullvad && !self.mullvad_exit_nodes.is_empty()
                {
                    ExitNodeSource::Mullvad
                } else if active_is_tailnet
                    || !self.tailnet_exit_nodes.is_empty()
                    || self.mullvad_exit_nodes.is_empty()
                {
                    ExitNodeSource::Tailnet
                } else {
                    ExitNodeSource::Mullvad
                };
                cx.focus("exit-node-search");
                self.request_exit_node_suggestion(cx, false);
            }
            Msg::CloseExitNodePicker => self.picking_exit_node = false,
            Msg::ExitNodeSource(index) => {
                self.exit_node_source = if index == 1 && !self.mullvad_exit_nodes.is_empty() {
                    ExitNodeSource::Mullvad
                } else {
                    ExitNodeSource::Tailnet
                };
            }
            Msg::ExitNodeQuery(query) => self.exit_node_query = query,
            Msg::ExitNodeSubmit => {
                if self.acting || self.exit_node_query.trim().is_empty() {
                    return;
                }
                let source = self.effective_exit_node_source();
                let source_peers = self.exit_nodes_for(source);
                let entries = self.filtered_exit_node_entries(source);
                if let Some(&first) = entries.first() {
                    let chosen = match first {
                        ExitNodeEntry::None => None,
                        ExitNodeEntry::Peer(idx) => Some(source_peers[idx].id.clone()),
                    };
                    self.picking_exit_node = false;
                    self.act(cx, move |c| c.set(&Setting::ExitNode(chosen)).map(Some));
                }
            }
            Msg::ExitNodeCountry(country) => {
                if self.exit_node_country != country {
                    self.exit_node_country = country;
                    self.exit_node_city = None;
                }
            }
            Msg::ExitNodeCity(city) => self.exit_node_city = city,
            Msg::ClearExitNodeFilters => {
                self.exit_node_query.clear();
                self.exit_node_country = None;
                self.exit_node_city = None;
            }
            Msg::RefreshExitNodeSuggestion => {
                self.request_exit_node_suggestion(cx, true);
            }
            Msg::ExitNodeSuggested(gen_id, suggestion) => {
                if gen_id != self.suggestion_gen {
                    cx.skip_view_refresh();
                    return;
                }
                let unchanged =
                    self.suggested_exit_node == SuggestionState::Loading && suggestion.is_none();
                self.suggested_exit_node = SuggestionState::Ready(suggestion);
                if unchanged {
                    cx.skip_view_refresh();
                }
            }
            Msg::SelectExitNode(id) => {
                if self.acting {
                    return;
                }
                self.picking_exit_node = false;
                self.act(cx, move |c| c.set(&Setting::ExitNode(id)).map(Some));
            }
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
                segmented(["Devices", "Settings"], self.current_tab)
                    .on_select(Msg::Tab)
                    .id("tabs")
                    .into(),
            );
            elements.push(if self.current_tab == 0 {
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
        if self.picking_exit_node {
            return self.render_exit_node_picker(snapshot);
        }
        let prefs = &snapshot.prefs;
        let exit_set = is_exit_node_set(prefs);
        let selected_peer = find_selected_exit_node(
            prefs,
            &self.tailnet_exit_nodes,
            &self.mullvad_exit_nodes,
            &snapshot.status,
        );
        let exit_label = exit_node_button_label(exit_set, selected_peer);
        let exit_node = button(exit_label)
            .on_press(Msg::OpenExitNodePicker)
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

    /// The active country filter, if it still exists among Mullvad exit nodes.
    fn active_country_filter(&self) -> Option<&str> {
        let wanted = self.exit_node_country.as_deref()?;
        self.mullvad_exit_nodes
            .iter()
            .any(|p| p.location.as_ref().is_some_and(|l| l.country == wanted))
            .then_some(wanted)
    }

    /// The active city filter, if it still exists in the active country.
    fn active_city_filter<'a>(&'a self, active_country: Option<&str>) -> Option<&'a str> {
        let country = active_country?;
        let wanted = self.exit_node_city.as_deref()?;
        self.mullvad_exit_nodes
            .iter()
            .any(|p| {
                p.location
                    .as_ref()
                    .is_some_and(|l| l.country == country && l.city == wanted)
            })
            .then_some(wanted)
    }

    fn effective_exit_node_source(&self) -> ExitNodeSource {
        if self.mullvad_exit_nodes.is_empty() {
            ExitNodeSource::Tailnet
        } else {
            self.exit_node_source
        }
    }

    fn exit_nodes_for(&self, source: ExitNodeSource) -> &Arc<Vec<Peer>> {
        match source {
            ExitNodeSource::Tailnet => &self.tailnet_exit_nodes,
            ExitNodeSource::Mullvad => &self.mullvad_exit_nodes,
        }
    }

    /// The exit node entries currently matching the picker's source and filters.
    fn filtered_exit_node_entries(&self, source: ExitNodeSource) -> Vec<ExitNodeEntry> {
        let query = self.exit_node_query.trim();
        match source {
            ExitNodeSource::Tailnet => {
                let mut entries = Vec::new();
                if query.is_empty() || text_matches_query("none", query) {
                    entries.push(ExitNodeEntry::None);
                }
                entries.extend(
                    self.tailnet_exit_nodes
                        .iter()
                        .enumerate()
                        .filter(|(_, p)| peer_matches_query(p, query))
                        .map(|(i, _)| ExitNodeEntry::Peer(i)),
                );
                entries
            }
            ExitNodeSource::Mullvad => {
                let country = self.active_country_filter();
                let city = self.active_city_filter(country);
                self.mullvad_exit_nodes
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| {
                        country.is_none_or(|c| p.location.as_ref().is_some_and(|l| l.country == c))
                            && city.is_none_or(|c| p.location.as_ref().is_some_and(|l| l.city == c))
                            && peer_matches_query(p, query)
                    })
                    .map(|(i, _)| ExitNodeEntry::Peer(i))
                    .collect()
            }
        }
    }

    fn render_exit_node_picker(&self, snapshot: &Snapshot) -> Element<Msg> {
        let prefs = &snapshot.prefs;
        let exit_set = is_exit_node_set(prefs);
        let selected_id = find_selected_exit_node(
            prefs,
            &self.tailnet_exit_nodes,
            &self.mullvad_exit_nodes,
            &snapshot.status,
        )
        .map(|p| p.id.clone());
        let source = self.effective_exit_node_source();

        let mut elements: Vec<Element<Msg>> = Vec::new();

        let mut top: Vec<Element<Msg>> = vec![
            button("Back")
                .compact()
                .icon(Icon::ArrowLeft)
                .on_press(Msg::CloseExitNodePicker)
                .id("exit-node-back")
                .into(),
            text("Exit node").semibold().into(),
            spacer().into(),
        ];
        if exit_set {
            top.push(
                button("Turn off")
                    .compact()
                    .enabled(!self.acting)
                    .on_press(Msg::SelectExitNode(None))
                    .id("exit-node-clear")
                    .into(),
            );
        }
        elements.push(layout::row(top).spacing(8.0).width(Fill).into());

        if !self.mullvad_exit_nodes.is_empty() {
            elements.push(
                segmented(["Tailnet", "Mullvad"], source as usize)
                    .on_select(Msg::ExitNodeSource)
                    .id("exit-node-source")
                    .into(),
            );
        }

        let placeholder = if source == ExitNodeSource::Mullvad {
            "Filter by name, city, or country"
        } else {
            "Filter exit nodes"
        };
        elements.push(
            search_field(&self.exit_node_query)
                .placeholder(placeholder)
                .on_change(Msg::ExitNodeQuery)
                .on_submit(Msg::ExitNodeSubmit)
                .id("exit-node-search")
                .into(),
        );

        let active_country = if source == ExitNodeSource::Mullvad {
            self.active_country_filter()
        } else {
            None
        };
        let active_city = if source == ExitNodeSource::Mullvad {
            self.active_city_filter(active_country)
        } else {
            None
        };

        if source == ExitNodeSource::Mullvad {
            let countries = distinct_countries(&self.mullvad_exit_nodes);
            if !countries.is_empty() {
                let country_selected = match active_country {
                    Some(c) => countries.iter().position(|x| x == c).map(|i| i + 1),
                    None => Some(0),
                };
                let mut country_labels = vec!["All countries".to_owned()];
                country_labels.extend(countries.iter().cloned());
                let country_values: Vec<Option<String>> = std::iter::once(None)
                    .chain(countries.into_iter().map(Some))
                    .collect();
                let mut filters: Vec<Element<Msg>> = vec![
                    dropdown(country_labels, country_selected)
                        .on_select(move |i| Msg::ExitNodeCountry(country_values[i].clone()))
                        .width(Fill)
                        .id("exit-node-country")
                        .into(),
                ];
                if let Some(country) = active_country {
                    let cities = distinct_cities(&self.mullvad_exit_nodes, country);
                    if cities.len() > 1 {
                        let city_selected = match active_city {
                            Some(c) => cities.iter().position(|x| x == c).map(|i| i + 1),
                            None => Some(0),
                        };
                        let mut city_labels = vec!["All cities".to_owned()];
                        city_labels.extend(cities.iter().cloned());
                        let city_values: Vec<Option<String>> = std::iter::once(None)
                            .chain(cities.into_iter().map(Some))
                            .collect();
                        filters.push(
                            dropdown(city_labels, city_selected)
                                .on_select(move |i| Msg::ExitNodeCity(city_values[i].clone()))
                                .width(Fill)
                                .id("exit-node-city")
                                .into(),
                        );
                    }
                }
                elements.push(layout::row(filters).spacing(8.0).width(Fill).into());
            }
        }

        if let Some(card) = self.render_suggested_exit_node_card(snapshot, selected_id.as_deref()) {
            elements.push(card);
        }

        let entries = Arc::new(self.filtered_exit_node_entries(source));
        let query_trimmed = self.exit_node_query.trim();
        let has_filters =
            !query_trimmed.is_empty() || active_country.is_some() || active_city.is_some();
        let count_text = match source {
            ExitNodeSource::Tailnet => {
                let total = self.tailnet_exit_nodes.len();
                let matched = entries
                    .iter()
                    .filter(|e| matches!(e, ExitNodeEntry::Peer(_)))
                    .count();
                if has_filters {
                    format!("{matched} of {total} matching")
                } else if total == 1 {
                    "1 tailnet exit node".to_owned()
                } else {
                    format!("{total} tailnet exit nodes")
                }
            }
            ExitNodeSource::Mullvad => {
                let total = self.mullvad_exit_nodes.len();
                let matched = entries.len();
                if has_filters {
                    format!("{matched} of {total} matching")
                } else if total == 1 {
                    "1 Mullvad exit node".to_owned()
                } else {
                    format!("{total} Mullvad exit nodes")
                }
            }
        };
        elements.push(caption(count_text));

        if entries.is_empty() {
            let empty_msg = if has_filters {
                "No matching exit nodes."
            } else {
                "No exit nodes available."
            };
            elements.push(text(empty_msg).role(Role::Text3).into());
            if has_filters {
                elements.push(
                    button("Clear filters")
                        .compact()
                        .on_press(Msg::ClearExitNodeFilters)
                        .id("exit-node-reset-filters")
                        .into(),
                );
            }
        } else {
            let enabled = !self.acting;
            let show_country = active_country.is_none();
            let selected_id = Arc::new(selected_id);
            let source_peers = self.exit_nodes_for(source).clone();
            elements.push(
                virtual_list(entries.len(), EXIT_NODE_ROW, move |i| match entries[i] {
                    ExitNodeEntry::None => none_exit_node_row(!exit_set, enabled),
                    ExitNodeEntry::Peer(idx) => {
                        let peer = &source_peers[idx];
                        let is_selected = selected_id.as_deref() == Some(peer.id.as_str());
                        exit_node_row(peer, is_selected, enabled, show_country)
                    }
                })
                .id("exit-node-list")
                .height(Fill)
                .into(),
            );
        }

        layout::column(elements)
            .spacing(10.0)
            .width(Fill)
            .height(Fill)
            .into()
    }

    /// Suggested exit node banner shown below the picker's filter controls while
    /// unfiltered, backed by `GET /localapi/v0/suggest-exit-node`.
    fn render_suggested_exit_node_card(
        &self,
        snapshot: &Snapshot,
        selected_id: Option<&str>,
    ) -> Option<Element<Msg>> {
        if !self.exit_node_query.trim().is_empty() {
            return None;
        }
        match &self.suggested_exit_node {
            SuggestionState::Idle | SuggestionState::Loading | SuggestionState::Ready(None) => None,
            SuggestionState::Refreshing => Some(
                container(
                    row![
                        icon(Icon::Zap).size(14.0).role(Role::Accent),
                        text("Finding suggested exit node…").role(Role::Text3),
                    ]
                    .spacing(8.0)
                    .width(Fill),
                )
                .padding(10.0)
                .fill(Tone::Raised)
                .border(Edge::Line)
                .width(Fill)
                .id("suggested-exit-node")
                .into(),
            ),
            SuggestionState::Ready(Some(suggestion)) => {
                let peer = self
                    .tailnet_exit_nodes
                    .iter()
                    .chain(self.mullvad_exit_nodes.iter())
                    .chain(snapshot.status.peers.values())
                    .find(|p| p.id == suggestion.id);
                let location = suggestion
                    .location
                    .as_ref()
                    .or_else(|| peer.and_then(|p| p.location.as_ref()));
                let short = if !suggestion.name.is_empty() {
                    short_name(&suggestion.name)
                } else {
                    peer.map(name).unwrap_or(suggestion.id.as_str())
                };
                let loc_label =
                    location.and_then(|loc| match (loc.city.is_empty(), loc.country.is_empty()) {
                        (false, false) => Some(format!("{}, {}", loc.city, loc.country)),
                        (false, true) => Some(loc.city.clone()),
                        (true, false) => Some(loc.country.clone()),
                        (true, true) => None,
                    });
                let (primary, secondary) = match loc_label {
                    Some(loc) => (loc, (!short.is_empty()).then(|| short.to_owned())),
                    None => (short.to_owned(), None),
                };
                let is_active = selected_id == Some(suggestion.id.as_str());

                let header_row = row![
                    icon(Icon::Zap).size(12.0).role(Role::Accent),
                    text("Suggested").size(11.0).semibold().role(Role::Accent),
                    spacer(),
                    icon_button(Icon::RefreshCw)
                        .compact()
                        .tooltip("Refresh suggestion")
                        .label("Refresh suggestion")
                        .on_press(Msg::RefreshExitNodeSuggestion)
                        .id("exit-node-suggest-refresh"),
                ]
                .spacing(6.0)
                .width(Fill);

                let mut body: Vec<Element<Msg>> = vec![text(primary).semibold().width(Fill).into()];
                if let Some(detail) = secondary {
                    body.push(text(detail).mono().role(Role::Text3).into());
                }
                if is_active {
                    body.push(badge("Active").role(Role::Accent).into());
                } else {
                    body.push(
                        button("Use")
                            .compact()
                            .primary()
                            .enabled(!self.acting)
                            .on_press(Msg::SelectExitNode(Some(suggestion.id.clone())))
                            .id("use-suggested-exit-node")
                            .into(),
                    );
                }

                Some(
                    container(
                        column![header_row, layout::row(body).spacing(8.0).width(Fill)]
                            .spacing(6.0)
                            .width(Fill),
                    )
                    .padding(10.0)
                    .fill(Tone::Raised)
                    .border(Edge::Line)
                    .width(Fill)
                    .id("suggested-exit-node")
                    .into(),
                )
            }
        }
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

/// The first label of a MagicDNS name, or the input itself if it has none.
fn short_name(s: &str) -> &str {
    s.split('.').next().filter(|n| !n.is_empty()).unwrap_or(s)
}

/// A device's MagicDNS name without the tailnet's suffix, or its host
/// name if it has none.
fn name(p: &Peer) -> &str {
    let from_dns = short_name(&p.dns_name);
    if from_dns.is_empty() {
        &p.host_name
    } else {
        from_dns
    }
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

fn none_exit_node_row(selected: bool, enabled: bool) -> Element<Msg> {
    let mut parts: Vec<Element<Msg>> = vec![
        icon(Icon::CircleMinus).size(12.0).role(Role::Text3).into(),
        text("None")
            .role(if selected { Role::Text } else { Role::Text2 })
            .width(Fill)
            .into(),
    ];
    if selected {
        parts.push(icon(Icon::Check).size(14.0).role(Role::Accent).into());
    }
    let row_el = container(
        layout::row(parts)
            .spacing(8.0)
            .padding([0.0, 8.0])
            .width(Fill)
            .height(Fill),
    )
    .width(Fill)
    .height(Length::Fixed(EXIT_NODE_ROW));
    let row_el = if selected {
        row_el.fill(Tone::Raised).border(Edge::Line)
    } else {
        row_el
    };
    let content: Element<Msg> = if enabled {
        mouse_area(row_el)
            .cursor(Cursor::Pointer)
            .on_press(Msg::SelectExitNode(None))
            .into()
    } else {
        row_el.into()
    };
    container(content)
        .padding([0.0, SCROLLBAR_GUTTER, 0.0, 0.0])
        .width(Fill)
        .height(Length::Fixed(EXIT_NODE_ROW))
        .into()
}

fn exit_node_row(p: &Peer, selected: bool, enabled: bool, show_country: bool) -> Element<Msg> {
    let (dot, name_role) = if p.online {
        (Role::Success, Role::Text)
    } else {
        (Role::Faint, Role::Text3)
    };
    let (primary, secondary) = if p.is_mullvad() {
        let loc_label = p.location.as_ref().and_then(|loc| {
            match (loc.city.is_empty(), loc.country.is_empty()) {
                (false, false) if show_country => Some(format!("{}, {}", loc.city, loc.country)),
                (false, _) => Some(loc.city.clone()),
                (true, false) => Some(loc.country.clone()),
                (true, true) => None,
            }
        });
        match loc_label {
            Some(loc) => (loc, Some(name(p).to_owned())),
            None => (name(p).to_owned(), None),
        }
    } else {
        let os = (!p.os.is_empty()).then(|| p.os.clone());
        (name(p).to_owned(), os)
    };

    let mut parts: Vec<Element<Msg>> = vec![
        icon(Icon::Circle).size(10.0).role(dot).into(),
        text(primary).role(name_role).width(Fill).into(),
    ];
    if let Some(detail) = secondary {
        let mut detail_text = text(detail).role(Role::Text3);
        if p.is_mullvad() {
            detail_text = detail_text.mono();
        }
        parts.push(detail_text.into());
    }
    if !p.online {
        parts.push(text("Offline").role(Role::Text3).into());
    }
    if selected {
        parts.push(icon(Icon::Check).size(14.0).role(Role::Accent).into());
    }

    let row_el = container(
        layout::row(parts)
            .spacing(8.0)
            .padding([0.0, 8.0])
            .width(Fill)
            .height(Fill),
    )
    .width(Fill)
    .height(Length::Fixed(EXIT_NODE_ROW));
    let row_el = if selected {
        row_el.fill(Tone::Raised).border(Edge::Line)
    } else {
        row_el
    };
    let content: Element<Msg> = if enabled {
        mouse_area(row_el)
            .cursor(Cursor::Pointer)
            .on_press(Msg::SelectExitNode(Some(p.id.clone())))
            .into()
    } else {
        row_el.into()
    };
    container(content)
        .padding([0.0, SCROLLBAR_GUTTER, 0.0, 0.0])
        .width(Fill)
        .height(Length::Fixed(EXIT_NODE_ROW))
        .into()
}

fn is_exit_node_set(prefs: &Prefs) -> bool {
    !prefs.exit_node_id.is_empty() || !prefs.exit_node_ip.is_empty()
}

fn matches_exit_node_prefs(p: &Peer, prefs: &Prefs) -> bool {
    (!prefs.exit_node_id.is_empty() && p.id == prefs.exit_node_id)
        || (!prefs.exit_node_ip.is_empty()
            && p.tailscale_ips
                .iter()
                .any(|ip| ip.to_string() == prefs.exit_node_ip))
}

fn find_selected_exit_node<'a>(
    prefs: &Prefs,
    tailnet_exit_nodes: &'a [Peer],
    mullvad_exit_nodes: &'a [Peer],
    status: &'a Status,
) -> Option<&'a Peer> {
    if !is_exit_node_set(prefs) {
        return None;
    }
    tailnet_exit_nodes
        .iter()
        .chain(mullvad_exit_nodes.iter())
        .chain(status.peers.values())
        .find(|p| matches_exit_node_prefs(p, prefs))
}

fn exit_node_button_label(exit_set: bool, selected: Option<&Peer>) -> String {
    if !exit_set {
        return "None".to_owned();
    }
    let Some(p) = selected else {
        return "Unavailable".to_owned();
    };
    let base = if p.is_mullvad() {
        match p.location.as_ref() {
            Some(loc) if !loc.city.is_empty() => format!("{} · {}", loc.city, name(p)),
            Some(loc) if !loc.country.is_empty() => format!("{} · {}", loc.country, name(p)),
            _ => name(p).to_owned(),
        }
    } else {
        name(p).to_owned()
    };
    if p.online {
        base
    } else {
        format!("{base} (offline)")
    }
}

/// Partition `status.peers` into tailnet devices, tailnet exit nodes, and
/// Mullvad VPN exit nodes, each in display order.
fn partition_peers(status: &Status) -> (Vec<Peer>, Vec<Peer>, Vec<Peer>) {
    let mut peers = Vec::new();
    let mut tailnet_exit_nodes = Vec::new();
    let mut mullvad_exit_nodes = Vec::new();

    for peer in status.peers.values() {
        if peer.is_mullvad() {
            if peer.exit_node_option {
                mullvad_exit_nodes.push(peer.clone());
            }
        } else {
            peers.push(peer.clone());
            if peer.exit_node_option {
                tailnet_exit_nodes.push(peer.clone());
            }
        }
    }

    peers.sort_by_cached_key(|p| (!p.online, name(p).to_lowercase(), p.id.clone()));
    tailnet_exit_nodes.sort_by_cached_key(|p| (!p.online, name(p).to_lowercase(), p.id.clone()));
    mullvad_exit_nodes.sort_by_cached_key(|p| {
        let (country, city, priority) = p.location.as_ref().map_or_else(
            || (String::new(), String::new(), 0),
            |l| (l.country.to_lowercase(), l.city.to_lowercase(), l.priority),
        );
        (
            !p.online,
            country,
            city,
            Reverse(priority),
            name(p).to_lowercase(),
            p.id.clone(),
        )
    });

    (peers, tailnet_exit_nodes, mullvad_exit_nodes)
}

fn distinct_countries(nodes: &[Peer]) -> Vec<String> {
    let countries: BTreeSet<&str> = nodes
        .iter()
        .filter_map(|p| p.location.as_ref().map(|l| l.country.as_str()))
        .filter(|c| !c.is_empty())
        .collect();
    countries.into_iter().map(str::to_owned).collect()
}

fn distinct_cities(nodes: &[Peer], country: &str) -> Vec<String> {
    let cities: BTreeSet<&str> = nodes
        .iter()
        .filter_map(|p| p.location.as_ref())
        .filter(|l| l.country == country && !l.city.is_empty())
        .map(|l| l.city.as_str())
        .collect();
    cities.into_iter().map(str::to_owned).collect()
}

fn text_matches_query(text: &str, query: &str) -> bool {
    let hay = text.to_lowercase();
    query
        .split_whitespace()
        .all(|token| hay.contains(&token.to_lowercase()))
}

fn peer_matches_query(p: &Peer, query: &str) -> bool {
    let query = query.trim();
    if query.is_empty() {
        return true;
    }
    query.split_whitespace().all(|raw_token| {
        let token = raw_token.to_lowercase();
        let contains = |s: &str| !s.is_empty() && s.to_lowercase().contains(&token);
        contains(name(p))
            || contains(&p.host_name)
            || contains(&p.dns_name)
            || contains(&p.os)
            || p.location.as_ref().is_some_and(|l| {
                contains(&l.country)
                    || contains(&l.country_code)
                    || contains(&l.city)
                    || contains(&l.city_code)
            })
            || p.tailscale_ips
                .iter()
                .any(|ip| ip.to_string().to_lowercase().contains(&token))
    })
}

/// Whether two polled results show the same thing in the window. Ignores
/// traffic and connection counters (such as `rx_bytes` and `tx_bytes`) that
/// change while Tailscale is active without affecting the view.
#[allow(clippy::too_many_arguments)]
fn same_polled(
    old: &PolledState,
    old_peers: &[Peer],
    old_tailnet_exits: &[Peer],
    old_mullvad_exits: &[Peer],
    new: &PolledState,
    new_peers: &[Peer],
    new_tailnet_exits: &[Peer],
    new_mullvad_exits: &[Peer],
) -> bool {
    match (old, new) {
        (Ok(a), Ok(b)) => same_snapshot(
            a,
            old_peers,
            old_tailnet_exits,
            old_mullvad_exits,
            b,
            new_peers,
            new_tailnet_exits,
            new_mullvad_exits,
        ),
        (Err(a), Err(b)) => a.to_string() == b.to_string(),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn same_snapshot(
    a: &Snapshot,
    a_peers: &[Peer],
    a_tailnet_exits: &[Peer],
    a_mullvad_exits: &[Peer],
    b: &Snapshot,
    b_peers: &[Peer],
    b_tailnet_exits: &[Peer],
    b_mullvad_exits: &[Peer],
) -> bool {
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
        && same_peers(a_peers, b_peers)
        && same_peers(a_tailnet_exits, b_tailnet_exits)
        && same_peers(a_mullvad_exits, b_mullvad_exits)
}

fn same_peers(a: &[Peer], b: &[Peer]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_peer(x, y))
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
        && a.tags == b.tags
        && a.location == b.location
}
