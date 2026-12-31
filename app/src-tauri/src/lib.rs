//! Flit — تطبيق أصلي للموبايل والكمبيوتر (Tauri + Rust).
//! نفس بروتوكول النسخة الطرفية: اكتشاف UDP ونقل TCP مع CRC32،
//! فالتطبيق يقدر يبعت ويستقبل مع أي نسخة تانية على نفس الشبكة.

mod overlay;

use serde::Serialize;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{Manager, State};

const TCP_PORT: u16 = 47821;
const DISCOVERY_PORT: u16 = 47822;
const CHUNK: usize = 64 * 1024;
/// أكبر ملف يُقبل أصلًا، حتى لو وافق المستلم — حماية من ملء القرص.
const MAX_FILE_SIZE: u64 = 20 * 1024 * 1024 * 1024;
/// مهلة موافقة المستلم قبل رفض الطيارة تلقائيًا.
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Serialize)]
struct Peer {
    name: String,
    addr: String,
}

#[derive(Clone, Serialize)]
struct Event {
    id: u64,
    kind: String,
    name: String,
    size: u64,
    peer: String,
    path: String,
}

#[derive(Clone, Serialize)]
struct PendingView {
    id: u64,
    name: String,
    size: u64,
    peer: String,
}

#[derive(Clone, Serialize)]
struct StateView {
    status: String,
    progress: f64,
    events: Vec<Event>,
    pending: Option<PendingView>,
}

struct Pending {
    id: u64,
    name: String,
    size: u64,
    peer: String,
    decision: Option<bool>,
}

#[derive(Clone, Serialize)]
struct FileItem {
    name: String,
    size: u64,
}

struct Shared {
    events: Vec<Event>,
    next_id: u64,
    progress: f64,
    status: String,
    selected_peer: Option<(String, SocketAddr)>,
    pending: Option<Pending>,
}

struct AppState {
    shared: Arc<Mutex<Shared>>,
    name: String,
    dir: PathBuf,
}

fn push_event(shared: &Arc<Mutex<Shared>>, kind: &str, name: &str, size: u64, peer: &str, path: &str) {
    let mut s = shared.lock().unwrap();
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

fn set_progress(shared: &Arc<Mutex<Shared>>, p: f64, status: &str) {
    let mut s = shared.lock().unwrap();
    s.progress = p;
    if !status.is_empty() {
        s.status = status.into();
    }
}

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

fn sanitize_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("file").trim().trim_matches('.');
    let cleaned: String = base
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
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
    candidate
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
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| {
            if cfg!(target_os = "android") {
                "موبايلي".into()
            } else {
                "جهازي".into()
            }
        })
}

/* ---------- discovery ---------- */

fn discovery_responder(name: String) {
    let Ok(socket) = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)) else {
        return;
    };
    let mut buf = [0u8; 512];
    loop {
        let Ok((n, from)) = socket.recv_from(&mut buf) else {
            continue;
        };
        let msg = String::from_utf8_lossy(&buf[..n]).into_owned();
        let parts: Vec<&str> = msg.split_whitespace().collect();
        if parts.len() >= 2 && parts[0] == "FLIT1" && parts[1] == "DISCOVER" {
            let reply = format!("FLIT1 HERE {} {}", percent_encode(&name), TCP_PORT);
            let _ = socket.send_to(reply.as_bytes(), from);
        }
    }
}

