//! HTTPS portal for other computers on the network. Runs only while the app runs.

use crate::{
    accounts::{Accounts, Login, Role},
    browse::{self, BrowseErr, Rng, Target},
    emu,
    mirror::{now_secs, Shared},
};
use axum::{
    extract::{ConnectInfo, Form, Path as UrlPath, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
    Router,
};
use axum_server::{tls_rustls::RustlsConfig, Handle};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::Duration,
};

static LOGIN: &str = include_str!("../assets/login.html");
static HOME: &str = include_str!("../assets/home.html");
static BROWSE: &str = include_str!("../assets/browse.html");
static EMULATOR: &str = include_str!("../assets/emulator.html");
static PLAYER: &str = include_str!("../assets/player.html");
static SETUP: &str = include_str!("../assets/setup.html");
static CSS: &str = include_str!("../assets/portal.css");
static FONT: &[u8] = include_bytes!("../assets/font.ttf");

/// Port of the HTTPS portal.
pub const PORT: u16 = 8443;
/// Port of the plain-HTTP "set up this device" page (certificate download only).
pub const SETUP_PORT: u16 = 8080;
const SESSION_SECS: u64 = 12 * 3600;
const COOKIE: &str = "slnas_session";

pub struct Web {
    handle: Handle,
    setup: Handle,
    thread: Option<JoinHandle<()>>,
    pub url: String,
}

impl Web {
    pub fn stop(mut self) {
        self.handle.graceful_shutdown(Some(Duration::from_secs(2)));
        self.setup.graceful_shutdown(Some(Duration::from_secs(2)));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Best-effort LAN address. A UDP "connect" only selects a route; no packet is sent.
pub fn local_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("10.255.255.255:1").ok()?;
    let ip = s.local_addr().ok()?.ip();
    if ip.is_unspecified() { None } else { Some(ip) }
}

/// Only this computer and private home/office networks may connect; everything else is refused.
/// The portal must never face the internet (do not forward its port on the router).
pub fn is_local_network(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v) => v.is_loopback() || v.is_private() || v.is_link_local(),
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return is_local_network(IpAddr::V4(v4));
            }
            let first = v.segments()[0];
            v.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

