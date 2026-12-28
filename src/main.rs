//! طيّارة ورق (Tayara Waraqa)
//! نقل ملفات ونصوص بين أجهزة نفس الشبكة المحلية، من غير أي مكتبات خارجية.
//!
//! - اكتشاف الأجهزة: UDP broadcast
//! - نقل الملفات: TCP مع تحقق CRC32
//! - واجهة ويب محلية مدمجة فيها حركة الطيارة

use std::collections::HashSet;
use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod overlay;

const DEFAULT_TCP_PORT: u16 = 47821;
const DEFAULT_DISCOVERY_PORT: u16 = 47822;
const DEFAULT_UI_PORT: u16 = 47820;
const CHUNK: usize = 64 * 1024;

#[derive(Clone, Debug)]
struct Config {
    name: String,
    tcp_port: u16,
    discovery_port: u16,
    ui_port: u16,
    dir: PathBuf,
    ui: bool,
    overlay: bool,
    pin: String,
}

#[derive(Clone, Debug)]
struct Peer {
    name: String,
    addr: SocketAddr,
}

#[derive(Clone, Debug)]
struct Event {
    id: u64,
    kind: String, // "sent" | "received" | "error"
    name: String,
    size: u64,
    peer: String,
    path: String,
}

#[derive(Default)]
struct Shared {
    events: Vec<Event>,
    next_id: u64,
    progress: f64, // 0..=1, -1 = idle
    status: String,
}

type State = Arc<Mutex<Shared>>;

fn new_state() -> State {
    Arc::new(Mutex::new(Shared {
        progress: -1.0,
        status: "جاهز للإقلاع".into(),
        ..Default::default()
    }))
}

fn push_event(state: &State, kind: &str, name: &str, size: u64, peer: &str, path: &str) {
    let mut s = state.lock().unwrap();
    s.next_id += 1;
    let id = s.next_id;
    s.events.push(Event {
        id,
        kind: kind.into(),
        name: name.into(),
        size,
        peer: peer.into(),
        path: path.into(),
    });
    if s.events.len() > 50 {
        s.events.remove(0);
    }
}

fn set_progress(state: &State, p: f64, status: &str) {
    let mut s = state.lock().unwrap();
    s.progress = p;
    if !status.is_empty() {
        s.status = status.into();
    }
}

/* ---------------- CRC32 ---------------- */

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    crc = !crc;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB88320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    !crc
}