fn discover(my_name: &str, wait: Duration) -> Vec<Peer> {
    let mut peers = Vec::new();
    let Ok(socket) = UdpSocket::bind(("0.0.0.0", 0)) else {
        return peers;
    };
    let _ = socket.set_broadcast(true);
    let _ = socket.set_read_timeout(Some(Duration::from_millis(200)));
    let msg = format!("FLIT1 DISCOVER {} {}", percent_encode(my_name), TCP_PORT);
    let _ = socket.send_to(msg.as_bytes(), ("255.255.255.255", DISCOVERY_PORT));
    let _ = socket.send_to(msg.as_bytes(), ("127.0.0.1", DISCOVERY_PORT));
    // أندرويد يحجب البث العام غالبًا، فنبحث أيضًا بمراسلة كل عنوان
    // في الشبكة المحلية مباشرة (unicast) حتى يظهر الجهاز على الهاتف.
    if let Ok(probe) = UdpSocket::bind(("0.0.0.0", 0)) {
        if probe.connect(("8.8.8.8", 80)).is_ok() {
            if let Ok(local) = probe.local_addr() {
                if let std::net::IpAddr::V4(ip) = local.ip() {
                    let o = ip.octets();
                    if o[0] == 192 || o[0] == 10 || (o[0] == 172 && (16..32).contains(&o[1])) {
                        for host in 1..=254u8 {
                            if host == o[3] {
                                continue;
                            }
                            let target = std::net::SocketAddrV4::new(
                                std::net::Ipv4Addr::new(o[0], o[1], o[2], host),
                                DISCOVERY_PORT,
                            );
                            let _ = socket.send_to(msg.as_bytes(), target);
                        }
                    }
                }
            }
        }
    }
    let start = Instant::now();
    let mut seen: HashSet<SocketAddr> = HashSet::new();
    let mut buf = [0u8; 512];
    while start.elapsed() < wait {
        if let Ok((n, from)) = socket.recv_from(&mut buf) {
            let text = String::from_utf8_lossy(&buf[..n]).into_owned();
            let parts: Vec<&str> = text.split_whitespace().collect();
            if parts.len() >= 4 && parts[0] == "FLIT1" && parts[1] == "HERE" {
                if let Ok(port) = parts[3].parse::<u16>() {
                    let name = percent_decode(parts[2]);
                    if name == my_name && port == TCP_PORT {
                        continue;
                    }
                    let addr = SocketAddr::new(from.ip(), port);
                    if seen.insert(addr) {
                        peers.push(Peer {
                            name,
                            addr: addr.to_string(),
                        });
                    }
                }
            }
        }
    }
    peers.sort_by(|a, b| a.name.cmp(&b.name));
    peers
}

/* ---------- transfer ---------- */

fn receive_loop(dir: PathBuf, shared: Arc<Mutex<Shared>>) {
    let _ = fs::create_dir_all(&dir);
    let Ok(listener) = TcpListener::bind(("0.0.0.0", TCP_PORT)) else {
        set_progress(&shared, -1.0, "مش قادر أستقبل، المنفذ مشغول");
        return;
    };
    for stream in listener.incoming() {
        if let Ok(s) = stream {
            let dir2 = dir.clone();
            let shared2 = shared.clone();
            std::thread::spawn(move || {
                if let Err(e) = handle_receive(s, &dir2, &shared2) {
                    push_event(&shared2, "error", "", 0, "", &e.to_string());
                }
            });
        }
    }
}