async fn local_only(ConnectInfo(peer): ConnectInfo<SocketAddr>, req: Request, next: Next) -> Response {
    if is_local_network(peer.ip()) {
        let mut r = next.run(req).await;
        let h = r.headers_mut();
        h.entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
        h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
        r
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

#[derive(Clone)]
struct Portal {
    sh: Arc<Shared>,
    /// Folder holding the bundled EmulatorJS files (absent in plain development builds).
    ejs: Option<std::path::PathBuf>,
    /// Bundled ffmpeg, when present (converts videos browsers cannot play).
    ffmpeg: Option<PathBuf>,
    /// Slots for running conversions.
    convert: Arc<tokio::sync::Semaphore>,
    /// Current drives; replaced in tests.
    drives: Arc<dyn Fn() -> Vec<crate::drives::Drive> + Send + Sync>,
    /// session token -> (account name, expiry)
    sessions: Arc<Mutex<HashMap<String, (String, u64)>>>,
}

fn new_token() -> String {
    let mut b = [0u8; 32];
    let _ = SystemRandom::new().fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn cookie_token(h: &HeaderMap) -> Option<String> {
    let raw = h.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').filter_map(|p| p.trim().split_once('=')).find(|(k, _)| *k == COOKIE).map(|(_, v)| v.to_string())
}

fn set_cookie(value: &str, max_age: u64) -> (header::HeaderName, String) {
    (header::SET_COOKIE, format!("{COOKIE}={value}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age={max_age}"))
}

impl Portal {
    /// The signed-in account, using its current state: disabling or deleting an account ends its session.
    fn user(&self, h: &HeaderMap) -> Option<(String, Role)> {
        let tok = cookie_token(h)?;
        let name = {
            let mut s = self.sessions.lock().unwrap();
            match s.get(&tok) {
                Some((n, exp)) if *exp > now_secs() => n.clone(),
                Some(_) => {
                    s.remove(&tok);
                    return None;
                }
                None => return None,
            }
        };
        let a = self.sh.accounts.lock().unwrap().lookup(&name)?;
        if a.disabled { None } else { Some((a.name, a.role)) }
    }
}

fn page(html: String) -> Response {
    Html(html).into_response()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

fn folders_html(p: &Portal) -> String {
    let shares = p.sh.cfg.lock().unwrap().shares.clone();
    if shares.is_empty() {
        return "<p>Nothing is shared yet. The person who runs the server chooses which folders appear here.</p>".into();
    }
    let drives = (p.drives)();
    let mut out = String::from("<div class=\"grid\">");
    for s in shares {
        let up = crate::drives::resolve(&drives, &s.uuid, &s.rel).is_ok();
        let (open, close, state) = if up {
            (format!("<a class=\"folder\" href=\"/f/{}/\">", s.id), "</a>", String::new())
        } else {
            ("<div class=\"folder\">".to_string(), "</div>", "<span class=\"off\">Not connected</span>".to_string())
        };
        out.push_str(&format!(
            "{open}<div class=\"fname\">{}</div><div class=\"meta\"><span class=\"badge\">{}</span>{state}</div>{close}",
            esc(&s.name),
            s.kind.name(),
        ));
    }
    out.push_str("</div>");
    out
}

async fn root(State(p): State<Portal>, headers: HeaderMap) -> Response {
    match p.user(&headers) {
        Some((name, role)) => page(HOME.replace("{{NAME}}", &name).replace("{{ROLE}}", role.name()).replace("{{FOLDERS}}", &folders_html(&p))),
        None => Redirect::to("/login").into_response(),
    }
}

#[derive(Deserialize)]
struct LoginQuery {
    e: Option<String>,
}

async fn login_page(State(p): State<Portal>, headers: HeaderMap, Query(q): Query<LoginQuery>) -> Response {
    if p.user(&headers).is_some() {
        return Redirect::to("/").into_response();
    }
    let msg = match q.e.as_deref() {
        Some("bad") => "Wrong name or password.",
        Some("off") => "This account is disabled. Ask the person who runs the server to enable it.",
        Some("lock") => "Too many wrong passwords. This account is now disabled. Ask the person who runs the server to enable it.",
        _ => "",
    };
    let err = if msg.is_empty() { String::new() } else { format!("<div class=\"err\">{msg}</div>") };
    page(LOGIN.replace("{{ERR}}", &err))
}

#[derive(Deserialize)]
struct LoginForm {
    name: String,
    password: String,
}

async fn login_post(State(p): State<Portal>, ConnectInfo(peer): ConnectInfo<SocketAddr>, Form(f): Form<LoginForm>) -> Response {
    let sh = p.sh.clone();
    let (name, password) = (f.name.trim().to_string(), f.password);
    let n2 = name.clone();
    let result = tokio::task::spawn_blocking(move || {
        let acc = sh.accounts.lock().unwrap().lookup(&n2);
        match acc {
            None => Login::Unknown,
            Some(a) if a.disabled => Login::Disabled,
            Some(a) => {
                let good = Accounts::matches(&a, &password);
                sh.accounts.lock().unwrap().record(&n2, good)
            }
        }
    })
    .await
    .unwrap_or(Login::Unknown);

    let (code, reason) = match result {
        Login::Ok(_) => {
            let tok = new_token();
            {
                let mut s = p.sessions.lock().unwrap();
                let now = now_secs();
                s.retain(|_, (_, exp)| *exp > now);
                s.insert(tok.clone(), (name, now + SESSION_SECS));
            }
            return ([set_cookie(&tok, SESSION_SECS)], Redirect::to("/")).into_response();
        }
        Login::BadPassword { disabled_now: false } => ("bad", "wrong password"),
        Login::BadPassword { disabled_now: true } => ("lock", "wrong password; account disabled after 5 wrong passwords"),
        Login::Disabled => ("off", "account is disabled"),
        Login::Unknown => ("bad", "no such account"),
    };
    p.sh.fails.lock().unwrap().push(now_secs(), &name, &peer.ip().to_string(), reason);
    Redirect::to(&format!("/login?e={code}")).into_response()
}

fn msg_page(status: StatusCode, text: &str) -> Response {
    let html = format!("<!DOCTYPE html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>SLNAS</title><link rel=\"stylesheet\" href=\"/assets/portal.css\"></head><body><div class=\"center\"><main class=\"card\"><h1>SLNAS</h1><p>{}</p><a href=\"/\">Back to your folders</a></main></div></body></html>", esc(text));
    (status, Html(html)).into_response()
}

#[derive(Deserialize)]
struct DlQuery {
    dl: Option<String>,
}

async fn browse_root(State(p): State<Portal>, headers: HeaderMap, UrlPath(id): UrlPath<u32>, Query(q): Query<DlQuery>) -> Response {
    browse_inner(p, headers, id, String::new(), q).await
}

async fn browse_path(State(p): State<Portal>, headers: HeaderMap, UrlPath((id, rest)): UrlPath<(u32, String)>, Query(q): Query<DlQuery>) -> Response {
    browse_inner(p, headers, id, rest, q).await
}

async fn browse_redirect(UrlPath(id): UrlPath<u32>) -> Response {
    Redirect::to(&format!("/f/{id}/")).into_response()
}

#[derive(Deserialize)]
struct PlayQuery {
    convert: Option<String>,
}

#[derive(Deserialize)]
struct SeekQuery {
    ss: Option<u32>,
}

async fn player_path(State(p): State<Portal>, headers: HeaderMap, UrlPath((id, rest)): UrlPath<(u32, String)>, Query(q): Query<PlayQuery>) -> Response {
    let Some((user, role)) = p.user(&headers) else { return Redirect::to("/login").into_response() };
    let Some(share) = p.sh.cfg.lock().unwrap().shares.iter().find(|s| s.id == id).cloned() else {
        return msg_page(StatusCode::NOT_FOUND, "That folder is not shared.");
    };
    if !browse::has_player(share.kind) {
        return msg_page(StatusCode::NOT_FOUND, "This folder type has no player.");
    }
    let Ok(segs) = browse::segments(&rest) else { return msg_page(StatusCode::NOT_FOUND, "Not found.") };
    let Some(name) = segs.last().cloned() else { return msg_page(StatusCode::NOT_FOUND, "Not found.") };
    let Some(media) = browse::media_of(&name) else {
        // not a video or audio file: show it the normal way
        let enc: Vec<String> = segs.iter().map(|s| browse::pct(s)).collect();
        return Redirect::to(&format!("/f/{id}/{}", enc.join("/"))).into_response();
    };
    let (sh, parent_segs, lister) = (share.clone(), segs[..segs.len() - 1].to_vec(), p.drives.clone());
    let segs2 = segs.clone();
    let found = tokio::task::spawn_blocking(move || {
        let drives = lister();
        let file = match browse::locate(&drives, &sh, &segs2)? {
            Target::File(f, _) => f,
            Target::Dir(_) => return Err(BrowseErr::NotFound),
        };
        let root = crate::drives::resolve(&drives, &sh.uuid, &sh.rel).map_err(|_| BrowseErr::NotConnected)?;
        let Target::Dir(dir) = browse::locate(&drives, &sh, &parent_segs)? else { return Err(BrowseErr::NotFound) };
        Ok((browse::list(&dir, &root).into_iter().filter(|e| !e.is_dir && browse::media_of(&e.name).is_some()).map(|e| e.name).collect::<Vec<_>>(), file))
    })
    .await;
    let (siblings, file) = match found {
        Ok(Ok(v)) => v,
        Ok(Err(BrowseErr::NotConnected)) => return msg_page(StatusCode::SERVICE_UNAVAILABLE, "This folder is not connected right now. Its drive may be unplugged."),
        _ => return msg_page(StatusCode::NOT_FOUND, "Not found."),
    };
    // Videos a browser cannot play (or that the person asks to convert) go through ffmpeg.
    let mut convert: Option<(String, Option<u64>)> = None;
    if media == browse::Media::Video {
        if let Some(ff) = &p.ffmpeg {
            let pr = crate::transcode::probe(ff, &file).await;
            let forced = q.convert.is_some();
            if forced || pr.as_ref().is_some_and(|x| x.needs_conversion()) {
                let enc: Vec<String> = segs.iter().map(|s| browse::pct(s)).collect();
                convert = Some((format!("/t/{id}/{}", enc.join("/")), pr.and_then(|x| x.duration)));
            }
        }
    }
    let offer = media == browse::Media::Video && p.ffmpeg.is_some() && convert.is_none();
    page(player_html(&share, &segs, &siblings, media, &user, role, convert, offer))
}

/// Converted playback: stream from /t/<id>/<path>?ss=<seconds>.
async fn convert_path(State(p): State<Portal>, headers: HeaderMap, UrlPath((id, rest)): UrlPath<(u32, String)>, Query(q): Query<SeekQuery>) -> Response {
    let Some(_) = p.user(&headers) else { return werr(StatusCode::UNAUTHORIZED, "Please sign in again.") };
    let Some(ff) = p.ffmpeg.clone() else { return werr(StatusCode::NOT_FOUND, "Video conversion is not available in this build.") };
    let Some(share) = p.sh.cfg.lock().unwrap().shares.iter().find(|s| s.id == id).cloned() else { return werr(StatusCode::NOT_FOUND, "That folder is not shared.") };
    let who = p.user(&headers).map(|u| u.0).unwrap_or_default();
    if !browse::has_player(share.kind) {
        return werr(StatusCode::NOT_FOUND, "Not found.");
    }
    let Ok(segs) = browse::segments(&rest) else { return werr(StatusCode::NOT_FOUND, "Not found.") };
    if segs.last().and_then(|n| browse::media_of(n)) != Some(browse::Media::Video) {
        return werr(StatusCode::NOT_FOUND, "Not found.");
    }
    let lister = p.drives.clone();
    let located = tokio::task::spawn_blocking(move || match browse::locate(&lister(), &share, &segs)? {
        Target::File(f, _) => Ok(f),
        Target::Dir(_) => Err(BrowseErr::NotFound),
    })
    .await;
    let file = match located {
        Ok(Ok(f)) => f,
        Ok(Err(BrowseErr::NotConnected)) => return werr(StatusCode::SERVICE_UNAVAILABLE, "This folder is not connected right now."),
        _ => return werr(StatusCode::NOT_FOUND, "Not found."),
    };
    let share_id = id;
    let file_name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let Ok(slot) = p.convert.clone().try_acquire_owned() else {
        return werr(StatusCode::SERVICE_UNAVAILABLE, "The server is already converting other videos. Try again in a moment.");
    };
    let copy = crate::transcode::probe(&ff, &file).await.is_some_and(|x| x.video_ok());
    match crate::transcode::start(&ff, &file, q.ss.unwrap_or(0).min(86400 * 3), copy, slot) {
        Ok(stream) => {
            use futures_util::StreamExt as _;
            let act = p.sh.begin("Converting video", &who, share_id, &file_name, 0);
            let mut r = Response::new(axum::body::Body::from_stream(stream.map(move |c| {
                if let Ok(b) = &c {
                    act.add(b.len() as u64);
                }
                c
            })));
            r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
            r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            r.headers_mut().insert("content-security-policy", HeaderValue::from_static("sandbox"));
            r
        }
        Err(_) => werr(StatusCode::INTERNAL_SERVER_ERROR, "Could not start the conversion."),
    }
}

#[allow(clippy::too_many_arguments)]
fn player_html(share: &crate::config::Share, segs: &[String], siblings: &[String], media: browse::Media, user: &str, role: Role, convert: Option<(String, Option<u64>)>, offer: bool) -> String {
    let parent: Vec<String> = segs[..segs.len() - 1].iter().map(|s| browse::pct(s)).collect();
    let dir_path = if parent.is_empty() { String::new() } else { format!("{}/", parent.join("/")) };
    let file_url = |name: &str| format!("/f/{}/{dir_path}{}", share.id, browse::pct(name));
    let play_url = |name: &str| format!("/p/{}/{dir_path}{}", share.id, browse::pct(name));
    let name = segs.last().cloned().unwrap_or_default();
    let idx = siblings.iter().position(|n| *n == name);
    let prev = idx.and_then(|i| i.checked_sub(1)).and_then(|i| siblings.get(i));
    let next = idx.and_then(|i| siblings.get(i + 1));

    let mut crumbs = format!("<a href=\"/\">Folders</a> / <a href=\"/f/{}/\">{}</a>", share.id, esc(&share.name));
    let mut href = format!("/f/{}/", share.id);
    for s in &segs[..segs.len() - 1] {
        href.push_str(&browse::pct(s));
        href.push('/');
        crumbs.push_str(&format!(" / <a href=\"{href}\">{}</a>", esc(s)));
    }
    crumbs.push_str(&format!("<span class=\"badge\">{}</span>", share.kind.name()));

    let tag = if media == browse::Media::Video { "video" } else { "audio" };
    let media_html = format!(
        "<{tag} id=\"m\" controls autoplay {} preload=\"metadata\" src=\"{}\" data-next=\"{}\"></{tag}>",
        if tag == "video" { "playsinline" } else { "" },
        convert.as_ref().map(|(u, _)| format!("{u}?ss=0")).unwrap_or_else(|| file_url(&name)),
        next.map(|n| play_url(n)).unwrap_or_default()
    );
    let mut extra = String::new();
    if let Some((u, dur)) = &convert {
        extra.push_str("<div class=\"note\">This video is being converted on the server so your browser can play it. Use the slider below to jump around.</div>");
        extra.push_str(&format!(
            "<div class=\"seek\"><input type=\"range\" id=\"sk\" min=\"0\" max=\"{}\" step=\"1\" value=\"0\"><span id=\"sl\">0:00</span></div><script>window.SLNAS_CONVERT={};</script>",
            dur.unwrap_or(0),
            js_str(u)
        ));
    } else if offer {
        extra.push_str(&format!("<div class=\"note\">No sound, or it will not play? <a href=\"{}?convert=1\">Play a converted version</a>.</div>", play_url(&name)));
    }
    let btn = |label: &str, to: Option<&String>| match to {
        Some(n) => format!("<a class=\"btn\" href=\"{}\">{label}</a>", play_url(n)),
        None => format!("<span class=\"btn off\">{label}</span>"),
    };
    let mut list = String::new();
    for n in siblings {
        let cur = if *n == name { " cur" } else { "" };
        list.push_str(&format!("<div class=\"row{cur}\"><a class=\"nm\" href=\"{}\">{}</a></div>", play_url(n), esc(n)));
    }
    PLAYER
        .replace("{{TITLE}}", &esc(&name))
        .replace("{{NAME}}", &esc(user))
        .replace("{{ROLE}}", role.name())
        .replace("{{CRUMBS}}", &crumbs)
        .replace("{{MEDIA}}", &(media_html + &extra))
        .replace("{{PREV}}", &btn("Previous", prev))
        .replace("{{NEXT}}", &btn("Next", next))
        .replace("{{DOWNLOAD}}", &format!("{}?dl=1", file_url(&name)))
        .replace("{{LIST}}", &list)
}

/// Content type for the bundled emulator files.
fn ejs_mime(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default().as_str() {
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn ejs_static(State(p): State<Portal>, headers: HeaderMap, UrlPath(rest): UrlPath<String>) -> Response {
    if p.user(&headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(base) = p.ejs.clone() else { return StatusCode::NOT_FOUND.into_response() };
    let Ok(segs) = browse::segments(&rest) else { return StatusCode::NOT_FOUND.into_response() };
    if segs.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut path = base.clone();
    for s in &segs {
        path.push(s);
    }
    let ok = match (tokio::fs::canonicalize(&path).await, tokio::fs::canonicalize(&base).await) {
        (Ok(a), Ok(b)) => a.starts_with(&b) && a.is_file(),
        _ => false,
    };
    if !ok {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let name = segs.last().cloned().unwrap_or_default();
            ([(header::CONTENT_TYPE, ejs_mime(&name)), (header::CACHE_CONTROL, "private, max-age=86400")], bytes).into_response()
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A JavaScript string literal that is safe to place inside an HTML script block.
fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()).replace('<', "\\u003c")
}

#[derive(Deserialize)]
struct SysQuery {
    sys: Option<String>,
}

async fn emu_path(State(p): State<Portal>, headers: HeaderMap, UrlPath((id, rest)): UrlPath<(u32, String)>, Query(q): Query<SysQuery>) -> Response {
    let Some((user, role)) = p.user(&headers) else { return Redirect::to("/login").into_response() };
    let Some(share) = p.sh.cfg.lock().unwrap().shares.iter().find(|s| s.id == id).cloned() else {
        return msg_page(StatusCode::NOT_FOUND, "That folder is not shared.");
    };
    if share.kind != crate::config::Kind::Emulation {
        return msg_page(StatusCode::NOT_FOUND, "This folder type has no emulator.");
    }
    if p.ejs.is_none() {
        return msg_page(StatusCode::SERVICE_UNAVAILABLE, "The emulator files are not included in this build of SLNAS.");
    }
    let Ok(segs) = browse::segments(&rest) else { return msg_page(StatusCode::NOT_FOUND, "Not found.") };
    let Some(name) = segs.last().cloned() else { return msg_page(StatusCode::NOT_FOUND, "Not found.") };
    let enc: Vec<String> = segs.iter().map(|s| browse::pct(s)).collect();
    let file_url = format!("/f/{id}/{}", enc.join("/"));
    if !emu::is_rom(&name) {
        return Redirect::to(&file_url).into_response();
    }
    let (sh, lister, segs2) = (share.clone(), p.drives.clone(), segs.clone());
    let found = tokio::task::spawn_blocking(move || {
        let drives = lister();
        match browse::locate(&drives, &sh, &segs2)? {
            Target::File(..) => {}
            Target::Dir(_) => return Err(BrowseErr::NotFound),
        }
        // BIOS files live in a folder named BIOS inside the shared folder
        let root = crate::drives::resolve(&drives, &sh.uuid, &sh.rel).map_err(|_| BrowseErr::NotConnected)?;
        let mut files = vec![];
        if let Ok(rd) = std::fs::read_dir(&root) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.eq_ignore_ascii_case("bios") && e.path().is_dir() {
                    for (f, md) in browse::list(&e.path(), &root).into_iter().map(|x| (x.name, x.is_dir)) {
                        if !md {
                            files.push((n.clone(), f));
                        }
                    }
                }
            }
        }
        Ok(files)
    })
    .await;
    let bios_files = match found {
        Ok(Ok(f)) => f,
        Ok(Err(BrowseErr::NotConnected)) => return msg_page(StatusCode::SERVICE_UNAVAILABLE, "This folder is not connected right now. Its drive may be unplugged."),
        _ => return msg_page(StatusCode::NOT_FOUND, "Not found."),
    };
    let mut hints = vec![share.name.clone()];
    hints.extend(segs[..segs.len() - 1].iter().cloned());
    let chosen = match q.sys.as_deref() {
        Some("choose") => None,
        Some(k) if emu::system_name(k).is_some() => Some(k.to_string()),
        _ => emu::guess(&name, &hints).map(str::to_string),
    };

    let play_base = format!("/e/{id}/{}", enc.join("/"));
    let parent_enc: Vec<String> = enc[..enc.len() - 1].to_vec();
    let back = if parent_enc.is_empty() { format!("/f/{id}/") } else { format!("/f/{id}/{}/", parent_enc.join("/")) };
    let mut crumbs = format!("<a href=\"/\">Folders</a> / <a href=\"/f/{id}/\">{}</a>", esc(&share.name));
    let mut href = format!("/f/{id}/");
    for s in &segs[..segs.len() - 1] {
        href.push_str(&browse::pct(s));
        href.push('/');
        crumbs.push_str(&format!(" / <a href=\"{href}\">{}</a>", esc(s)));
    }
    crumbs.push_str(&format!("<span class=\"badge\">{}</span>", share.kind.name()));

    let Some(key) = chosen else {
        // ask which system this file is for
        let mut rows = String::from("<div class=\"lhead\">Which system is this game for?</div>");
        for (k, n) in emu::SYSTEMS {
            rows.push_str(&format!("<a class=\"sys\" href=\"{play_base}?sys={k}\">{}</a>", esc(n)));
        }
        let html = BROWSE
            .replace("{{TITLE}}", &esc(&name))
            .replace("{{NAME}}", &esc(&user))
            .replace("{{ROLE}}", role.name())
            .replace("{{CRUMBS}}", &crumbs)
            .replace("{{ROWS}}", &rows);
        return page(html);
    };
    let sysname = emu::system_name(&key).unwrap_or("");
    let bios = bios_files.iter().find(|(_, f)| emu::is_bios_for(f, &key)).map(|(d, f)| format!("/f/{id}/{}/{}", browse::pct(d), browse::pct(f)));
    let bios_text = match (&bios, emu::bios_note(&key)) {
        (None, Some(n)) => format!("{n} Put it in a folder named BIOS inside the shared folder and name it {key}.bin (or {key}.rom)."),
        _ => String::new(),
    };
    let is_cue = name.to_ascii_lowercase().ends_with(".cue");
    let html = EMULATOR
        .replace("{{TITLE}}", &esc(&name))
        .replace("{{NAME}}", &esc(&user))
        .replace("{{ROLE}}", role.name())
        .replace("{{CRUMBS}}", &crumbs)
        .replace("{{BACK}}", &back)
        .replace("{{CHANGE}}", &format!("{play_base}?sys=choose"))
        .replace("{{SYSTEM}}", &esc(sysname))
        .replace("{{CORE}}", &js_str(&key))
        .replace("{{GAME}}", &js_str(&file_url))
        .replace("{{GAMENAME}}", &js_str(&name))
        .replace("{{BIOS}}", &bios.as_deref().map(js_str).unwrap_or_else(|| "null".into()))
        .replace("{{BIOSHIDE}}", if bios_text.is_empty() { "hidden" } else { "" })
        .replace("{{BIOSNOTE}}", &esc(&bios_text))
        .replace("{{CUE}}", if is_cue { "true" } else { "false" })
        .replace("{{THREADS}}", if emu::needs_threads(&key) { "true" } else { "false" });
    let mut r = page(html);
    // Lets the browser offer threads (needed by PSP) when the connection is secure enough.
    let h = r.headers_mut();
    h.insert("cross-origin-opener-policy", HeaderValue::from_static("same-origin"));
    h.insert("cross-origin-embedder-policy", HeaderValue::from_static("require-corp"));
    r
}

async fn browse_inner(p: Portal, headers: HeaderMap, id: u32, rest: String, q: DlQuery) -> Response {
    let Some((user, role)) = p.user(&headers) else { return Redirect::to("/login").into_response() };
    let Some(share) = p.sh.cfg.lock().unwrap().shares.iter().find(|s| s.id == id).cloned() else {
        return msg_page(StatusCode::NOT_FOUND, "That folder is not shared.");
    };
    let Ok(segs) = browse::segments(&rest) else { return msg_page(StatusCode::NOT_FOUND, "Not found.") };
    let sh = share.clone();
    let segs2 = segs.clone();
    let lister = p.drives.clone();
    let found = tokio::task::spawn_blocking(move || {
        let drives = lister();
        let t = browse::locate(&drives, &sh, &segs2)?;
        let listing = match &t {
            Target::Dir(dir) => {
                let root = crate::drives::resolve(&drives, &sh.uuid, &sh.rel).map_err(|_| BrowseErr::NotConnected)?;
                Some(browse::list(dir, &root))
            }
            Target::File(..) => None,
        };
        Ok::<_, BrowseErr>((t, listing))
    })
    .await;
    let (target, listing) = match found {
        Ok(Ok(x)) => x,
        Ok(Err(BrowseErr::NotConnected)) => return msg_page(StatusCode::SERVICE_UNAVAILABLE, "This folder is not connected right now. Its drive may be unplugged."),
        _ => return msg_page(StatusCode::NOT_FOUND, "Not found."),
    };
    match target {
        Target::Dir(_) => {
            if !rest.is_empty() && !rest.ends_with('/') {
                // keep relative links working
                let enc: Vec<String> = segs.iter().map(|s| browse::pct(s)).collect();
                return Redirect::to(&format!("/f/{id}/{}/", enc.join("/"))).into_response();
            }
            page(listing_html(&share, &segs, &listing.unwrap_or_default(), &user, role))
        }
        Target::File(path, len) => {
            let name = segs.last().cloned().unwrap_or_default();
            let act = p.sh.begin(if q.dl.is_some() { "Download" } else { "Viewing / streaming" }, &user, share.id, &name, len);
            serve_file(&path, len, &name, &headers, q.dl.is_some(), Some(act)).await
        }
    }
}

fn listing_html(share: &crate::config::Share, segs: &[String], entries: &[browse::Entry], user: &str, role: Role) -> String {
    let base = format!("/f/{}/", share.id);
    let mut crumbs = format!("<a href=\"/\">Folders</a> / <a href=\"{base}\">{}</a>", esc(&share.name));
    let mut href = base.clone();
    for s in segs {
        href.push_str(&browse::pct(s));
        href.push('/');
        crumbs.push_str(&format!(" / <a href=\"{href}\">{}</a>", esc(s)));
    }
    crumbs.push_str(&format!("<span class=\"badge\">{}</span>", share.kind.name()));
    let can_edit = role == Role::Editor && share.kind == crate::config::Kind::Storage;
    let mut rows = String::new();
    if entries.is_empty() {
        rows.push_str("<div class=\"empty\">This folder is empty.</div>");
    }
    let player_href = href.replacen("/f/", "/p/", 1);
    for e in entries {
        let link = format!("{href}{}", browse::pct(&e.name));
        if !e.is_dir && browse::has_player(share.kind) && browse::media_of(&e.name).is_some() {
            let play = format!("{player_href}{}", browse::pct(&e.name));
            rows.push_str(&format!(
                "<div class=\"row\"><a class=\"nm\" href=\"{play}\">{}</a><span class=\"sz\">{}</span><a class=\"play\" href=\"{play}\">Play</a><a class=\"dl\" href=\"{link}?dl=1\">Download</a>{}</div>",
                esc(&e.name),
                crate::mirror::fmt_bytes(e.size),
                acts(can_edit, &e.name)
            ));
            continue;
        }
        if !e.is_dir && share.kind == crate::config::Kind::Emulation && emu::is_rom(&e.name) {
            let play = format!("{}{}", href.replacen("/f/", "/e/", 1), browse::pct(&e.name));
            rows.push_str(&format!(
                "<div class=\"row\"><a class=\"nm\" href=\"{play}\">{}</a><span class=\"sz\">{}</span><a class=\"play\" href=\"{play}\">Play</a><a class=\"dl\" href=\"{link}?dl=1\">Download</a>{}</div>",
                esc(&e.name),
                crate::mirror::fmt_bytes(e.size),
                acts(can_edit, &e.name)
            ));
            continue;
        }
        if e.is_dir {
            rows.push_str(&format!("<div class=\"row\"><a class=\"nm dir\" href=\"{link}/\">{}/</a>{}</div>", esc(&e.name), acts(can_edit, &e.name)));
        } else {
            rows.push_str(&format!(
                "<div class=\"row\"><a class=\"nm\" href=\"{link}\">{}</a><span class=\"sz\">{}</span><a class=\"dl\" href=\"{link}?dl=1\">Download</a>{}</div>",
                esc(&e.name),
                crate::mirror::fmt_bytes(e.size),
                acts(can_edit, &e.name)
            ));
        }
    }
    let manage = if can_edit {
        format!(
            "<div class=\"panel tools\" id=\"mg\" data-id=\"{}\" data-dir=\"{}\"><button type=\"button\" id=\"mg-up\">Upload files</button><button type=\"button\" class=\"quiet\" id=\"mg-new\">New folder</button><input type=\"file\" id=\"mg-file\" multiple hidden><div id=\"mg-msg\" class=\"mgmsg\" hidden></div><div id=\"mg-bar\" class=\"bar\" hidden><i></i></div></div><script>{}</script>",
            share.id,
            esc(&segs.join("/")),
            MANAGE_JS
        )
    } else {
        String::new()
    };
    let title = segs.last().cloned().unwrap_or_else(|| share.name.clone());
    BROWSE
        .replace("{{TITLE}}", &esc(&title))
        .replace("{{NAME}}", &esc(user))
        .replace("{{ROLE}}", role.name())
        .replace("{{CRUMBS}}", &crumbs)
        .replace("{{ROWS}}", &rows)
        .replace("{{MANAGE}}", &manage)
}


fn acts(can_edit: bool, name: &str) -> String {
    if !can_edit {
        return String::new();
    }
    let n = esc(name);
    format!("<button type=\"button\" class=\"mini\" data-act=\"rename\" data-n=\"{n}\">Rename</button><button type=\"button\" class=\"mini bad\" data-act=\"delete\" data-n=\"{n}\">Delete</button>")
}

static MANAGE_JS: &str = include_str!("../assets/manage.js");

async fn serve_file(path: &std::path::Path, len: u64, name: &str, headers: &HeaderMap, force_download: bool, act: Option<crate::mirror::ActivityGuard>) -> Response {
    use futures_util::StreamExt as _;
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let (ctype, can_inline) = browse::mime(name);
    let inline = can_inline && !force_download;
    let range = browse::parse_range(headers.get(header::RANGE).and_then(|v| v.to_str().ok()), len);
    let (start, end, status) = match range {
        Rng::Full => (0, len.saturating_sub(1), StatusCode::OK),
        Rng::Part(a, b) => (a, b, StatusCode::PARTIAL_CONTENT),
        Rng::Bad => {
            return (StatusCode::RANGE_NOT_SATISFIABLE, [(header::CONTENT_RANGE, format!("bytes */{len}"))]).into_response();
        }
    };
    let Ok(mut f) = tokio::fs::File::open(path).await else { return msg_page(StatusCode::NOT_FOUND, "Not found.") };
    if start > 0 && f.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return msg_page(StatusCode::INTERNAL_SERVER_ERROR, "Could not read that file.");
    }
    let n = if len == 0 { 0 } else { end - start + 1 };
    let body = axum::body::Body::from_stream(tokio_util::io::ReaderStream::new(f.take(n)).map(move |c| {
        if let (Ok(b), Some(a)) = (&c, &act) {
            a.add(b.len() as u64);
        }
        c
    }));
    let mut r = Response::new(body);
    *r.status_mut() = status;
    let h = r.headers_mut();
    let set = |h: &mut HeaderMap, k: header::HeaderName, v: String| {
        if let Ok(v) = HeaderValue::from_str(&v) {
            h.insert(k, v);
        }
    };
    set(h, header::CONTENT_TYPE, ctype.to_string());
    set(h, header::CONTENT_LENGTH, n.to_string());
    set(h, header::ACCEPT_RANGES, "bytes".into());
    set(h, header::CONTENT_DISPOSITION, browse::disposition(inline, name));
    // A shared file must never be able to run scripts in the portal's origin.
    set(h, header::CONTENT_SECURITY_POLICY, "sandbox".into());
    if status == StatusCode::PARTIAL_CONTENT {
        set(h, header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}"));
    }
    r
}

async fn logout(State(p): State<Portal>, headers: HeaderMap) -> Response {
    if let Some(tok) = cookie_token(&headers) {
        p.sessions.lock().unwrap().remove(&tok);
    }
    ([set_cookie("", 0)], Redirect::to("/login")).into_response()
}

async fn css() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/css"), (header::CACHE_CONTROL, "public, max-age=3600")], CSS)
}

async fn font() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "font/ttf"), (header::CACHE_CONTROL, "public, max-age=86400")], FONT)
}