#[cfg(test)]
fn crc32(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

/* ---------------- helpers ---------------- */

fn sanitize_filename(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("file")
        .trim()
        .trim_matches('.');
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cleaned.is_empty() {
        "file".into()
    } else {
        cleaned.chars().take(180).collect()
    }
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let ext = path
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    for i in 1..10000 {
        let c = dir.join(format!("{stem} ({i}){ext}"));
        if !c.exists() {
            return c;
        }
    }
    dir.join(format!("{stem}-{}.{}", now_secs(), ext.trim_start_matches('.')))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn json_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn human_size(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

fn default_dir() -> PathBuf {
    if let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
        let downloads = PathBuf::from(&home).join("Downloads").join("TayaraWaraqa");
        return downloads;
    }
    PathBuf::from("TayaraWaraqa")
}

fn generate_pin() -> String {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mixed = (t ^ (std::process::id() as u128).wrapping_mul(0x9E3779B97F4A7C15)) % 10000;
    format!("{mixed:04}")
}

fn lan_ip() -> Option<String> {
    let socket = UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    socket.connect(("8.8.8.8", 80)).ok()?;
    socket.local_addr().ok().map(|a| a.ip().to_string())
}

fn device_name() -> String {
    env::var("COMPUTERNAME")
        .or_else(|_| env::var("HOSTNAME"))
        .unwrap_or_else(|_| "جهازي".into())
}

/* ---------------- discovery ---------------- */

fn discovery_responder(cfg: Config) -> io::Result<()> {
    let socket = UdpSocket::bind(("0.0.0.0", cfg.discovery_port))?;
    let mut buf = [0u8; 512];
    loop {
        let (n, from) = socket.recv_from(&mut buf)?;
        let msg = String::from_utf8_lossy(&buf[..n]).into_owned();
        let parts: Vec<&str> = msg.split_whitespace().collect();
        if parts.len() >= 2 && parts[0] == "TAYARA1" && parts[1] == "DISCOVER" {
            let reply = format!(
                "TAYARA1 HERE {} {}",
                percent_encode(&cfg.name),
                cfg.tcp_port
            );
            let _ = socket.send_to(reply.as_bytes(), from);
        }
    }
}

fn discover(cfg: &Config, wait: Duration) -> Vec<Peer> {
    let mut peers = Vec::new();
    let socket = match UdpSocket::bind(("0.0.0.0", 0)) {
        Ok(s) => s,
        Err(_) => return peers,
    };
    let _ = socket.set_broadcast(true);
    let _ = socket.set_read_timeout(Some(Duration::from_millis(200)));
    let msg = format!(
        "TAYARA1 DISCOVER {} {}",
        percent_encode(&cfg.name),
        cfg.tcp_port
    );
    let _ = socket.send_to(
        msg.as_bytes(),
        ("255.255.255.255", cfg.discovery_port),
    );
    // Also probe loopback so two instances on one machine can find each other in tests.
    let _ = socket.send_to(msg.as_bytes(), ("127.0.0.1", cfg.discovery_port));

    let start = Instant::now();
    let mut seen: HashSet<SocketAddr> = HashSet::new();
    let mut buf = [0u8; 512];
    while start.elapsed() < wait {
        match socket.recv_from(&mut buf) {
            Ok((n, from)) => {
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                let parts: Vec<&str> = text.split_whitespace().collect();
                if parts.len() >= 4 && parts[0] == "TAYARA1" && parts[1] == "HERE" {
                    if let Ok(port) = parts[3].parse::<u16>() {
                        let addr = SocketAddr::new(from.ip(), port);
                        // Skip ourselves (same name + same tcp port on loopback).
                        if percent_decode(parts[2]) == cfg.name && port == cfg.tcp_port {
                            continue;
                        }
                        if seen.insert(addr) {
                            peers.push(Peer {
                                name: percent_decode(parts[2]),
                                addr,
                            });
                        }
                    }
                }
            }
            Err(_) => continue,
        }
    }
    peers.sort_by(|a, b| a.name.cmp(&b.name));
    peers
}

/* ---------------- transfer ---------------- */

fn receive_loop(cfg: Config, state: State) -> io::Result<()> {
    fs::create_dir_all(&cfg.dir)?;
    let listener = TcpListener::bind(("0.0.0.0", cfg.tcp_port))?;
    println!(
        "طيّارة ورق جاهزة تستقبل على المنفذ {} — الملفات هتنزل في {}",
        cfg.tcp_port,
        cfg.dir.display()
    );
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let cfg2 = cfg.clone();
                let state2 = state.clone();
                thread::spawn(move || {
                    if let Err(e) = handle_receive(s, &cfg2, &state2) {
                        eprintln!("خطأ في الاستقبال: {e}");
                        push_event(&state2, "error", "", 0, "", &e.to_string());
                    }
                });
            }
            Err(e) => eprintln!("خطأ في الاتصال: {e}"),
        }
    }
    Ok(())
}

