//! A fake tailscaled: a LocalAPI on a Unix socket that answers each
//! request from a route function and keeps the requests it got.

#![allow(dead_code)] // Each test file uses part of it.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use sukumo_tailscale::tailscale::Client;

pub const RUNNING: &str = include_str!("../fixtures/status-running.json");
pub const NEEDS_LOGIN: &str = include_str!("../fixtures/status-needs-login.json");
pub const PREFS: &str = include_str!("../fixtures/prefs.json");
pub const PROFILES: &str = include_str!("../fixtures/profiles.json");

/// The answer to a poll of the accounts: [`PROFILES`], the first in use.
pub fn profiles(path: &str) -> Option<String> {
    let profiles: serde_json::Value = serde_json::from_str(PROFILES).unwrap();
    match path {
        "profiles/" => Some(reply(200, PROFILES)),
        "profiles/current" => Some(reply(200, &profiles[0].to_string())),
        _ => None,
    }
}

pub struct FakeDaemon {
    pub client: Client,
    path: PathBuf,
    requests: Arc<Mutex<Vec<String>>>,
}

impl FakeDaemon {
    /// Answer each request with `route(method, path)`, a whole HTTP reply
    /// such as [`reply`] makes.
    pub fn start(route: impl Fn(&str, &str) -> String + Send + 'static) -> FakeDaemon {
        let path = socket_path("daemon");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let kept = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let mut reader = BufReader::new(stream);
                let mut request = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        break;
                    }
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
                let mut words = request.split(' ');
                let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
                let answer = route(method, target.trim_start_matches("/localapi/v0/"));
                kept.lock().unwrap().push(request);
                let _ = reader.into_inner().write_all(answer.as_bytes());
            }
        });
        FakeDaemon {
            client: Client::new(&path),
            path,
            requests,
        }
    }

    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    /// The requests other than polls (`GET status` and `GET prefs`).
    pub fn changes(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .filter(|r| !r.starts_with("GET "))
            .collect()
    }
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn reply(code: u16, body: &str) -> String {
    format!("HTTP/1.0 {code} Whatever\r\nContent-Type: application/json\r\n\r\n{body}")
}

/// A request's JSON body.
pub fn body(request: &str) -> serde_json::Value {
    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
}

/// [`PREFS`] with some fields changed.
pub fn prefs_with(changes: serde_json::Value) -> String {
    let mut prefs: serde_json::Value = serde_json::from_str(PREFS).unwrap();
    for (k, v) in changes.as_object().unwrap() {
        prefs[k] = v.clone();
    }
    prefs.to_string()
}

pub fn socket_path(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "sukumo-tailscale-{}-{name}-{n}.sock",
        std::process::id()
    ))
}