async fn healthz() -> &'static str {
    "ok"
}

/// The EmulatorJS files shipped inside the AppImage (usr/share/slnas/emulatorjs next to usr/bin).
fn find_ejs() -> Option<std::path::PathBuf> {
    let d = std::env::current_exe().ok()?.parent()?.parent()?.join("share/slnas/emulatorjs");
    d.join("loader.js").is_file().then_some(d)
}


// ---- changes from the portal (Editors, Storage folders only) ----

const SPARE: u64 = 64 << 20;

#[derive(Deserialize)]
struct WQ {
    dir: Option<String>,
    name: Option<String>,
    to: Option<String>,
}

fn werr(status: StatusCode, msg: &str) -> Response {
    (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], msg.to_string()).into_response()
}

struct WCtx {
    root: PathBuf,
    dir: PathBuf,
}

/// Every check a change must pass: signed in, an Editor, a deliberate request from our own page,
/// a Storage folder, and a folder inside the share.
async fn write_ctx(p: &Portal, headers: &HeaderMap, id: u32, dir: &str) -> Result<WCtx, Response> {
    let Some((_, role)) = p.user(headers) else { return Err(werr(StatusCode::UNAUTHORIZED, "Please sign in again.")) };
    if role != Role::Editor {
        return Err(werr(StatusCode::FORBIDDEN, "Your account can only view and download."));
    }
    if headers.get("x-requested-with").and_then(|v| v.to_str().ok()) != Some("slnas") {
        return Err(werr(StatusCode::FORBIDDEN, "Not allowed."));
    }
    let Some(share) = p.sh.cfg.lock().unwrap().shares.iter().find(|s| s.id == id).cloned() else {
        return Err(werr(StatusCode::NOT_FOUND, "That folder is not shared."));
    };
    if share.kind != crate::config::Kind::Storage {
        return Err(werr(StatusCode::FORBIDDEN, "Only Storage folders can be changed."));
    }
    let Ok(segs) = browse::segments(dir) else { return Err(werr(StatusCode::NOT_FOUND, "Folder not found.")) };
    let lister = p.drives.clone();
    let res = tokio::task::spawn_blocking(move || {
        let drives = lister();
        let root = crate::drives::resolve(&drives, &share.uuid, &share.rel).map_err(|_| BrowseErr::NotConnected)?;
        match browse::locate(&drives, &share, &segs)? {
            Target::Dir(d) => Ok((root, d)),
            Target::File(..) => Err(BrowseErr::NotFound),
        }
    })
    .await;
    match res {
        Ok(Ok((root, dir))) => Ok(WCtx { root, dir }),
        Ok(Err(BrowseErr::NotConnected)) => Err(werr(StatusCode::SERVICE_UNAVAILABLE, "This folder is not connected right now.")),
        _ => Err(werr(StatusCode::NOT_FOUND, "Folder not found.")),
    }
}

