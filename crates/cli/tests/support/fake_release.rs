//! A fake GitHub release on 127.0.0.1 for the download tests, here and in `frontend`: the
//! latest-release JSON and the release's files, answered by a thread a request until the test
//! process ends. No network.
#![allow(dead_code)] // each test program uses its part

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the server answers at a path.
#[derive(Clone)]
pub struct Reply {
    pub status: &'static str,
    /// A `Location` header.
    pub location: Option<String>,
    pub body: Vec<u8>,
    /// Wait this long before each 16 KB of the body.
    pub pace: Duration,
}

impl Reply {
    pub fn ok(body: impl Into<Vec<u8>>) -> Reply {
        Reply {
            status: "200 OK",
            location: None,
            body: body.into(),
            pace: Duration::ZERO,
        }
    }

    pub fn status(status: &'static str) -> Reply {
        Reply {
            status,
            ..Reply::ok(status)
        }
    }

    pub fn redirect(to: impl Into<String>) -> Reply {
        Reply {
            location: Some(to.into()),
            ..Reply::status("302 Found")
        }
    }
}

/// A server and what it was asked for.
pub struct Server {
    /// `http://127.0.0.1:PORT`.
    pub base: String,
    /// Each request's head, in order.
    pub requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    /// How many times `path` was asked for.
    pub fn asked(&self, path: &str) -> usize {
        let line = format!("GET {path} ");
        let r = self.requests.lock().unwrap();
        r.iter().filter(|r| r.starts_with(&line)).count()
    }
}

/// Serve the paths `routes` gives for the server's address; any other is a 404.
pub fn server(routes: impl FnOnce(&str) -> Vec<(String, Reply)>) -> Server {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let routes = Arc::new(routes(&base));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let (routes, seen) = (routes.clone(), seen.clone());
            std::thread::spawn(move || answer(s, &routes, &seen));
        }
    });
    Server { base, requests }
}

fn answer(mut s: TcpStream, routes: &[(String, Reply)], seen: &Mutex<Vec<String>>) {
    let mut req = Vec::new();
    let mut b = [0u8; 1024];
    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
        match s.read(&mut b) {
            Ok(0) | Err(_) => break,
            Ok(n) => req.extend_from_slice(&b[..n]),
        }
    }
    let req = String::from_utf8_lossy(&req).to_string();
    let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
    seen.lock().unwrap().push(req);
    let r = routes
        .iter()
        .find(|(p, _)| *p == path)
        .map_or_else(|| Reply::status("404 Not Found"), |(_, r)| r.clone());
    let location = r
        .location
        .map_or(String::new(), |l| format!("Location: {l}\r\n"));
    let head = format!(
        "HTTP/1.1 {}\r\n{location}Content-Length: {}\r\nConnection: close\r\n\r\n",
        r.status,
        r.body.len()
    );
    let _ = s.write_all(head.as_bytes());
    for piece in r.body.chunks(16 * 1024) {
        std::thread::sleep(r.pace);
        if s.write_all(piece).is_err() {
            return;
        }
    }
}

/// A release's JSON: its tag and page, and each file's name, address and size.
pub fn json(tag: &str, page: &str, files: &[(&str, String, usize)]) -> String {
    let files: Vec<String> = files
        .iter()
        .map(|(name, url, size)| {
            format!(
                "{{\"name\": \"{name}\", \"size\": {size}, \"browser_download_url\": \"{url}\"}}"
            )
        })
        .collect();
    format!(
        "{{\"tag_name\": \"{tag}\", \"html_url\": \"{page}\", \"draft\": false, \
         \"prerelease\": false, \"assets\": [{}]}}",
        files.join(", ")
    )
}

/// A waffle-boot release.
pub struct Release {
    pub tag: String,
    pub image: Vec<u8>,
    /// The `SHA256SUMS` text; `None` leaves the asset out of the release.
    pub sums: Option<String>,
}

/// Serve `r`; the latest-release URL.
pub fn serve(r: Release) -> String {
    let s = server(|base| {
        let at = |name: &str| format!("/download/{name}");
        let mut files = vec![("waffle-boot.ldr", r.image)];
        if let Some(s) = r.sums {
            files.push(("SHA256SUMS", s.into_bytes()));
        }
        let listed: Vec<_> = files
            .iter()
            .map(|(n, b)| (*n, format!("{base}{}", at(n)), b.len()))
            .collect();
        let page = format!("{base}/releases/{}", r.tag);
        let mut routes = vec![("/latest".into(), Reply::ok(json(&r.tag, &page, &listed)))];
        routes.extend(files.into_iter().map(|(n, b)| (at(n), Reply::ok(b))));
        routes
    });
    format!("{}/latest", s.base)
}

/// A `SHA256SUMS` line for `image` as `waffle-boot.ldr`.
pub fn sums_for(image: &[u8]) -> String {
    format!(
        "{}  waffle-install.ldr\n{}  waffle-boot.ldr\n",
        "0".repeat(64),
        cli::release::hex(&cli::release::sha256(image))
    )
}