fn handle_receive(stream: TcpStream, dir: &Path, shared: &Arc<Mutex<Shared>>) -> io::Result<()> {
    let mut reader = BufReader::with_capacity(CHUNK, stream.try_clone()?);
    let mut writer = stream;
    let mut header = String::new();
    reader.read_line(&mut header)?;
    let parts: Vec<&str> = header.split_whitespace().collect();
    if parts.len() < 5 || parts[0] != "FLIT1" || parts[1] != "FILE" {
        let _ = writer.write_all(b"ERR bad-header\n");
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad header"));
    }
    let size: u64 = parts[2].parse().unwrap_or(0);
    let expected_crc: u32 = u32::from_str_radix(parts[3], 16).unwrap_or(0);
    let filename = sanitize_filename(&percent_decode(parts[4]));
    let sender = if parts.len() >= 6 {
        percent_decode(parts[5])
    } else {
        "جهاز".into()
    };
    if size > MAX_FILE_SIZE {
        let _ = writer.write_all(b"ERR too-large\n");
        return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large"));
    }
    // لا استلام من غير موافقة صاحب الجهاز: أي جهاز على الشبكة يقدر يبعت،
    // فالقرار لازم يبقى للمستلم، ولو ما ردش في المهلة الطيارة بترجع.
    let pending_id = {
        let mut s = shared.lock().unwrap();
        if s.pending.is_some() {
            drop(s);
            let _ = writer.write_all(b"ERR busy\n");
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "busy"));
        }
        s.next_id += 1;
        let id = s.next_id;
        s.pending = Some(Pending {
            id,
            name: filename.clone(),
            size,
            peer: sender.clone(),
            decision: None,
        });
        s.status = format!("{sender} عاوز يبعت {filename} — توافق؟");
        id
    };
    let deadline = Instant::now() + ACCEPT_TIMEOUT;
    let accepted = loop {
        {
            let s = shared.lock().unwrap();
            match &s.pending {
                Some(p) if p.id == pending_id => {
                    if let Some(decision) = p.decision {
                        break decision;
                    }
                }
                _ => break false,
            }
        }
        if Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    {
        let mut s = shared.lock().unwrap();
        if matches!(&s.pending, Some(p) if p.id == pending_id) {
            s.pending = None;
        }
    }
    if !accepted {
        let _ = writer.write_all(b"ERR declined\n");
        set_progress(shared, -1.0, &format!("رفضت استلام {filename} من {sender}"));
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "receiver declined",
        ));
    }
    fs::create_dir_all(dir)?;
    let final_path = unique_path(dir, &filename);
    let tmp_path = dir.join(format!(".flit-{}-{}-{}.part", now_secs(), pending_id, filename));
    writer.write_all(b"READY\n")?;
    writer.flush()?;
    set_progress(shared, 0.0, &format!("طيارة جاية من {sender} شايلة {filename}"));
    overlay::fly(-1, &filename);
    let mut file = File::create(&tmp_path)?;
    let mut remaining = size;
    let mut crc: u32 = 0;
    let mut buf = vec![0u8; CHUNK];
    while remaining > 0 {
        let want = remaining.min(CHUNK as u64) as usize;
        let n = reader.read(&mut buf[..want])?;
        if n == 0 {
            let _ = fs::remove_file(&tmp_path);
            set_progress(shared, -1.0, "الطيارة وقعت في الطريق");
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed early"));
        }
        file.write_all(&buf[..n])?;
        crc = crc32_update(crc, &buf[..n]);
        remaining -= n as u64;
        if size > 0 {
            set_progress(shared, 1.0 - remaining as f64 / size as f64, "");
        }
    }
    file.flush()?;
    drop(file);
    if expected_crc != 0 && expected_crc != crc {
        let _ = fs::remove_file(&tmp_path);
        let _ = writer.write_all(b"ERR crc\n");
        set_progress(shared, -1.0, "الملف وصل تالف، اترمى");
        return Err(io::Error::new(io::ErrorKind::InvalidData, "crc mismatch"));
    }
    fs::rename(&tmp_path, &final_path)?;
    writer.write_all(format!("DONE {crc:08x}\n").as_bytes())?;
    writer.flush()?;
    set_progress(shared, 1.0, &format!("وصل {filename} من {sender}"));
    push_event(shared, "received", &filename, size, &sender, &final_path.to_string_lossy());
    Ok(())
}