/// An existing item named in the request: one plain name, not hidden, not a path.
fn item_name(raw: Option<&str>) -> Result<String, Response> {
    let n = raw.unwrap_or("");
    match browse::segments(n) {
        Ok(v) if v.len() == 1 && v[0] == n => Ok(v[0].clone()),
        _ => Err(werr(StatusCode::BAD_REQUEST, "Bad name.")),
    }
}

async fn blocking<F: FnOnce() -> Result<(), String> + Send + 'static>(f: F) -> Response {
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(())) => (StatusCode::OK, "ok").into_response(),
        Ok(Err(e)) => werr(StatusCode::CONFLICT, &e),
        Err(_) => werr(StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong."),
    }
}

async fn w_mkdir(State(p): State<Portal>, headers: HeaderMap, UrlPath(id): UrlPath<u32>, Query(q): Query<WQ>) -> Response {
    let ctx = match write_ctx(&p, &headers, id, q.dir.as_deref().unwrap_or("")).await { Ok(c) => c, Err(r) => return r };
    let name = match crate::fsops::valid_name(q.name.as_deref().unwrap_or("")) { Ok(n) => n, Err(e) => return werr(StatusCode::BAD_REQUEST, &e) };
    blocking(move || crate::fsops::make_dir(&ctx.dir, &name)).await
}

async fn w_rename(State(p): State<Portal>, headers: HeaderMap, UrlPath(id): UrlPath<u32>, Query(q): Query<WQ>) -> Response {
    let ctx = match write_ctx(&p, &headers, id, q.dir.as_deref().unwrap_or("")).await { Ok(c) => c, Err(r) => return r };
    let old = match item_name(q.name.as_deref()) { Ok(n) => n, Err(r) => return r };
    let new = match crate::fsops::valid_name(q.to.as_deref().unwrap_or("")) { Ok(n) => n, Err(e) => return werr(StatusCode::BAD_REQUEST, &e) };
    blocking(move || crate::fsops::rename(&ctx.dir, &old, &new)).await
}

async fn w_delete(State(p): State<Portal>, headers: HeaderMap, UrlPath(id): UrlPath<u32>, Query(q): Query<WQ>) -> Response {
    let ctx = match write_ctx(&p, &headers, id, q.dir.as_deref().unwrap_or("")).await { Ok(c) => c, Err(r) => return r };
    let name = match item_name(q.name.as_deref()) { Ok(n) => n, Err(r) => return r };
    blocking(move || crate::fsops::to_trash(&ctx.root, &ctx.dir, &name)).await
}

async fn w_upload(State(p): State<Portal>, headers: HeaderMap, UrlPath(id): UrlPath<u32>, Query(q): Query<WQ>, body: axum::body::Body) -> Response {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let ctx = match write_ctx(&p, &headers, id, q.dir.as_deref().unwrap_or("")).await { Ok(c) => c, Err(r) => return r };
    let name = match crate::fsops::valid_name(q.name.as_deref().unwrap_or("")) { Ok(n) => n, Err(e) => return werr(StatusCode::BAD_REQUEST, &e) };
    let Some(len) = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok()) else {
        return werr(StatusCode::LENGTH_REQUIRED, "Unknown file size.");
    };
    if let Some((_, free)) = crate::mirror::free_space_of(&ctx.dir) {
        if len.saturating_add(SPARE) > free {
            return werr(StatusCode::INSUFFICIENT_STORAGE, "Not enough free space on the drive for that file.");
        }
    }
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = ctx.dir.join(format!("{}{}-{}.part", crate::fsops::UPLOAD_PREFIX, std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let mut f = match tokio::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).await {
        Ok(f) => f,
        Err(e) => return werr(StatusCode::CONFLICT, &format!("Could not start the upload: {e}")),
    };
    let mut got = 0u64;
    let who = p.user(&headers).map(|u| u.0).unwrap_or_default();
    let act = p.sh.begin("Upload", &who, id, &name, len);
    let mut stream = body.into_data_stream();
    let mut fail: Option<String> = None;
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(c) => {
                got += c.len() as u64;
                act.add(c.len() as u64);
                if got > len {
                    fail = Some("The file was larger than announced.".into());
                    break;
                }
                if let Err(e) = f.write_all(&c).await {
                    fail = Some(format!("Could not write the file: {e}"));
                    break;
                }
            }
            Err(_) => {
                fail = Some("The upload was interrupted.".into());
                break;
            }
        }
    }
    if fail.is_none() && got != len {
        fail = Some("The upload was incomplete.".into());
    }
    if fail.is_none() {
        if let Err(e) = f.flush().await {
            fail = Some(format!("Could not write the file: {e}"));
        }
    }
    drop(f);
    if let Some(m) = fail {
        let _ = tokio::fs::remove_file(&tmp).await;
        return werr(StatusCode::BAD_REQUEST, &m);
    }
    let dir = ctx.dir.clone();
    let t2 = tmp.clone();
    match tokio::task::spawn_blocking(move || crate::fsops::finish_upload(&t2, &dir, &name)).await {
        Ok(Ok(final_name)) => (StatusCode::OK, final_name).into_response(),
        _ => {
            let _ = tokio::fs::remove_file(&tmp).await;
            werr(StatusCode::CONFLICT, "Could not save the file.")
        }
    }
}