fn handle_receive(stream: TcpStream, cfg: &Config, state: &State) -> io::Result<()> {
    let peer_ip = stream
        .peer_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_default();
    let mut reader = BufReader::with_capacity(CHUNK, stream.try_clone()?);
    let mut writer = stream;
    let mut header = String::new();
    reader.read_line(&mut header)?;
    let parts: Vec<&str> = header.split_whitespace().collect();
    if parts.len() < 5 || parts[0] != "TAYARA1" || parts[1] != "FILE" {
        let _ = writer.write_all(b"ERR bad-header\n");
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad header"));
    }
    let size: u64 = parts[2].parse().unwrap_or(0);
    let expected_crc: u32 = u32::from_str_radix(parts[3], 16).unwrap_or(0);
    let filename = sanitize_filename(&percent_decode(parts[4]));
    let sender = if parts.len() >= 6 {
        percent_decode(parts[5])
    } else {
        peer_ip.clone()
    };

    fs::create_dir_all(&cfg.dir)?;
    let final_path = unique_path(&cfg.dir, &filename);
    let tmp_path = cfg.dir.join(format!(".tayara-{}-{}.part", now_secs(), filename));
    writer.write_all(b"READY\n")?;
    writer.flush()?;

    set_progress(state, 0.0, &format!("طيارة جاية من {sender} شايلة {filename}"));
    if cfg.overlay {
        overlay::fly(-1, &filename);
    }
    let mut file = File::create(&tmp_path)?;
    let mut remaining = size;
    let mut crc: u32 = 0;
    let mut buf = vec![0u8; CHUNK];
    while remaining > 0 {
        let want = remaining.min(CHUNK as u64) as usize;
        let n = reader.read(&mut buf[..want])?;
        if n == 0 {
            let _ = fs::remove_file(&tmp_path);
            set_progress(state, -1.0, "الطيارة وقعت في الطريق");
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed early",
            ));
        }
        file.write_all(&buf[..n])?;
        crc = crc32_update(crc, &buf[..n]);
        remaining -= n as u64;
        if size > 0 {
            set_progress(state, 1.0 - remaining as f64 / size as f64, "");
        }
    }
    file.flush()?;
    drop(file);

    if expected_crc != 0 && expected_crc != crc {
        let _ = fs::remove_file(&tmp_path);
        let _ = writer.write_all(b"ERR crc\n");
        set_progress(state, -1.0, "الملف وصل تالف، اترمى");
        return Err(io::Error::new(io::ErrorKind::InvalidData, "crc mismatch"));
    }
    fs::rename(&tmp_path, &final_path)?;
    writer.write_all(format!("DONE {crc:08x}\n").as_bytes())?;
    writer.flush()?;
    set_progress(state, 1.0, &format!("وصل {filename} من {sender}"));
    push_event(
        state,
        "received",
        &filename,
        size,
        &sender,
        &final_path.to_string_lossy(),
    );
    println!("وصل {filename} ({}) من {sender}", human_size(size));
    Ok(())
}

/// Send bytes from a reader to a peer. Returns the CRC of what was sent.
fn send_stream<R: Read>(
    peer: SocketAddr,
    filename: &str,
    size: u64,
    sender_name: &str,
    reader: &mut R,
    state: &State,
) -> io::Result<u32> {
    let stream = TcpStream::connect_timeout(&peer, Duration::from_secs(5))?;
    stream.set_nodelay(true).ok();
    let mut writer = stream.try_clone()?;
    let mut reader_sock = BufReader::new(stream);
    let header = format!(
        "TAYARA1 FILE {} 00000000 {} {}\n",
        size,
        percent_encode(filename),
        percent_encode(sender_name)
    );
    writer.write_all(header.as_bytes())?;
    writer.flush()?;
    let mut line = String::new();
    reader_sock.read_line(&mut line)?;
    if !line.starts_with("READY") {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("peer refused: {}", line.trim()),
        ));
    }
    let mut crc: u32 = 0;
    let mut sent: u64 = 0;
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        crc = crc32_update(crc, &buf[..n]);
        sent += n as u64;
        if size > 0 {
            set_progress(state, sent as f64 / size as f64, "");
        }
    }
    writer.flush()?;
    let mut done = String::new();
    reader_sock.read_line(&mut done)?;
    if !done.starts_with("DONE") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("transfer not confirmed: {}", done.trim()),
        ));
    }
    let remote_crc = done
        .split_whitespace()
        .nth(1)
        .and_then(|s| u32::from_str_radix(s, 16).ok())
        .unwrap_or(0);
    if remote_crc != 0 && remote_crc != crc {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "crc mismatch"));
    }
    Ok(crc)
}

