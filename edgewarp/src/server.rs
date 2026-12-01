//! Tiny local web server for the live control page (http://127.0.0.1:47800).
//! Only answers requests addressed to 127.0.0.1/localhost, and changes need a custom header, so other
//! websites open in the browser cannot change anything.

use crate::config::Config;
use crate::util::log;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const PORT: u16 = 47800;
const PAGE: &str = include_str!("panel.html");

#[derive(Clone, Default)]
pub struct Status {
    pub virt_w: u32,
    pub virt_h: u32,
    pub tv_w: u32,
    pub tv_h: u32,
    pub actual_mag_h: f64,
    pub actual_mag_v: f64,
    pub profile_h: Vec<f64>,
    pub profile_v: Vec<f64>,
    pub ladder_mag_h: Vec<f64>,
    pub ladder_mag_v: Vec<f64>,
    pub busy: bool,
    pub message: String,
}

pub struct Shared {
    pub cfg: Config,
    pub status: Status,
    pub pending: Option<Config>,
    pub quit: bool,
    pub shot: bool,
    pub open_folder: bool,
    pub shots_dir: String,
}

pub fn start(shared: Arc<Mutex<Shared>>) {
    let listener = match TcpListener::bind(("127.0.0.1", PORT)) {
        Ok(l) => l,
        Err(e) => {
            log(&format!("control page unavailable, port {PORT}: {e}"));
            return;
        }
    };
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let sh = shared.clone();
            std::thread::spawn(move || {
                if let Err(e) = handle(s, sh) {
                    log(&format!("control page request failed: {e}"));
                }
            });
        }
    });
}

fn json_list(v: &[f64]) -> String {
    let items: Vec<String> = v.iter().map(|x| format!("{x:.4}")).collect();
    format!("[{}]", items.join(","))
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn state_json(sh: &Shared) -> String {
    let c = sh.pending.as_ref().unwrap_or(&sh.cfg);
    let s = &sh.status;
    format!(
        "{{\"mag_h\":{},\"mag_v\":{},\"curve\":{},\"center_x\":{},\"center_y\":{},\"filter\":{},\"overlay\":{},\"scale_percent\":{},\
\"virt_w\":{},\"virt_h\":{},\"tv_w\":{},\"tv_h\":{},\"actual_mag_h\":{:.4},\"actual_mag_v\":{:.4},\"profile_h\":{},\"profile_v\":{},\
\"ladder_mag_h\":{},\"ladder_mag_v\":{},\"busy\":{},\"message\":\"{}\",\"shots_dir\":\"{}\"}}",
        c.mag_h, c.mag_v, c.curve, c.center_x, c.center_y, c.filter, c.overlay, c.scale_percent,
        s.virt_w, s.virt_h, s.tv_w, s.tv_h, s.actual_mag_h, s.actual_mag_v, json_list(&s.profile_h), json_list(&s.profile_v),
        json_list(&s.ladder_mag_h), json_list(&s.ladder_mag_v), s.busy || sh.pending.is_some(), esc(&s.message), esc(&sh.shots_dir)
    )
}

fn handle(mut s: TcpStream, sh: Arc<Mutex<Shared>>) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 32 * 1024 {
        let n = s.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let req = String::from_utf8_lossy(&buf).to_string();
    let mut lines = req.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let mut host = "";
    let mut allowed = false;
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            if k == "host" {
                host = v.trim();
            } else if k == "x-edgewarp" {
                allowed = true;
            }
        }
    }
    let host_ok = host == format!("127.0.0.1:{PORT}") || host == format!("localhost:{PORT}");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    let (code, ctype, body) = if !host_ok {
        ("403 Forbidden", "text/plain", "forbidden".to_string())
    } else if method == "GET" && (path == "/" || path == "/index.html") {
        // A panel.html next to the exe wins, so the page can be updated without restarting EdgeWarp.
        let page = std::fs::read_to_string(crate::util::exe_dir().join("panel.html")).unwrap_or_else(|_| PAGE.to_string());
        ("200 OK", "text/html; charset=utf-8", page)
    } else if method == "GET" && path == "/api/state" {
        ("200 OK", "application/json", state_json(&sh.lock().unwrap()))
    } else if method == "POST" && path == "/api/set" && allowed {
        let mut g = sh.lock().unwrap();
        let mut next = g.pending.clone().unwrap_or_else(|| g.cfg.clone());
        for kv in query.split('&') {
            if let Some((k, v)) = kv.split_once('=') {
                if matches!(k, "mag_h" | "mag_v" | "curve" | "center_x" | "center_y" | "filter" | "overlay" | "scale_percent") {
                    next.set(k, v);
                }
            }
        }
        g.pending = Some(next);
        ("200 OK", "application/json", state_json(&g))
    } else if method == "POST" && path == "/api/screenshot" && allowed {
        let mut g = sh.lock().unwrap();
        g.shot = true;
        ("200 OK", "application/json", state_json(&g))
    } else if method == "POST" && path == "/api/open-folder" && allowed {
        sh.lock().unwrap().open_folder = true;
        ("200 OK", "application/json", "{\"ok\":true}".to_string())
    } else if method == "POST" && path == "/api/off" && allowed {
        sh.lock().unwrap().quit = true;
        ("200 OK", "application/json", "{\"ok\":true}".to_string())
    } else {
        ("404 Not Found", "text/plain", "not found".to_string())
    };
    let head = format!(
        "HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes())?;
    s.write_all(body.as_bytes())?;
    s.flush()
}