/// Where the "open the portal" button leads: this same host, on the portal port.
fn portal_url(h: &HeaderMap) -> String {
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let host = host.rsplit_once(':').filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit())).map(|(a, _)| a).unwrap_or(host);
    let ok = !host.is_empty() && host.len() < 100 && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '[' | ']' | ':'));
    if ok { format!("https://{host}:{PORT}/") } else { "/".into() }
}

async fn setup_page(headers: HeaderMap) -> Response {
    page(SETUP.replace("{{PORTAL}}", &esc(&portal_url(&headers))))
}

async fn ca_crt(State(p): State<Portal>) -> Response {
    match crate::certs::ca_pem(&p.sh.data_dir) {
        Some(pem) => (
            [
                (header::CONTENT_TYPE, "application/x-x509-ca-cert"),
                (header::CONTENT_DISPOSITION, "attachment; filename=\"SLNAS-CA.crt\""),
            ],
            pem,
        )
            .into_response(),
        None => msg_page(StatusCode::NOT_FOUND, "No certificate is available."),
    }
}

/// The plain-HTTP side: only the setup page, the public certificate and the page's styling.
fn setup_router(portal: Portal) -> Router {
    Router::new()
        .route("/", get(setup_page))
        .route("/setup", get(setup_page))
        .route("/ca.crt", get(ca_crt))
        .route("/assets/font.ttf", get(font))
        .route("/assets/portal.css", get(css))
        .with_state(portal)
        .layer(middleware::from_fn(local_only))
}

fn router(portal: Portal) -> Router {
    Router::new()
        .route("/", get(root))
        .route("/login", get(login_page).post(login_post))
        .route("/logout", post(logout))
        .route("/f/:id", get(browse_redirect))
        .route("/f/:id/", get(browse_root))
        .route("/f/:id/*rest", get(browse_path))
        .route("/p/:id/*rest", get(player_path))
        .route("/e/:id/*rest", get(emu_path))
        .route("/t/:id/*rest", get(convert_path))
        .route("/w/:id/upload", post(w_upload).put(w_upload))
        .route("/w/:id/mkdir", post(w_mkdir))
        .route("/w/:id/rename", post(w_rename))
        .route("/w/:id/delete", post(w_delete))
        .route("/ejs/*rest", get(ejs_static))
        .route("/assets/font.ttf", get(font))
        .route("/assets/portal.css", get(css))
        .route("/setup", get(setup_page))
        .route("/ca.crt", get(ca_crt))
        .route("/healthz", get(healthz))
        .with_state(portal)
        .layer(middleware::from_fn(local_only))
}

pub fn start(sh: Arc<Shared>, data: &Path, port: u16) -> Result<Web, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let host_name = fs::read_to_string("/etc/hostname").ok();
    let names = crate::certs::wanted_names(host_name.as_deref(), local_ip());
    let (cert, key) = crate::certs::ensure(data, &names).map_err(|e| format!("certificate: {e}"))?;
    let listener = std::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], port)))
        .map_err(|e| format!("cannot listen on port {port} ({e}); is another program using it?"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    // The setup page is optional: if its port is taken, the portal still starts.
    let setup_listener = std::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], SETUP_PORT))).ok().filter(|l| l.set_nonblocking(true).is_ok());
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().map_err(|e| e.to_string())?;
    let tls = rt.block_on(RustlsConfig::from_pem_file(&cert, &key)).map_err(|e| format!("certificate: {e}"))?;
    let portal = Portal { sh, ejs: find_ejs(), ffmpeg: crate::transcode::find(), convert: Arc::new(tokio::sync::Semaphore::new(crate::transcode::MAX_CONVERSIONS)), drives: Arc::new(crate::drives::list_drives), sessions: Arc::new(Mutex::new(HashMap::new())) };
    let app = router(portal.clone());
    let setup_app = setup_router(portal);
    let handle = Handle::new();
    let setup = Handle::new();
    let (h2, s2) = (handle.clone(), setup.clone());
    let thread = std::thread::spawn(move || {
        rt.block_on(async move {
            let main = async move {
                if let Err(e) = axum_server::from_tcp_rustls(listener, tls).handle(h2).serve(app.into_make_service_with_connect_info::<SocketAddr>()).await {
                    eprintln!("web server stopped: {e}");
                }
            };
            let side = async move {
                if let Some(l) = setup_listener {
                    if let Err(e) = axum_server::from_tcp(l).handle(s2).serve(setup_app.into_make_service_with_connect_info::<SocketAddr>()).await {
                        eprintln!("setup page server stopped: {e}");
                    }
                }
            };
            tokio::join!(main, side);
        });
    });
    let host = local_ip().map(|i| i.to_string()).unwrap_or_else(|| "localhost".into());
    Ok(Web { handle, setup, thread: Some(thread), url: format!("https://{host}:{port}") })
}

#[cfg(test)]
mod tests {
    use super::{esc, is_local_network};
    #[test]
    fn html_is_escaped() {
        assert_eq!(esc("<b>\"a\" & 'c'</b>"), "&lt;b&gt;&quot;a&quot; &amp; &#39;c&#39;&lt;/b&gt;");
    }
    fn ok(s: &str) -> bool {
        is_local_network(s.parse().unwrap())
    }
    #[test]
    fn only_local_networks_pass() {
        for a in ["127.0.0.1", "192.168.1.20", "10.1.2.3", "172.16.0.5", "172.31.255.1", "169.254.1.1", "::1", "fd12:3456::1", "fe80::1", "::ffff:192.168.0.9"] {
            assert!(ok(a), "{a} should be allowed");
        }
        for a in ["8.8.8.8", "172.32.0.1", "100.64.0.1", "203.0.113.5", "2001:db8::1", "::ffff:8.8.8.8"] {
            assert!(!ok(a), "{a} should be refused");
        }
    }

    // ---- end-to-end tests of the real router with simulated requests ----
    use super::{router, Portal};
    use crate::{
        accounts::Role,
        config::{Config, Kind, Share},
        drives::Drive,
        mirror::Shared,
    };
    use axum::{
        body::{to_bytes, Body},
        extract::ConnectInfo,
        http::{header, Request, StatusCode},
    };
    use std::{collections::HashMap, fs, net::SocketAddr, path::PathBuf, sync::{Arc, Mutex}};
    use tower::ServiceExt;

    struct Site {
        app: axum::Router,
        portal: Portal,
        base: PathBuf,
        pw: String,
    }