fn send_file(cfg: &Config, state: &State, peer: &Peer, path: &Path) -> io::Result<()> {
    let meta = fs::metadata(path)?;
    let filename = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let mut file = File::open(path)?;
    set_progress(
        state,
        0.0,
        &format!("الطيارة طارت بـ{filename} ناحية {}", peer.name),
    );
    if cfg.overlay {
        overlay::fly(1, &filename);
    }
    send_stream(peer.addr, &filename, meta.len(), &cfg.name, &mut file, state)?;
    set_progress(state, 1.0, &format!("وصل {filename} عند {}", peer.name));
    push_event(state, "sent", &filename, meta.len(), &peer.name, "");
    Ok(())
}

fn send_text(cfg: &Config, state: &State, peer: &Peer, text: &str) -> io::Result<()> {
    let name = format!("رسالة-{}.txt", now_secs());
    let bytes = text.as_bytes();
    let mut cursor = io::Cursor::new(bytes.to_vec());
    set_progress(state, 0.0, &format!("الطيارة طارت برسالة ناحية {}", peer.name));
    if cfg.overlay {
        overlay::fly(1, "رسالة");
    }
    send_stream(peer.addr, &name, bytes.len() as u64, &cfg.name, &mut cursor, state)?;
    set_progress(state, 1.0, &format!("الرسالة وصلت عند {}", peer.name));
    push_event(state, "sent", &name, bytes.len() as u64, &peer.name, "");
    Ok(())
}

/* ---------------- local web UI ---------------- */

const UI_HTML: &str = include_str!("ui.html");

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        let mut it = pair.splitn(2, '=');
        if it.next() == Some(key) {
            return it.next().map(percent_decode);
        }
    }
    None
}

fn http_reply(writer: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = writer.write_all(head.as_bytes());
    let _ = writer.write_all(body);
    let _ = writer.flush();
}