fn send_stream<R: Read>(
    peer: SocketAddr,
    filename: &str,
    size: u64,
    sender_name: &str,
    reader: &mut R,
    shared: &Arc<Mutex<Shared>>,
) -> io::Result<()> {
    let stream = TcpStream::connect_timeout(&peer, Duration::from_secs(5))?;
    stream.set_nodelay(true).ok();
    // المستلم عنده مهلة للموافقة، فاستنى رده بدل ما نعلّق للأبد.
    stream
        .set_read_timeout(Some(ACCEPT_TIMEOUT + Duration::from_secs(10)))
        .ok();
    let mut writer = stream.try_clone()?;
    let mut reader_sock = BufReader::new(stream);
    let header = format!(
        "FLIT1 FILE {} 00000000 {} {}\n",
        size,
        percent_encode(filename),
        percent_encode(sender_name)
    );
    writer.write_all(header.as_bytes())?;
    writer.flush()?;
    let mut line = String::new();
    reader_sock.read_line(&mut line)?;
    if !line.starts_with("READY") {
        let msg = if line.contains("declined") {
            "الجهاز التاني رفض الاستلام"
        } else if line.contains("too-large") {
            "الملف أكبر من الحد المسموح"
        } else if line.contains("busy") {
            "الجهاز التاني مشغول باستلام ملف تاني"
        } else {
            "peer refused"
        };
        return Err(io::Error::new(io::ErrorKind::ConnectionRefused, msg));
    }
    // بعد الموافقة النقل نفسه ممكن يطول حسب الحجم، فشيل مهلة القراءة.
    reader_sock.get_ref().set_read_timeout(None).ok();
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
            set_progress(shared, sent as f64 / size as f64, "");
        }
    }
    writer.flush()?;
    let mut done = String::new();
    reader_sock.read_line(&mut done)?;
    if !done.starts_with("DONE") {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not confirmed"));
    }
    let remote_crc = done
        .split_whitespace()
        .nth(1)
        .and_then(|s| u32::from_str_radix(s, 16).ok())
        .unwrap_or(0);
    if remote_crc != 0 && remote_crc != crc {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "crc mismatch"));
    }
    Ok(())
}

/* ---------- commands ---------- */

#[tauri::command]
fn get_state(state: State<'_, AppState>) -> StateView {
    let s = state.shared.lock().unwrap();
    StateView {
        status: s.status.clone(),
        progress: s.progress,
        events: s.events.clone(),
        pending: s.pending.as_ref().map(|p| PendingView {
            id: p.id,
            name: p.name.clone(),
            size: p.size,
            peer: p.peer.clone(),
        }),
    }
}

#[tauri::command]
fn respond_incoming(state: State<'_, AppState>, id: u64, accept: bool) {
    let mut s = state.shared.lock().unwrap();
    if let Some(p) = &mut s.pending {
        if p.id == id && p.decision.is_none() {
            p.decision = Some(accept);
        }
    }
}

#[tauri::command]
async fn list_peers(state: State<'_, AppState>) -> Result<Vec<Peer>, String> {
    let name = state.name.clone();
    let peers = tauri::async_runtime::spawn_blocking(move || {
        discover(&name, Duration::from_millis(1200))
    })
    .await
    .map_err(|e| e.to_string())?;
    if let Some(first) = peers.first() {
        if let Ok(addr) = first.addr.parse::<SocketAddr>() {
            state.shared.lock().unwrap().selected_peer = Some((first.name.clone(), addr));
        }
    }
    Ok(peers)
}

#[tauri::command]
async fn send_bytes(
    state: State<'_, AppState>,
    addr: String,
    peer: String,
    name: String,
    data: Vec<u8>,
) -> Result<(), String> {
    let addr: SocketAddr = addr.parse().map_err(|_| "عنوان جهاز غلط".to_string())?;
    let filename = sanitize_filename(&name);
    let shared = state.shared.clone();
    let my_name = state.name.clone();
    {
        let mut s = shared.lock().unwrap();
        s.selected_peer = Some((peer.clone(), addr));
    }
    set_progress(&shared, 0.0, &format!("الطيارة طارت بـ{filename} ناحية {peer}"));
    overlay::fly(1, &filename);
    let size = data.len() as u64;
    let fname = filename.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut cursor = Cursor::new(data);
        send_stream(addr, &fname, size, &my_name, &mut cursor, &shared)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    set_progress(&state.shared, 1.0, &format!("وصل {filename} عند {peer}"));
    push_event(&state.shared, "sent", &filename, size, &peer, "");
    Ok(())
}