    /// A real ffmpeg for the conversion tests, when the machine has one (set SLNAS_TEST_FFMPEG or have it on PATH).
    fn ffmpeg_for_tests() -> Option<PathBuf> {
        std::env::var_os("SLNAS_TEST_FFMPEG").map(PathBuf::from).or_else(|| {
            std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("ffmpeg")).find(|f| f.is_file()))
        })
    }

    fn site(tag: &str, kind: Kind) -> Site {
        site_with(tag, kind, true)
    }

    fn site_with(tag: &str, kind: Kind, with_ejs: bool) -> Site {
        let base = std::env::temp_dir().join(format!("slnas-web-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let media = base.join("drive/Media");
        fs::create_dir_all(media.join("Sub")).unwrap();
        fs::create_dir_all(base.join("drive/Private")).unwrap();
        fs::create_dir_all(base.join("data")).unwrap();
        fs::write(media.join("movie.mp4"), b"0123456789").unwrap();
        fs::write(media.join("page.html"), b"<script>alert(1)</script>").unwrap();
        fs::write(media.join("song.mp3"), b"abc").unwrap();
        fs::write(media.join("Mario.sfc"), b"rom").unwrap();
        fs::write(media.join("game.iso"), b"iso").unwrap();
        fs::create_dir_all(media.join("PSP")).unwrap();
        fs::write(media.join("PSP/Crash.iso"), b"iso").unwrap();
        fs::create_dir_all(base.join("ejs/cores")).unwrap();
        fs::write(base.join("ejs/loader.js"), b"// loader").unwrap();
        fs::write(base.join("ejs/cores/x-wasm.data"), b"core").unwrap();
        fs::write(base.join("outside.txt"), b"outside").unwrap();
        fs::write(media.join("Sub/in ner.txt"), b"inner").unwrap();
        fs::write(media.join("<b>x.txt"), b"x").unwrap();
        fs::write(media.join(".hidden"), b"h").unwrap();
        fs::write(base.join("drive/Private/secret.txt"), b"secret").unwrap();
        std::os::unix::fs::symlink(base.join("drive/Private"), media.join("escape")).unwrap();
        let drive = Drive { uuid: "U1".into(), label: None, dev: "/dev/x".into(), fstype: "ext4".into(), mount_point: base.join("drive"), plain_root: true };
        let cfg = Config { shares: vec![Share { id: 1, kind, name: "Media <1>".into(), uuid: "U1".into(), rel: "Media".into(), display: "x".into() }], ..Config::default() };
        let sh = Shared::new(base.join("data"), cfg);
        sh.accounts.lock().unwrap().add("viewer", Role::Viewer, "any pw 1").unwrap();
        sh.accounts.lock().unwrap().add("editor", Role::Editor, "any pw 1").unwrap();
        let pw = "any pw 1".to_string();
        let portal = Portal { sh, ffmpeg: ffmpeg_for_tests(), convert: Arc::new(tokio::sync::Semaphore::new(2)), ejs: if with_ejs { Some(base.join("ejs")) } else { None }, drives: Arc::new(move || vec![drive.clone()]), sessions: Arc::new(Mutex::new(HashMap::new())) };
        Site { app: router(portal.clone()), portal, base, pw }
    }

    async fn call(app: &axum::Router, ip: &str, req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let mut req = req;
        let addr: SocketAddr = format!("{ip}:5555").parse().unwrap();
        req.extensions_mut().insert(ConnectInfo(addr));
        let resp = app.clone().oneshot(req).await.unwrap();
        let (parts, body) = resp.into_parts();
        (parts.status, parts.headers, to_bytes(body, 1 << 20).await.unwrap().to_vec())
    }

    fn get(uri: &str, cookie: &str) -> Request<Body> {
        Request::builder().uri(uri).header(header::COOKIE, cookie).body(Body::empty()).unwrap()
    }

    async fn login(s: &Site) -> String {
        login_as(s, "viewer").await
    }

    async fn login_as(s: &Site, who: &str) -> String {
        let req = Request::builder()
            .method("POST")
            .uri("/login")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!("name={who}&password={}", s.pw)))
            .unwrap();
        let (st, h, _) = call(&s.app, "192.168.1.5", req).await;
        assert_eq!(st, StatusCode::SEE_OTHER);
        let c = h.get(header::SET_COOKIE).unwrap().to_str().unwrap().to_string();
        assert!(c.contains("HttpOnly") && c.contains("Secure") && c.contains("SameSite=Strict"));
        c.split(';').next().unwrap().to_string()
    }

    fn text(b: &[u8]) -> String {
        String::from_utf8_lossy(b).into_owned()
    }

    #[tokio::test]
    async fn browsing_requires_login_and_lists_safely() {
        let s = site("list", Kind::Video);
        let (st, h, _) = call(&s.app, "192.168.1.5", get("/f/1/", "")).await;
        assert_eq!((st, h[header::LOCATION].to_str().unwrap()), (StatusCode::SEE_OTHER, "/login"));
        let (st, ..) = call(&s.app, "192.168.1.5", get("/f/1/movie.mp4", "")).await;
        assert_eq!(st, StatusCode::SEE_OTHER, "files need a session too");
        // outside addresses never get anything
        let (st, ..) = call(&s.app, "8.8.8.8", get("/", "")).await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let c = login(&s).await;
        let (st, _, b) = call(&s.app, "192.168.1.5", get("/", &c)).await;
        let home = text(&b);
        assert!(st == StatusCode::OK && home.contains("href=\"/f/1/\"") && home.contains("Media &lt;1&gt;"));

        let (st, _, b) = call(&s.app, "192.168.1.5", get("/f/1/", &c)).await;
        let page = text(&b);
        assert_eq!(st, StatusCode::OK);
        assert!(page.contains("movie.mp4") && page.contains("page.html") && page.contains("Sub/"));
        assert!(!page.contains(".hidden") && !page.contains("escape") && !page.contains("<b>x"));
        assert!(page.contains("&lt;b&gt;x.txt"));
        let (_, _, b) = call(&s.app, "192.168.1.5", get("/f/1/Sub/", &c)).await;
        assert!(text(&b).contains("in ner.txt") && text(&b).contains("/f/1/Sub/in%20ner.txt"));
        // folder without trailing slash redirects so links keep working
        let (st, h, _) = call(&s.app, "192.168.1.5", get("/f/1/Sub", &c)).await;
        assert_eq!((st, h[header::LOCATION].to_str().unwrap()), (StatusCode::SEE_OTHER, "/f/1/Sub/"));
        let _ = fs::remove_dir_all(&s.base);
    }

    #[tokio::test]
    async fn nothing_outside_the_share_is_reachable() {
        let s = site("esc", Kind::Data);
        let c = login(&s).await;
        for uri in ["/f/1/escape/secret.txt", "/f/1/..%2FPrivate%2Fsecret.txt", "/f/1/%2e%2e/Private/secret.txt", "/f/1/.hidden", "/f/1/Sub/%2e%2e/%2e%2e/Private/secret.txt", "/f/1/%2Fetc%2Fpasswd", "/f/9/", "/f/1/nothing"] {
            let (st, _, b) = call(&s.app, "192.168.1.5", get(uri, &c)).await;
            assert!(st == StatusCode::NOT_FOUND || st == StatusCode::SEE_OTHER, "{uri} gave {st}");
            assert!(!text(&b).contains("secret"), "{uri} leaked data");
        }
        let _ = fs::remove_dir_all(&s.base);
    }

    #[tokio::test]
    async fn downloads_ranges_and_safe_types() {
        let s = site("dl", Kind::Video);
        let c = login(&s).await;
        let (st, h, b) = call(&s.app, "192.168.1.5", get("/f/1/movie.mp4", &c)).await;
        assert_eq!((st, b.as_slice()), (StatusCode::OK, &b"0123456789"[..]));
        assert_eq!(h[header::CONTENT_TYPE], "video/mp4");
        assert!(h[header::CONTENT_DISPOSITION].to_str().unwrap().starts_with("inline"));
        assert_eq!(h[header::ACCEPT_RANGES], "bytes");
        assert_eq!(h[header::CONTENT_SECURITY_POLICY], "sandbox");

        let rq = |r: &str| Request::builder().uri("/f/1/movie.mp4").header(header::COOKIE, c.as_str()).header(header::RANGE, r).body(Body::empty()).unwrap();
        let (st, h, b) = call(&s.app, "192.168.1.5", rq("bytes=2-5")).await;
        assert_eq!((st, b.as_slice()), (StatusCode::PARTIAL_CONTENT, &b"2345"[..]));
        assert_eq!(h[header::CONTENT_RANGE], "bytes 2-5/10");
        let (st, _, b) = call(&s.app, "192.168.1.5", rq("bytes=7-")).await;
        assert_eq!((st, b.as_slice()), (StatusCode::PARTIAL_CONTENT, &b"789"[..]));
        let (st, _, b) = call(&s.app, "192.168.1.5", rq("bytes=-2")).await;
        assert_eq!((st, b.as_slice()), (StatusCode::PARTIAL_CONTENT, &b"89"[..]));
        let (st, h, _) = call(&s.app, "192.168.1.5", rq("bytes=50-")).await;
        assert_eq!((st, h[header::CONTENT_RANGE].to_str().unwrap()), (StatusCode::RANGE_NOT_SATISFIABLE, "bytes */10"));

        // forced download, and web pages are never shown inline
        let (_, h, _) = call(&s.app, "192.168.1.5", get("/f/1/movie.mp4?dl=1", &c)).await;
        assert!(h[header::CONTENT_DISPOSITION].to_str().unwrap().starts_with("attachment"));
        let (_, h, b) = call(&s.app, "192.168.1.5", get("/f/1/page.html", &c)).await;
        assert_eq!(h[header::CONTENT_TYPE], "application/octet-stream");
        assert!(h[header::CONTENT_DISPOSITION].to_str().unwrap().starts_with("attachment"));
        assert_eq!(b, b"<script>alert(1)</script>");
        let _ = fs::remove_dir_all(&s.base);
    }

    #[tokio::test]
    async fn player_pages_and_neighbours() {
        let s = site("play", Kind::Video);
        let c = login(&s).await;
        let (st, _, b) = call(&s.app, "192.168.1.5", get("/f/1/", &c)).await;
        let list = text(&b);
        assert!(st == StatusCode::OK && list.contains("href=\"/p/1/movie.mp4\"") && list.contains("class=\"play\""));
        assert!(list.contains("href=\"/f/1/page.html\""), "non-media files keep the plain link");

        let (st, _, b) = call(&s.app, "192.168.1.5", get("/p/1/movie.mp4", &c)).await;
        let page = text(&b);
        assert_eq!(st, StatusCode::OK);
        assert!(page.contains("<video id=\"m\"") && page.contains("src=\"/f/1/movie.mp4\""));
        assert!(page.contains("data-next=\"/p/1/song.mp3\"") && page.contains("btn off\">Previous"));
        assert!(page.contains("?dl=1"));
        let (_, _, b) = call(&s.app, "192.168.1.5", get("/p/1/song.mp3", &c)).await;
        let page = text(&b);
        assert!(page.contains("<audio id=\"m\"") && page.contains("href=\"/p/1/movie.mp4\">Previous") && page.contains("btn off\">Next"));
        // not media: sent to the plain file link; nothing outside is reachable; login needed
        let (st, h, _) = call(&s.app, "192.168.1.5", get("/p/1/page.html", &c)).await;
        assert_eq!((st, h[header::LOCATION].to_str().unwrap()), (StatusCode::SEE_OTHER, "/f/1/page.html"));
        for uri in ["/p/1/..%2FPrivate%2Fsecret.txt", "/p/1/escape/secret.txt", "/p/1/nothing.mp4", "/p/1/Sub", "/p/9/movie.mp4"] {
            let (st, _, b) = call(&s.app, "192.168.1.5", get(uri, &c)).await;
            assert!(st == StatusCode::NOT_FOUND || st == StatusCode::SEE_OTHER, "{uri} gave {st}");
            assert!(!text(&b).contains("secret"));
        }
        let (st, h, _) = call(&s.app, "192.168.1.5", get("/p/1/movie.mp4", "")).await;
        assert_eq!((st, h[header::LOCATION].to_str().unwrap()), (StatusCode::SEE_OTHER, "/login"));
        let _ = fs::remove_dir_all(&s.base);

        // Data and Emulation folders have no player, and list plain links
        for kind in [Kind::Data, Kind::Emulation] {
            let s = site("noplay", kind);
            let c = login(&s).await;
            let (st, ..) = call(&s.app, "192.168.1.5", get("/p/1/movie.mp4", &c)).await;
            assert_eq!(st, StatusCode::NOT_FOUND);
            let (_, _, b) = call(&s.app, "192.168.1.5", get("/f/1/", &c)).await;
            assert!(!text(&b).contains("/p/1/") && text(&b).contains("href=\"/f/1/movie.mp4\""));
            let _ = fs::remove_dir_all(&s.base);
        }
    }

    #[tokio::test]
    async fn emulator_pages() {
        let s = site("emu", Kind::Emulation);
        let c = login(&s).await;
        let ip = "192.168.1.5";
        let (_, _, b) = call(&s.app, ip, get("/f/1/", &c)).await;
        let list = text(&b);
        assert!(list.contains("href=\"/e/1/Mario.sfc\"") && list.contains("href=\"/e/1/game.iso\""));
        assert!(!list.contains("/e/1/movie.mp4") && !list.contains("/p/1/"), "only games get Play, media gets no player here");

        let (st, h, b) = call(&s.app, ip, get("/e/1/Mario.sfc", &c)).await;
        let page = text(&b);
        assert_eq!(st, StatusCode::OK);
        assert!(page.contains("EJS_core = \"snes\"") && page.contains("EJS_gameUrl = \"/f/1/Mario.sfc\"") && page.contains("/ejs/loader.js"));
        assert!(page.contains("EJS_threads = false &&"));
        assert_eq!(h["cross-origin-opener-policy"], "same-origin");
        assert_eq!(h["cross-origin-embedder-policy"], "require-corp");

        // ambiguous file: asked which system, unless a folder name or the query says
        let (_, _, b) = call(&s.app, ip, get("/e/1/game.iso", &c)).await;
        assert!(text(&b).contains("Which system") && text(&b).contains("/e/1/game.iso?sys=psx"));
        let (_, _, b) = call(&s.app, ip, get("/e/1/game.iso?sys=psx", &c)).await;
        assert!(text(&b).contains("EJS_core = \"psx\""));
        let (_, _, b) = call(&s.app, ip, get("/e/1/game.iso?sys=bogus", &c)).await;
        assert!(text(&b).contains("Which system"), "unknown systems are not accepted");
        let (_, _, b) = call(&s.app, ip, get("/e/1/PSP/Crash.iso", &c)).await;
        assert!(text(&b).contains("EJS_core = \"psp\"") && text(&b).contains("EJS_threads = true &&"));
        let (_, _, b) = call(&s.app, ip, get("/e/1/Mario.sfc?sys=choose", &c)).await;
        assert!(text(&b).contains("Which system"));
        let (st, h, _) = call(&s.app, ip, get("/e/1/movie.mp4", &c)).await;
        assert_eq!((st, h[header::LOCATION].to_str().unwrap()), (StatusCode::SEE_OTHER, "/f/1/movie.mp4"));
        for uri in ["/e/1/..%2FPrivate%2Fsecret.txt", "/e/1/escape/secret.txt", "/e/1/nothing.nes", "/e/1/Sub", "/e/9/Mario.sfc"] {
            let (st, _, b) = call(&s.app, ip, get(uri, &c)).await;
            assert!(st == StatusCode::NOT_FOUND || st == StatusCode::SEE_OTHER, "{uri} gave {st}");
            assert!(!text(&b).contains("secret"));
        }
        let (st, ..) = call(&s.app, ip, get("/e/1/Mario.sfc", "")).await;
        assert_eq!(st, StatusCode::SEE_OTHER, "login needed");

        // disc sheets and BIOS files
        let media = s.base.join("drive/Media");
        fs::write(media.join("Disc.cue"), "FILE \"Disc.bin\" BINARY\n").unwrap();
        fs::write(media.join("Disc.bin"), b"bin").unwrap();
        let (_, _, b) = call(&s.app, ip, get("/f/1/", &c)).await;
        assert!(text(&b).contains("href=\"/e/1/Disc.cue\""));
        let (_, _, b) = call(&s.app, ip, get("/e/1/Disc.cue", &c)).await;
        let page = text(&b);
        assert!(page.contains("EJS_core = \"psx\"") && page.contains("if (!true)"), "cue sheets are packed in the page");
        assert!(page.contains("Put it in a folder named BIOS") && !page.contains("EJS_biosUrl = \"/f"));
        fs::create_dir_all(media.join("BIOS")).unwrap();
        fs::write(media.join("BIOS/PSX.bin"), b"bios").unwrap();
        fs::write(media.join("BIOS/other.bin"), b"x").unwrap();
        let (_, _, b) = call(&s.app, ip, get("/e/1/Disc.cue", &c)).await;
        let page = text(&b);
        assert!(page.contains("EJS_biosUrl = \"/f/1/BIOS/PSX.bin\"") && page.contains("id=\"biosnote\" hidden"));
        let (st, _, b) = call(&s.app, ip, get("/f/1/BIOS/PSX.bin", &c)).await;
        assert_eq!((st, b.as_slice()), (StatusCode::OK, &b"bios"[..]));
        let (_, _, b) = call(&s.app, ip, get("/e/1/Mario.sfc", &c)).await;
        assert!(text(&b).contains("id=\"biosnote\" hidden"), "no note for systems without BIOS");

        // bundled files: login needed, right types, nothing outside the bundle
        let (st, h, b) = call(&s.app, ip, get("/ejs/loader.js", &c)).await;
        assert_eq!((st, b.as_slice()), (StatusCode::OK, &b"// loader"[..]));
        assert!(h[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/javascript"));
        let (st, ..) = call(&s.app, ip, get("/ejs/cores/x-wasm.data", &c)).await;
        assert_eq!(st, StatusCode::OK);
        let (st, ..) = call(&s.app, ip, get("/ejs/loader.js", "")).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        for uri in ["/ejs/..%2Foutside.txt", "/ejs/%2e%2e/outside.txt", "/ejs/cores/../../outside.txt", "/ejs/nothing.js", "/ejs/cores"] {
            let (st, _, b) = call(&s.app, ip, get(uri, &c)).await;
            assert_ne!(st, StatusCode::OK, "{uri}");
            assert!(!text(&b).contains("outside"), "{uri} leaked");
        }
        let _ = fs::remove_dir_all(&s.base);

        // other folder types have no emulator; a build without the bundle says so
        let s = site("emu2", Kind::Video);
        let c = login(&s).await;
        let (st, ..) = call(&s.app, ip, get("/e/1/Mario.sfc", &c)).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        let _ = fs::remove_dir_all(&s.base);
        let s = site_with("emu3", Kind::Emulation, false);
        let c = login(&s).await;
        let (st, _, b) = call(&s.app, ip, get("/e/1/Mario.sfc", &c)).await;
        assert!(st == StatusCode::SERVICE_UNAVAILABLE && text(&b).contains("not included"));
        let _ = fs::remove_dir_all(&s.base);
    }

    #[test]
    fn js_strings_cannot_break_out_of_the_script() {
        assert_eq!(super::js_str("a\"b</script><x>"), "\"a\\\"b\\u003c/script>\\u003cx>\"".replace("\\u003c", "\\u003c"));
        assert!(!super::js_str("</script>").contains('<'));
    }

    #[tokio::test]
    async fn disconnected_drive_and_disabled_account() {
        let s = site("off", Kind::Music);
        let c = login(&s).await;
        // account disabled while signed in: the session stops working at once
        // (reach into the same Shared through a fresh login attempt is not possible; use 5 bad logins)
        for _ in 0..5 {
            let req = Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("name=viewer&password=wrong"))
                .unwrap();
            call(&s.app, "192.168.1.9", req).await;
        }
        let (st, h, _) = call(&s.app, "192.168.1.5", get("/f/1/", &c)).await;
        assert_eq!((st, h[header::LOCATION].to_str().unwrap()), (StatusCode::SEE_OTHER, "/login"));
        let _ = fs::remove_dir_all(&s.base);
    }

    fn wreq(method: &str, uri: &str, cookie: &str, xrw: bool, body: Vec<u8>) -> Request<Body> {
        let mut b = Request::builder().method(method).uri(uri).header(header::COOKIE, cookie).header(header::CONTENT_LENGTH, body.len());
        if xrw {
            b = b.header("x-requested-with", "slnas");
        }
        b.body(Body::from(body)).unwrap()
    }

    #[tokio::test]
    async fn only_editors_change_storage_folders() {
        let s = site("write", Kind::Storage);
        let root = s.base.join("drive/Media");
        let v = login(&s).await;
        let e = login_as(&s, "editor").await;
        // viewers are refused everywhere
        for (op, q) in [("mkdir", "name=New"), ("upload", "name=a.txt"), ("rename", "name=song.mp3&to=b.mp3"), ("delete", "name=song.mp3")] {
            let (st, ..) = call(&s.app, "192.168.1.5", wreq("POST", &format!("/w/1/{op}?dir=&{q}"), &v, true, b"x".to_vec())).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{op}");
        }
        assert!(root.join("song.mp3").exists() && !root.join("New").exists());
        // no login, and no deliberate-request header (cross-site forms)
        let (st, ..) = call(&s.app, "192.168.1.5", wreq("POST", "/w/1/mkdir?dir=&name=New", "", true, vec![])).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        let (st, ..) = call(&s.app, "192.168.1.5", wreq("POST", "/w/1/mkdir?dir=&name=New", &e, false, vec![])).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        // folders
        let (st, ..) = call(&s.app, "192.168.1.5", wreq("POST", "/w/1/mkdir?dir=Sub&name=Fresh", &e, true, vec![])).await;
        assert_eq!(st, StatusCode::OK);
        assert!(root.join("Sub/Fresh").is_dir());
        let (st, ..) = call(&s.app, "192.168.1.5", wreq("POST", "/w/1/mkdir?dir=Sub&name=Fresh", &e, true, vec![])).await;
        assert_eq!(st, StatusCode::CONFLICT);
        // bad names and paths
        for bad in ["..", ".x", "a%2Fb", "", "..%2F..%2Fx"] {
            let (st, ..) = call(&s.app, "192.168.1.5", wreq("POST", &format!("/w/1/mkdir?dir=&name={bad}"), &e, true, vec![])).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");
        }
        for bad in ["..", "../Private", "escape", "Sub/..", ".hidden"] {
            let (st, ..) = call(&s.app, "192.168.1.5", wreq("POST", &format!("/w/1/mkdir?dir={bad}&name=Z"), &e, true, vec![])).await;
            assert!(st == StatusCode::NOT_FOUND || st == StatusCode::BAD_REQUEST, "{bad} {st}");
        }
        assert!(!s.base.join("drive/Private/Z").exists() && !s.base.join("drive/Z").exists());
        // upload: keeps both, never replaces
        let (st, _, b) = call(&s.app, "192.168.1.5", wreq("PUT", "/w/1/upload?dir=Sub&name=song.mp3", &e, true, b"first".to_vec())).await;
        assert_eq!((st, text(&b)), (StatusCode::OK, "song.mp3".to_string()));
        let (_, _, b) = call(&s.app, "192.168.1.5", wreq("PUT", "/w/1/upload?dir=Sub&name=song.mp3", &e, true, b"second".to_vec())).await;
        assert_eq!(text(&b), "song (2).mp3");
        assert_eq!(fs::read(root.join("Sub/song.mp3")).unwrap(), b"first");
        assert_eq!(fs::read(root.join("Sub/song (2).mp3")).unwrap(), b"second");
        assert_eq!(fs::read(root.join("song.mp3")).unwrap(), b"abc");
        // a body that does not match its announced size is thrown away, with no leftovers
        let mut r = wreq("PUT", "/w/1/upload?dir=Sub&name=short.bin", &e, true, b"12345".to_vec());
        r.headers_mut().insert(header::CONTENT_LENGTH, axum::http::HeaderValue::from_static("99"));
        let (st, ..) = call(&s.app, "192.168.1.5", r).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert!(!root.join("Sub/short.bin").exists());
        assert!(fs::read_dir(root.join("Sub")).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".slnas-upload")));
        // not enough free space
        let mut r = wreq("PUT", "/w/1/upload?dir=Sub&name=huge.bin", &e, true, vec![]);
        r.headers_mut().insert(header::CONTENT_LENGTH, axum::http::HeaderValue::from_static("99999999999999999"));
        let (st, ..) = call(&s.app, "192.168.1.5", r).await;
        assert_eq!(st, StatusCode::INSUFFICIENT_STORAGE);
        // rename never replaces
        let (st, ..) = call(&s.app, "192.168.1.5", wreq("POST", "/w/1/rename?dir=&name=song.mp3&to=Mario.sfc", &e, true, vec![])).await;
        assert_eq!(st, StatusCode::CONFLICT);
        let (st, ..) = call(&s.app, "192.168.1.5", wreq("POST", "/w/1/rename?dir=&name=song.mp3&to=tune.mp3", &e, true, vec![])).await;
        assert_eq!(st, StatusCode::OK);
        assert!(root.join("tune.mp3").exists() && !root.join("song.mp3").exists());
        // delete goes to the hidden trash, which is not browsable
        let (st, ..) = call(&s.app, "192.168.1.5", wreq("POST", "/w/1/delete?dir=&name=tune.mp3", &e, true, vec![])).await;
        assert_eq!(st, StatusCode::OK);
        assert!(!root.join("tune.mp3").exists());
        assert_eq!(crate::fsops::trash_stats(&root).0, 1);
        let (st, ..) = call(&s.app, "192.168.1.5", get("/f/1/.slnas-trash/", &e)).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        for bad in ["..", "Sub/x", ".slnas-trash"] {
            let (st, ..) = call(&s.app, "192.168.1.5", wreq("POST", &format!("/w/1/delete?dir=&name={}", bad.replace('/', "%2F")), &e, true, vec![])).await;
            assert_ne!(st, StatusCode::OK, "{bad}");
        }
        assert!(s.base.join("drive/Private/secret.txt").exists());
        // editors see controls in Storage listings, viewers do not
        let (_, _, b) = call(&s.app, "192.168.1.5", get("/f/1/", &e)).await;
        assert!(text(&b).contains("mg-up") && text(&b).contains("data-act=\"delete\""));
        let (_, _, b) = call(&s.app, "192.168.1.5", get("/f/1/", &v)).await;
        assert!(!text(&b).contains("mg-up") && !text(&b).contains("data-act"));
        let _ = fs::remove_dir_all(&s.base);
    }

    #[tokio::test]
    async fn other_folder_types_are_never_writable() {
        for kind in [Kind::Data, Kind::Video, Kind::Music, Kind::Emulation] {
            let s = site("nowrite", kind);
            let e = login_as(&s, "editor").await;
            let (st, ..) = call(&s.app, "192.168.1.5", wreq("POST", "/w/1/mkdir?dir=&name=New", &e, true, vec![])).await;
            assert_eq!(st, StatusCode::FORBIDDEN);
            let (st, ..) = call(&s.app, "192.168.1.5", wreq("POST", "/w/1/delete?dir=&name=song.mp3", &e, true, vec![])).await;
            assert_eq!(st, StatusCode::FORBIDDEN);
            let (_, _, b) = call(&s.app, "192.168.1.5", get("/f/1/", &e)).await;
            assert!(!text(&b).contains("mg-up"));
            assert!(s.base.join("drive/Media/song.mp3").exists());
            let _ = fs::remove_dir_all(&s.base);
        }
    }

    #[tokio::test]
    async fn writes_from_outside_the_local_network_are_refused() {
        let s = site("wan", Kind::Storage);
        let e = login_as(&s, "editor").await;
        let (st, ..) = call(&s.app, "8.8.8.8", wreq("POST", "/w/1/mkdir?dir=&name=New", &e, true, vec![])).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert!(!s.base.join("drive/Media/New").exists());
        let _ = fs::remove_dir_all(&s.base);
    }

    #[tokio::test]
    async fn setup_page_serves_only_the_public_certificate() {
        let s = site("setup", Kind::Data);
        fs::write(s.base.join("data/ca-cert.pem"), "-----BEGIN CERTIFICATE-----\nPUBLIC\n").unwrap();
        fs::write(s.base.join("data/ca-key.pem"), "SECRET-KEY").unwrap();
        // no login needed, on the portal and on the plain side
        for (app, host) in [(&s.app, "10.0.0.2:8443"), (&super::setup_router(s.portal.clone()), "10.0.0.2:8080")] {
            let req = Request::builder().uri("/setup").header(header::HOST, host).body(Body::empty()).unwrap();
            let (st, _, b) = call(app, "192.168.1.5", req).await;
            assert_eq!(st, StatusCode::OK);
            assert!(text(&b).contains("href=\"/ca.crt\"") && text(&b).contains("https://10.0.0.2:8443/"));
            let (st, h, b) = call(app, "192.168.1.5", get("/ca.crt", "")).await;
            assert_eq!(st, StatusCode::OK);
            assert_eq!(h[header::CONTENT_TYPE], "application/x-x509-ca-cert");
            assert!(text(&b).contains("PUBLIC") && !text(&b).contains("SECRET"));
            let (st, ..) = call(app, "8.8.8.8", get("/ca.crt", "")).await;
            assert_eq!(st, StatusCode::FORBIDDEN);
        }
        // a hostile Host header cannot inject into the page
        let req = Request::builder().uri("/setup").header(header::HOST, "\"><script>x</script>").body(Body::empty()).unwrap();
        let (_, _, b) = call(&s.app, "192.168.1.5", req).await;
        assert!(!text(&b).contains("<script>x"));
        // the plain side exposes nothing else
        let setup = super::setup_router(s.portal.clone());
        for u in ["/f/1/", "/login", "/healthz", "/data/ca-key.pem", "/ca-key.pem"] {
            let (st, ..) = call(&setup, "192.168.1.5", get(u, "")).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "{u}");
        }
        let _ = fs::remove_dir_all(&s.base);
    }

    fn make_clip(ff: &std::path::Path, out: &std::path::Path, vcodec: &str, acodec: &str) {
        let st = std::process::Command::new(ff)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=160x120:rate=10:duration=1", "-f", "lavfi", "-i", "sine=duration=1", "-c:v", vcodec, "-c:a", acodec, "-t", "1"])
            .arg(out)
            .status()
            .unwrap();
        assert!(st.success(), "could not make test clip with {vcodec}/{acodec}");
    }

    #[tokio::test]
    async fn unplayable_videos_are_converted_while_streaming() {
        let Some(ff) = ffmpeg_for_tests() else {
            eprintln!("no ffmpeg on this machine; skipping");
            return;
        };
        let s = site("conv", Kind::Video);
        let media = s.base.join("drive/Media");
        make_clip(&ff, &media.join("odd.mkv"), "mpeg4", "ac3");
        make_clip(&ff, &media.join("fine.mp4"), "libx264", "aac");
        make_clip(&ff, &media.join("quiet.mkv"), "libx264", "ac3");
        let c = login(&s).await;
        let ip = "192.168.1.5";
        // unplayable picture and sound: converted automatically
        let (_, _, b) = call(&s.app, ip, get("/p/1/odd.mkv", &c)).await;
        let page = text(&b);
        assert!(page.contains("SLNAS_CONVERT=\"/t/1/odd.mkv\"") && page.contains("src=\"/t/1/odd.mkv?ss=0\"") && page.contains("id=\"sk\""));
        // fine files play directly, with an offer to convert
        let (_, _, b) = call(&s.app, ip, get("/p/1/fine.mp4", &c)).await;
        let page = text(&b);
        assert!(page.contains("src=\"/f/1/fine.mp4\"") && page.contains("fine.mp4?convert=1") && !page.contains("SLNAS_CONVERT=\""));
        let (_, _, b) = call(&s.app, ip, get("/p/1/fine.mp4?convert=1", &c)).await;
        assert!(text(&b).contains("SLNAS_CONVERT=\""));
        // only the sound is the problem: still converted (picture copied)
        let (_, _, b) = call(&s.app, ip, get("/p/1/quiet.mkv", &c)).await;
        assert!(text(&b).contains("SLNAS_CONVERT=\""));
        // the stream is a real mp4 with AAC sound
        for f in ["odd.mkv", "quiet.mkv"] {
            let (st, h, b) = call(&s.app, ip, get(&format!("/t/1/{f}?ss=0"), &c)).await;
            assert_eq!(st, StatusCode::OK, "{f}");
            assert_eq!(h[header::CONTENT_TYPE], "video/mp4");
            assert!(b.windows(4).any(|w| w == b"ftyp") && b.len() > 1000, "{f}: {} bytes", b.len());
            let out = s.base.join(format!("out-{f}.mp4"));
            fs::write(&out, &b).unwrap();
            let info = String::from_utf8_lossy(&std::process::Command::new(&ff).args(["-hide_banner", "-i"]).arg(&out).output().unwrap().stderr).into_owned();
            let pr = crate::transcode::parse_probe(&info);
            assert_eq!(pr.audio.as_deref(), Some("aac"), "{f}: {info}");
            assert!(pr.video_ok(), "{f}: {info}");
        }
        // seeking
        let (st, _, b) = call(&s.app, ip, get("/t/1/odd.mkv?ss=1", &c)).await;
        assert_eq!(st, StatusCode::OK);
        let _ = b;
        // guards
        let (st, ..) = call(&s.app, ip, get("/t/1/odd.mkv", "")).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        for u in ["/t/1/song.mp3", "/t/1/Sub", "/t/1/..%2FPrivate%2Fsecret.txt", "/t/1/escape/secret.txt", "/t/1/.hidden", "/t/9/odd.mkv"] {
            let (st, ..) = call(&s.app, ip, get(u, &c)).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "{u}");
        }
        // at most two at a time
        let a = s.portal.convert.clone().try_acquire_owned().unwrap();
        let b2 = s.portal.convert.clone().try_acquire_owned().unwrap();
        let (st, ..) = call(&s.app, ip, get("/t/1/odd.mkv", &c)).await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
        drop((a, b2));
        let (st, ..) = call(&s.app, ip, get("/t/1/odd.mkv", &c)).await;
        assert_eq!(st, StatusCode::OK, "slots come back");
        let _ = fs::remove_dir_all(&s.base);
    }

    #[tokio::test]
    async fn closing_the_page_stops_ffmpeg() {
        use futures_util::StreamExt;
        let Some(ff) = ffmpeg_for_tests() else { return };
        let dir = std::env::temp_dir().join(format!("slnas-stop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("long-unique-clip.mkv");
        let st = std::process::Command::new(&ff)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=30:duration=600", "-f", "lavfi", "-i", "sine=duration=600", "-c:v", "mpeg4", "-q:v", "5", "-c:a", "ac3"])
            .arg(&clip)
            .status()
            .unwrap();
        assert!(st.success());
        let sem = Arc::new(tokio::sync::Semaphore::new(1));
        let mut stream = crate::transcode::start(&ff, &clip, 0, false, sem.clone().try_acquire_owned().unwrap()).unwrap();
        let first = stream.next().await.unwrap().unwrap();
        assert!(!first.is_empty());
        let running = |name: &str| std::process::Command::new("pgrep").args(["-f", name]).output().map(|o| !o.stdout.is_empty()).unwrap_or(false);
        assert!(running("long-unique-clip.mkv"), "ffmpeg should be converting");
        assert_eq!(sem.available_permits(), 0);
        drop(stream); // the browser went away
        let mut gone = false;
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            if !running("long-unique-clip.mkv") {
                gone = true;
                break;
            }
        }
        assert!(gone, "ffmpeg must stop when the stream is dropped");
        assert_eq!(sem.available_permits(), 1, "the slot is free again");
        let _ = fs::remove_dir_all(&dir);
    }
}