fn handle_http(stream: TcpStream, cfg: &Config, state: &State) -> io::Result<()> {
    let from_loopback = stream
        .peer_addr()
        .map(|a| a.ip().is_loopback())
        .unwrap_or(false);
    let mut reader = BufReader::with_capacity(CHUNK, stream.try_clone()?);
    let mut writer = stream;
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let mut content_length: u64 = 0;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.clone(), String::new()),
    };

    // من بره الجهاز نفسه (الموبايل) لازم الرقم السري
    if !from_loopback && path.starts_with("/api/") {
        let given = query_param(&query, "pin").unwrap_or_default();
        if given != cfg.pin {
            http_reply(&mut writer, "401 Unauthorized", "text/plain; charset=utf-8", "الرقم السري غلط".as_bytes());
            return Ok(());
        }
    }

    match (method.as_str(), path.as_str()) {
        ("GET", "/") => http_reply(&mut writer, "200 OK", "text/html; charset=utf-8", UI_HTML.as_bytes()),
        ("GET", "/api/peers") => {
            let peers = discover(cfg, Duration::from_millis(1200));
            let items: Vec<String> = peers
                .iter()
                .map(|p| {
                    format!(
                        "{{\"name\":\"{}\",\"addr\":\"{}\"}}",
                        json_escape(&p.name),
                        p.addr
                    )
                })
                .collect();
            http_reply(
                &mut writer,
                "200 OK",
                "application/json; charset=utf-8",
                format!("[{}]", items.join(",")).as_bytes(),
            );
        }
        ("GET", "/api/state") => {
            let s = state.lock().unwrap();
            let events: Vec<String> = s
                .events
                .iter()
                .map(|e| {
                    format!(
                        "{{\"id\":{},\"kind\":\"{}\",\"name\":\"{}\",\"size\":{},\"peer\":\"{}\",\"path\":\"{}\"}}",
                        e.id,
                        e.kind,
                        json_escape(&e.name),
                        e.size,
                        json_escape(&e.peer),
                        json_escape(&e.path)
                    )
                })
                .collect();
            let body = format!(
                "{{\"status\":\"{}\",\"progress\":{},\"events\":[{}]}}",
                json_escape(&s.status),
                s.progress,
                events.join(",")
            );
            http_reply(&mut writer, "200 OK", "application/json; charset=utf-8", body.as_bytes());
        }
        ("POST", "/api/send") => {
            let addr_s = query_param(&query, "addr").unwrap_or_default();
            let peer_name = query_param(&query, "peer").unwrap_or_else(|| "جهاز".into());
            let filename = sanitize_filename(&query_param(&query, "name").unwrap_or_else(|| "file".into()));
            let addr: SocketAddr = match addr_s.parse() {
                Ok(a) => a,
                Err(_) => {
                    http_reply(&mut writer, "400 Bad Request", "text/plain; charset=utf-8", "عنوان جهاز غلط".as_bytes());
                    return Ok(());
                }
            };
            set_progress(state, 0.0, &format!("الطيارة طارت بـ{filename} ناحية {peer_name}"));
            if cfg.overlay {
                overlay::fly(1, &filename);
            }
            let mut limited = reader.take(content_length);
            match send_stream(addr, &filename, content_length, &cfg.name, &mut limited, state) {
                Ok(_) => {
                    set_progress(state, 1.0, &format!("وصل {filename} عند {peer_name}"));
                    push_event(state, "sent", &filename, content_length, &peer_name, "");
                    http_reply(&mut writer, "200 OK", "text/plain; charset=utf-8", "وصل".as_bytes());
                }
                Err(e) => {
                    set_progress(state, -1.0, "الطيارة ما وصلتش");
                    http_reply(&mut writer, "502 Bad Gateway", "text/plain; charset=utf-8", e.to_string().as_bytes());
                }
            }
        }
        ("POST", "/api/text") => {
            let addr_s = query_param(&query, "addr").unwrap_or_default();
            let peer_name = query_param(&query, "peer").unwrap_or_else(|| "جهاز".into());
            let mut body = vec![0u8; content_length.min(1_000_000) as usize];
            reader.read_exact(&mut body)?;
            let text = String::from_utf8_lossy(&body).into_owned();
            let peer = Peer {
                name: peer_name,
                addr: match addr_s.parse() {
                    Ok(a) => a,
                    Err(_) => {
                        http_reply(&mut writer, "400 Bad Request", "text/plain; charset=utf-8", "عنوان جهاز غلط".as_bytes());
                        return Ok(());
                    }
                },
            };
            match send_text(cfg, state, &peer, &text) {
                Ok(()) => http_reply(&mut writer, "200 OK", "text/plain; charset=utf-8", "وصلت".as_bytes()),
                Err(e) => http_reply(&mut writer, "502 Bad Gateway", "text/plain; charset=utf-8", e.to_string().as_bytes()),
            }
        }
        ("POST", "/api/upload") => {
            // رفع مباشر للجهاز ده (من الموبايل)
            let filename = sanitize_filename(&query_param(&query, "name").unwrap_or_else(|| "file".into()));
            let from = query_param(&query, "from").unwrap_or_else(|| "الموبايل".into());
            fs::create_dir_all(&cfg.dir).ok();
            let final_path = unique_path(&cfg.dir, &filename);
            let tmp_path = cfg.dir.join(format!(".tayara-{}-{}.part", now_secs(), filename));
            set_progress(state, 0.0, &format!("طيارة جاية من {from} شايلة {filename}"));
            if cfg.overlay {
                overlay::fly(-1, &filename);
            }
            let mut limited = reader.take(content_length);
            let result = (|| -> io::Result<u64> {
                let mut file = File::create(&tmp_path)?;
                let mut written = 0u64;
                let mut buf = vec![0u8; CHUNK];
                loop {
                    let n = limited.read(&mut buf)?;
                    if n == 0 { break; }
                    file.write_all(&buf[..n])?;
                    written += n as u64;
                    if content_length > 0 {
                        set_progress(state, written as f64 / content_length as f64, "");
                    }
                }
                file.flush()?;
                drop(file);
                fs::rename(&tmp_path, &final_path)?;
                Ok(written)
            })();
            match result {
                Ok(written) => {
                    set_progress(state, 1.0, &format!("وصل {filename} من {from}"));
                    push_event(state, "received", &filename, written, &from, &final_path.to_string_lossy());
                    http_reply(&mut writer, "200 OK", "text/plain; charset=utf-8", "وصل".as_bytes());
                }
                Err(e) => {
                    let _ = fs::remove_file(&tmp_path);
                    set_progress(state, -1.0, "الطيارة ما وصلتش");
                    http_reply(&mut writer, "500 Internal Server Error", "text/plain; charset=utf-8", e.to_string().as_bytes());
                }
            }
        }
        ("POST", "/api/upload-text") => {
            let from = query_param(&query, "from").unwrap_or_else(|| "الموبايل".into());
            let mut body = vec![0u8; content_length.min(1_000_000) as usize];
            reader.read_exact(&mut body)?;
            let text = String::from_utf8_lossy(&body).into_owned();
            fs::create_dir_all(&cfg.dir).ok();
            let name = format!("رسالة-{}.txt", now_secs());
            let path = unique_path(&cfg.dir, &name);
            match fs::write(&path, &text) {
                Ok(()) => {
                    if cfg.overlay {
                        overlay::fly(-1, "رسالة");
                    }
                    set_progress(state, 1.0, &format!("رسالة وصلت من {from}"));
                    push_event(state, "received", &name, text.len() as u64, &from, &path.to_string_lossy());
                    http_reply(&mut writer, "200 OK", "text/plain; charset=utf-8", "وصلت".as_bytes());
                }
                Err(e) => http_reply(&mut writer, "500 Internal Server Error", "text/plain; charset=utf-8", e.to_string().as_bytes()),
            }
        }
        ("GET", "/api/files") => {
            let mut items = Vec::new();
            if let Ok(entries) = fs::read_dir(&cfg.dir) {
                let mut files: Vec<(String, u64, u64)> = entries
                    .flatten()
                    .filter_map(|e| {
                        let meta = e.metadata().ok()?;
                        if !meta.is_file() { return None; }
                        let name = e.file_name().to_string_lossy().into_owned();
                        if name.starts_with(".tayara-") { return None; }
                        let modified = meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        Some((name, meta.len(), modified))
                    })
                    .collect();
                files.sort_by(|a, b| b.2.cmp(&a.2));
                for (name, size, _) in files.into_iter().take(50) {
                    items.push(format!(
                        "{{\"name\":\"{}\",\"size\":{}}}",
                        json_escape(&name),
                        size
                    ));
                }
            }
            http_reply(&mut writer, "200 OK", "application/json; charset=utf-8", format!("[{}]", items.join(",")).as_bytes());
        }
        ("GET", "/api/download") => {
            let name = sanitize_filename(&query_param(&query, "name").unwrap_or_default());
            let path = cfg.dir.join(&name);
            match fs::read(&path) {
                Ok(bytes) => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename*=UTF-8''{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        percent_encode(&name),
                        bytes.len()
                    );
                    let _ = writer.write_all(head.as_bytes());
                    let _ = writer.write_all(&bytes);
                    let _ = writer.flush();
                }
                Err(_) => http_reply(&mut writer, "404 Not Found", "text/plain; charset=utf-8", "الملف مش موجود".as_bytes()),
            }
        }
        _ => http_reply(&mut writer, "404 Not Found", "text/plain; charset=utf-8", "مش موجود".as_bytes()),
    }
    Ok(())
}