#[tauri::command]
async fn send_file_path(state: State<'_, AppState>, path: String) -> Result<(), String> {
    let (peer_name, addr) = {
        let s = state.shared.lock().unwrap();
        s.selected_peer
            .clone()
            .ok_or_else(|| "مش لاقي جهاز أبعتله".to_string())?
    };
    let path_buf = PathBuf::from(&path);
    let filename = path_buf
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let shared = state.shared.clone();
    let my_name = state.name.clone();
    set_progress(&shared, 0.0, &format!("الطيارة طارت بـ{filename} ناحية {peer_name}"));
    overlay::fly(1, &filename);
    let fname = filename.clone();
    let size = tauri::async_runtime::spawn_blocking(move || -> io::Result<u64> {
        let meta = fs::metadata(&path_buf)?;
        let mut file = File::open(&path_buf)?;
        send_stream(addr, &fname, meta.len(), &my_name, &mut file, &shared)?;
        Ok(meta.len())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    set_progress(&state.shared, 1.0, &format!("وصل {filename} عند {peer_name}"));
    push_event(&state.shared, "sent", &filename, size, &peer_name, "");
    Ok(())
}

#[tauri::command]
async fn send_text_cmd(
    state: State<'_, AppState>,
    addr: String,
    peer: String,
    text: String,
) -> Result<(), String> {
    let name = format!("رسالة-{}.txt", now_secs());
    send_bytes(state, addr, peer, name, text.into_bytes()).await
}

#[tauri::command]
fn save_bytes(state: State<'_, AppState>, name: String, data: Vec<u8>) -> Result<(), String> {
    let filename = sanitize_filename(&name);
    fs::create_dir_all(&state.dir).map_err(|e| e.to_string())?;
    let path = unique_path(&state.dir, &filename);
    fs::write(&path, &data).map_err(|e| e.to_string())?;
    set_progress(&state.shared, 1.0, &format!("وصل {filename}"));
    push_event(
        &state.shared,
        "received",
        &filename,
        data.len() as u64,
        "الجهاز ده",
        &path.to_string_lossy(),
    );
    Ok(())
}

#[tauri::command]
fn save_text(state: State<'_, AppState>, text: String) -> Result<(), String> {
    let name = format!("رسالة-{}.txt", now_secs());
    save_bytes(state, name, text.into_bytes())
}

#[tauri::command]
fn list_files(state: State<'_, AppState>) -> Vec<FileItem> {
    let mut files: Vec<(String, u64, u64)> = Vec::new();
    if let Ok(entries) = fs::read_dir(&state.dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if !meta.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(".flit-") {
                    continue;
                }
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                files.push((name, meta.len(), modified));
            }
        }
    }
    files.sort_by(|a, b| b.2.cmp(&a.2));
    files
        .into_iter()
        .take(50)
        .map(|(name, size, _)| FileItem { name, size })
        .collect()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let shared = Arc::new(Mutex::new(Shared {
        events: Vec::new(),
        next_id: 0,
        progress: -1.0,
        status: "جاهز للإقلاع".into(),
        selected_peer: None,
        pending: None,
    }));
    let name = device_name();
    tauri::Builder::default()
        .setup(move |app| {
            // على أندرويد نحفظ في فولدر التنزيلات العام حتى تظهر
            // الملفات في مدير الملفات، لا في مكان خاص بالتطبيق.
            let public_downloads = PathBuf::from("/storage/emulated/0/Download/Flit");
            let dir = if cfg!(target_os = "android")
                && fs::create_dir_all(&public_downloads).is_ok()
                && fs::write(public_downloads.join(".flit-probe"), b"ok").is_ok()
            {
                let _ = fs::remove_file(public_downloads.join(".flit-probe"));
                public_downloads
            } else {
                app.path()
                    .download_dir()
                    .map(|d| d.join("Flit"))
                    .unwrap_or_else(|_| {
                        app.path()
                            .app_data_dir()
                            .map(|d| d.join("Flit"))
                            .unwrap_or_else(|_| PathBuf::from("Flit"))
                    })
            };
            let _ = fs::create_dir_all(&dir);
            app.manage(AppState {
                shared: shared.clone(),
                name: name.clone(),
                dir: dir.clone(),
            });
            let disc_name = name.clone();
            std::thread::spawn(move || discovery_responder(disc_name));
            let shared2 = shared.clone();
            std::thread::spawn(move || receive_loop(dir, shared2));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            respond_incoming,
            list_peers,
            send_bytes,
            send_file_path,
            send_text_cmd,
            save_bytes,
            save_text,
            list_files
        ])
        .run(tauri::generate_context!())
        .expect("error while running Flit");
}
