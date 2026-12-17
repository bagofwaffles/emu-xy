//! A fake GitHub release on 127.0.0.1 for the fetch tests: the latest-release JSON, the image
//! and its `SHA256SUMS`, answered by a thread until the test process ends. No network.

use std::io::{Read, Write};
use std::net::TcpListener;

/// What the fake release serves.
pub struct Release {
    pub tag: String,
    pub image: Vec<u8>,
    /// The `SHA256SUMS` text; `None` leaves the asset out of the release.
    pub sums: Option<String>,
}

/// Serve `r`; the latest-release URL.
pub fn serve(r: Release) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let mut assets = vec![format!(
        "{{\"name\": \"waffle-boot.ldr\", \"size\": {}, \"browser_download_url\": \"{base}/download/waffle-boot.ldr\"}}",
        r.image.len()
    )];
    if r.sums.is_some() {
        assets.push(format!(
            "{{\"name\": \"SHA256SUMS\", \"size\": 1, \"browser_download_url\": \"{base}/download/SHA256SUMS\"}}"
        ));
    }
    let json = format!(
        "{{\"tag_name\": \"{}\", \"html_url\": \"{base}/releases/{}\", \"assets\": [{}]}}",
        r.tag,
        r.tag,
        assets.join(", ")
    );
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let mut req = Vec::new();
            let mut b = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                match s.read(&mut b) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req.extend_from_slice(&b[..n]),
                }
            }
            let line = String::from_utf8_lossy(&req)
                .lines()
                .next()
                .unwrap_or("")
                .to_string();
            let path = line.split_whitespace().nth(1).unwrap_or("");
            let body: Option<Vec<u8>> = match path {
                "/latest" => Some(json.clone().into_bytes()),
                "/download/waffle-boot.ldr" => Some(r.image.clone()),
                "/download/SHA256SUMS" => r.sums.clone().map(String::into_bytes),
                _ => None,
            };
            let (status, body) = match body {
                Some(b) => ("200 OK", b),
                None => ("404 Not Found", b"not found".to_vec()),
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(head.as_bytes());
            let _ = s.write_all(&body);
        }
    });
    format!("{base}/latest")
}

/// A `SHA256SUMS` line for `image` as `waffle-boot.ldr`.
pub fn sums_for(image: &[u8]) -> String {
    format!(
        "{}  waffle-install.ldr\n{}  waffle-boot.ldr\n",
        "0".repeat(64),
        cli::fetch::hex(&cli::fetch::sha256(image))
    )
}