fn ui_loop(cfg: Config, state: State) -> io::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", cfg.ui_port))?;
    println!("الواجهة: http://127.0.0.1:{}", cfg.ui_port);
    if let Some(ip) = lan_ip() {
        println!("من الموبايل: http://{ip}:{}  (الرقم السري: {})", cfg.ui_port, cfg.pin);
    } else {
        println!("من الموبايل: افتح عنوان الجهاز على الشبكة والمنفذ {} (الرقم السري: {})", cfg.ui_port, cfg.pin);
    }
    for stream in listener.incoming() {
        if let Ok(s) = stream {
            let cfg2 = cfg.clone();
            let state2 = state.clone();
            thread::spawn(move || {
                let _ = handle_http(s, &cfg2, &state2);
            });
        }
    }
    Ok(())
}

/* ---------------- CLI ---------------- */

fn print_help() {
    println!(
        "طيّارة ورق — نقل ملفات بين أجهزة نفس الشبكة\n\n\
         الاستخدام:\n\
         \x20 tayara-waraqa                     شغل البرنامج وافتح الواجهة\n\
         \x20 tayara-waraqa peers               دور على أجهزة شغالة على الشبكة\n\
         \x20 tayara-waraqa send <ملف>          ابعت ملف لأول جهاز تلاقيه\n\
         \x20 tayara-waraqa send <ملف> --to 192.168.1.5:47821\n\
         \x20 tayara-waraqa text \"رسالة\"        ابعت رسالة نصية\n\
         \x20 tayara-waraqa fly                 جرب الطيارة فوق سطح المكتب\n\n\
         اختيارات:\n\
         \x20 --name <اسم>        اسم جهازك اللي يظهر للباقيين\n\
         \x20 --dir <مجلد>        مجلد استقبال الملفات\n\
         \x20 --port <رقم>        منفذ الاستقبال (الافتراضي {DEFAULT_TCP_PORT})\n\
         \x20 --ui-port <رقم>     منفذ الواجهة (الافتراضي {DEFAULT_UI_PORT})\n\
         \x20 --no-ui             استقبال بس من غير واجهة\n\
         \x20 --no-overlay        من غير طيارة فوق سطح المكتب\n\
         \x20 --pin <رقم>         رقم سري ثابت لدخول الموبايل"
    );
}

