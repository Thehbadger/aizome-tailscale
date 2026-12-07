//! Talking to tailscaled through its LocalAPI: HTTP on its Unix socket,
//! the interface the `tailscale` CLI and Tailscale's own GUIs use.
//!
//! The CLI isn't enough for a GUI: `tailscale up` refuses to reconnect
//! once any setting differs from its flags' defaults (and `tailscale
//! login` resets them), and it can't report the settings themselves.
//! Calls block, so the app makes them off the UI thread.

mod model;

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::json;

pub use model::*;

/// Where tailscaled listens on Linux.
pub const DEFAULT_SOCKET: &str = "/run/tailscale/tailscaled.sock";

/// A LocalAPI client for one tailscaled.
#[derive(Clone, Debug)]
pub struct Client {
    socket: PathBuf,
}

impl Default for Client {
    /// The system's tailscaled, or the one at `$TAILSCALE_SOCKET` (such as a
    /// `tailscaled --tun=userspace-networking --socket=…`).
    fn default() -> Self {
        Client::new(
            std::env::var_os("TAILSCALE_SOCKET")
                .map_or_else(|| DEFAULT_SOCKET.into(), PathBuf::from),
        )
    }
}

/// A change to one setting, as `tailscale set` makes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Setting {
    /// Send internet traffic through this peer (by [`Peer::id`]), or not.
    ExitNode(Option<String>),
    ExitNodeAllowLanAccess(bool),
    AcceptRoutes(bool),
    AcceptDns(bool),
    ShieldsUp(bool),
    AdvertiseExitNode(bool),
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Client {
            socket: socket.into(),
        }
    }

    pub fn status(&self) -> Result<Status, Error> {
        self.json("GET", "status", None)
    }

    pub fn prefs(&self) -> Result<Prefs, Error> {
        self.json("GET", "prefs", None)
    }

    /// Ask tailscaled for a suggested exit node (`tailscale exit-node suggest`).
    /// Returns `Ok(None)` when tailscaled has no exit node to suggest.
    pub fn suggest_exit_node(&self) -> Result<Option<ExitNodeSuggestion>, Error> {
        self.suggest_exit_node_inner(false)
    }

    /// Ask tailscaled for a suggested exit node after probing for fresh latency.
    pub fn suggest_exit_node_with_probe(&self) -> Result<Option<ExitNodeSuggestion>, Error> {
        self.suggest_exit_node_inner(true)
    }

    fn suggest_exit_node_inner(&self, probe: bool) -> Result<Option<ExitNodeSuggestion>, Error> {
        let path = if probe {
            "suggest-exit-node?probe=true"
        } else {
            "suggest-exit-node"
        };
        let suggestion: ExitNodeSuggestion = self.json("GET", path, None)?;
        Ok((!suggestion.id.is_empty()).then_some(suggestion))
    }

    /// Connect (`tailscale up`, keeping every setting).
    pub fn connect(&self) -> Result<Prefs, Error> {
        self.edit(json!({ "WantRunning": true, "WantRunningSet": true }))
    }

    /// Disconnect (`tailscale down`).
    pub fn disconnect(&self) -> Result<Prefs, Error> {
        self.edit(json!({ "WantRunning": false, "WantRunningSet": true }))
    }

    /// Start logging in. The URL to visit shows up as [`Status::auth_url`]
    /// shortly after.
    pub fn login(&self) -> Result<(), Error> {
        self.request("POST", "login-interactive", None).map(drop)
    }

    pub fn set(&self, setting: &Setting) -> Result<Prefs, Error> {
        let edit = match setting {
            Setting::ExitNode(id) => json!({
                "ExitNodeID": id.as_deref().unwrap_or(""), "ExitNodeIDSet": true,
                "ExitNodeIP": "", "ExitNodeIPSet": true,
            }),
            Setting::ExitNodeAllowLanAccess(on) => {
                json!({ "ExitNodeAllowLANAccess": on, "ExitNodeAllowLANAccessSet": true })
            }
            Setting::AcceptRoutes(on) => json!({ "RouteAll": on, "RouteAllSet": true }),
            Setting::AcceptDns(on) => json!({ "CorpDNS": on, "CorpDNSSet": true }),
            Setting::ShieldsUp(on) => json!({ "ShieldsUp": on, "ShieldsUpSet": true }),
            Setting::AdvertiseExitNode(on) => {
                // The default routes, beside whatever subnets it advertises.
                let mut routes = self.prefs()?.advertise_routes;
                routes.retain(|r| !DEFAULT_ROUTES.contains(&r.as_str()));
                if *on {
                    routes.extend(DEFAULT_ROUTES.map(String::from));
                }
                json!({ "AdvertiseRoutes": routes, "AdvertiseRoutesSet": true })
            }
        };
        self.edit(edit)
    }

    /// The accounts this device has logged in to.
    pub fn profiles(&self) -> Result<Vec<Profile>, Error> {
        self.json("GET", "profiles/", None)
    }

    /// The account in use; an empty [`Profile::id`] when logged out.
    pub fn current_profile(&self) -> Result<Profile, Error> {
        self.json("GET", "profiles/current", None)
    }

    /// Switch to another account (`tailscale switch`).
    pub fn switch_profile(&self, id: &str) -> Result<(), Error> {
        self.request("POST", &format!("profiles/{id}"), None)
            .map(drop)
    }

    /// Change some settings (an `ipn.MaskedPrefs`), and get all of them back.
    fn edit(&self, masked: serde_json::Value) -> Result<Prefs, Error> {
        self.json("PATCH", "prefs", Some(masked.to_string().as_bytes()))
    }

    fn json<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
    ) -> Result<T, Error> {
        Ok(serde_json::from_slice(&self.request(method, path, body)?)?)
    }

    /// One request, as HTTP/1.0 so the reply ends where the connection does
    /// rather than coming chunked.
    fn request(&self, method: &str, path: &str, body: Option<&[u8]>) -> Result<Vec<u8>, Error> {
        let mut stream = UnixStream::connect(&self.socket).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => Error::NotRunning,
            _ => Error::Io(e),
        })?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let body = body.unwrap_or_default();
        write!(
            stream,
            "{method} /localapi/v0/{path} HTTP/1.0\r\nHost: local-tailscaled.sock\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )?;
        stream.write_all(body)?;
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply)?;

        let bad = || {
            Error::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "not an HTTP reply from tailscaled",
            ))
        };
        let split = reply
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(bad)?;
        let head = std::str::from_utf8(&reply[..split]).map_err(|_| bad())?;
        let code: u16 = head
            .split(' ')
            .nth(1)
            .and_then(|c| c.parse().ok())
            .ok_or_else(bad)?;
        let body = reply[split + 4..].to_vec();
        match code {
            200..=299 => Ok(body),
            403 => Err(Error::AccessDenied),
            _ => {
                // Errors come as {"Error": "…"} or as plain text.
                let message = serde_json::from_slice::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.get("Error")?.as_str().map(String::from))
                    .unwrap_or_else(|| String::from_utf8_lossy(&body).trim().to_owned());
                Err(Error::Api { code, message })
            }
        }
    }
}

#[derive(Debug)]
pub enum Error {
    /// No tailscaled at the socket.
    NotRunning,
    /// tailscaled only lets root and its operator change things.
    AccessDenied,
    /// tailscaled refused the request.
    Api {
        code: u16,
        message: String,
    },
    Io(io::Error),
    Json(serde_json::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotRunning => write!(f, "tailscaled isn't running"),
            Error::AccessDenied => write!(
                f,
                "only Tailscale's operator can change this: run `sudo tailscale set --operator=$USER` once \
                 (on NixOS, add \"--operator=<you>\" to services.tailscale.extraSetFlags)"
            ),
            Error::Api { code, message } => write!(f, "tailscaled: {message} ({code})"),
            Error::Io(e) => write!(f, "talking to tailscaled: {e}"),
            Error::Json(e) => write!(f, "reading tailscaled's reply: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}