fn parse_args() -> (Config, Vec<String>) {
    let mut cfg = Config {
        name: device_name(),
        tcp_port: DEFAULT_TCP_PORT,
        discovery_port: DEFAULT_DISCOVERY_PORT,
        ui_port: DEFAULT_UI_PORT,
        dir: default_dir(),
        ui: true,
        overlay: true,
        pin: generate_pin(),
    };
    let args: Vec<String> = env::args().skip(1).collect();
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" if i + 1 < args.len() => {
                cfg.name = args[i + 1].clone();
                i += 2;
            }
            "--dir" if i + 1 < args.len() => {
                cfg.dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--port" if i + 1 < args.len() => {
                cfg.tcp_port = args[i + 1].parse().unwrap_or(DEFAULT_TCP_PORT);
                i += 2;
            }
            "--discovery-port" if i + 1 < args.len() => {
                cfg.discovery_port = args[i + 1].parse().unwrap_or(DEFAULT_DISCOVERY_PORT);
                i += 2;
            }
            "--ui-port" if i + 1 < args.len() => {
                cfg.ui_port = args[i + 1].parse().unwrap_or(DEFAULT_UI_PORT);
                i += 2;
            }
            "--no-ui" => {
                cfg.ui = false;
                i += 1;
            }
            "--pin" if i + 1 < args.len() => {
                cfg.pin = args[i + 1].clone();
                i += 2;
            }
            "--no-overlay" => {
                cfg.overlay = false;
                i += 1;
            }
            other => {
                rest.push(other.to_string());
                i += 1;
            }
        }
    }
    (cfg, rest)
}

fn pick_peer(cfg: &Config, rest: &[String]) -> Option<Peer> {
    if let Some(pos) = rest.iter().position(|a| a == "--to") {
        if let Some(addr_s) = rest.get(pos + 1) {
            if let Ok(addr) = addr_s.parse::<SocketAddr>() {
                return Some(Peer {
                    name: addr_s.clone(),
                    addr,
                });
            }
        }
    }
    let peers = discover(cfg, Duration::from_millis(1500));
    if peers.is_empty() {
        eprintln!("مش لاقي أجهزة. شغل طيّارة ورق على الجهاز التاني وخليكم على نفس الشبكة.");
        return None;
    }
    if peers.len() > 1 {
        println!("لقيت أكتر من جهاز، هبعت لأول واحد:");
        for p in &peers {
            println!("  {} ({})", p.name, p.addr);
        }
    }
    peers.into_iter().next()
}

fn main() {
    let (cfg, rest) = parse_args();
    let state = new_state();
    let cmd = rest.first().map(|s| s.as_str()).unwrap_or("");

    match cmd {
        "help" | "--help" | "-h" => print_help(),
        "peers" => {
            let peers = discover(&cfg, Duration::from_millis(1800));
            if peers.is_empty() {
                println!("مش لاقي أجهزة على الشبكة.");
            }
            for p in peers {
                println!("{} ({})", p.name, p.addr);
            }
        }
        "send" => {
            let Some(file) = rest.get(1) else {
                eprintln!("اكتب اسم الملف: tayara-waraqa send <ملف>");
                std::process::exit(2);
            };
            let Some(peer) = pick_peer(&cfg, &rest) else {
                std::process::exit(1);
            };
            println!("الطيارة طارت ناحية {}…", peer.name);
            match send_file(&cfg, &state, &peer, Path::new(file)) {
                Ok(()) => println!("وصل عند {}.", peer.name),
                Err(e) => {
                    eprintln!("ما وصلش: {e}");
                    std::process::exit(1);
                }
            }
        }
        "fly" => {
            println!("بص على سطح المكتب…");
            overlay::fly(1, "تقرير.pdf");
            thread::sleep(Duration::from_millis(3200));
        }
        "text" => {
            let Some(text) = rest.get(1) else {
                eprintln!("اكتب الرسالة: tayara-waraqa text \"...\"");
                std::process::exit(2);
            };
            let Some(peer) = pick_peer(&cfg, &rest) else {
                std::process::exit(1);
            };
            match send_text(&cfg, &state, &peer, text) {
                Ok(()) => println!("الرسالة وصلت عند {}.", peer.name),
                Err(e) => {
                    eprintln!("ما وصلتش: {e}");
                    std::process::exit(1);
                }
            }
        }
        "" => {
            println!("طيّارة ورق — {} ", cfg.name);
            let cfg_disc = cfg.clone();
            thread::spawn(move || {
                if let Err(e) = discovery_responder(cfg_disc) {
                    eprintln!("اكتشاف الأجهزة وقف: {e}");
                }
            });
            let cfg_recv = cfg.clone();
            let state_recv = state.clone();
            thread::spawn(move || {
                if let Err(e) = receive_loop(cfg_recv, state_recv) {
                    eprintln!("الاستقبال وقف: {e}");
                    std::process::exit(1);
                }
            });
            if cfg.ui {
                if let Err(e) = ui_loop(cfg, state) {
                    eprintln!("الواجهة وقفت: {e}");
                    std::process::exit(1);
                }
            } else {
                loop {
                    thread::sleep(Duration::from_secs(3600));
                }
            }
        }
        other => {
            eprintln!("أمر مش معروف: {other}\n");
            print_help();
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_known_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF43926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn sanitize_strips_paths_and_bad_chars() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("C:\\Users\\x\\a<b>.pdf"), "a_b_.pdf");
        assert_eq!(sanitize_filename("تقرير.pdf"), "تقرير.pdf");
        assert_eq!(sanitize_filename("..."), "file");
    }

    #[test]
    fn percent_roundtrip_arabic() {
        let s = "تقرير المحل.pdf";
        assert_eq!(percent_decode(&percent_encode(s)), s);
    }
}
