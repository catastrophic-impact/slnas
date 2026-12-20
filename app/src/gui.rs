//! The admin window (egui, dark). Admin happens here only; remote browsers never administer.

use crate::{
    accounts::Role,
    config::{self, Config, Kind, Mirror, Share, SyncDrive},
    drives::{self, Drive},
    web,
    mirror::{self, fmt_bytes, Cmd, FirstChoice, MirrorStatus, Shared, State},
};
use eframe::egui::{self, Color32, RichText};
use std::{
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc, Mutex},
    time::{Duration, Instant},
};

const BG: Color32 = Color32::from_rgb(15, 18, 24);
const PANEL: Color32 = Color32::from_rgb(23, 28, 38);
const LINE: Color32 = Color32::from_rgb(38, 45, 59);
const TEXT: Color32 = Color32::from_rgb(230, 233, 240);
const MUTED: Color32 = Color32::from_rgb(139, 148, 167);
const ACCENT: Color32 = Color32::from_rgb(91, 156, 255);
const OK: Color32 = Color32::from_rgb(76, 195, 138);
const WARN: Color32 = Color32::from_rgb(240, 180, 70);
const BAD: Color32 = Color32::from_rgb(235, 98, 98);

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Mirror,
    Status,
    Sharing,
    Drives,
    Accounts,
    Firewall,
    Logs,
    About,
}

enum Action {
    SyncAll,
    SyncOne(u32, Option<usize>, Option<FirstChoice>),
    StopSync,
    Mount(String),
    Unmount(Drive),
    SetMirrorPath(String),
    ConfirmReuse(Drive),
    QuitRequest,
    TogglePause,
    SetInterval(u64),
    ToggleEnabled(u32),
    AskRemove(u32),
    Remove(u32),
    UseDrive(Drive),
    ConfirmUseDrive(Drive),
    ReMark,
    OpenPicker(Purpose),
    PickFolder(PathBuf),
    Quit,
}

/// What the folder picker is choosing a folder for.
#[derive(Clone, Copy, PartialEq)]
enum Purpose {
    Mirror,
    Share(Kind),
}

struct Picker {
    dir: PathBuf,
    show_hidden: bool,
    purpose: Purpose,
}

pub struct App {
    sh: Arc<Shared>,
    web: Result<String, String>,
    fatal: Option<String>,
    tab: Tab,
    drives: Vec<Drive>,
    drives_at: Instant,
    picker: Option<Picker>,
    confirm_remove: Option<u32>,
    confirm_drive: Option<Drive>,
    msg: Option<String>,
    share_kind: Kind,
    fw: Vec<crate::firewall::Found>,
    fw_at: Option<Instant>,
    acc_name: String,
    acc_role: Role,
    acc_typed: String,
    /// Password text boxes per account (unsaved edits), and which are shown in clear.
    acc_edit: std::collections::HashMap<String, String>,
    acc_reveal: std::collections::HashSet<String>,
    acc_confirm_del: Option<String>,
    /// Trash size per Storage share (refreshed every few seconds), and which one is asking to be emptied.
    trash: std::collections::HashMap<u32, (Instant, usize, u64)>,
    trash_confirm: Option<u32>,
    cert_confirm: bool,
    /// The chosen drive already has an SLNAS marker (used before): ask before reusing it.
    confirm_reuse: Option<Drive>,
    quit_dialog: bool,
    /// Quit as soon as no sync is running.
    quit_pending: bool,
    unmount: Option<UnmountJob>,
    /// Unsaved text of the mirror folder box in the Drives tab.
    path_edit: Option<String>,
}

/// A safe-unmount in progress: first wait for whatever is using the drive, then unmount, then report.
struct UnmountJob {
    drive: Drive,
    name: String,
    started: bool,
    result: Arc<Mutex<Option<Result<String, String>>>>,
}

pub fn run(sh: Arc<Shared>, web: Result<String, String>, fatal: Option<String>) -> eframe::Result {
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([960.0, 680.0]).with_min_inner_size([720.0, 480.0]).with_title("SLNAS"),
        ..Default::default()
    };
    eframe::run_native(
        "SLNAS",
        opts,
        Box::new(move |cc| {
            setup_style(&cc.egui_ctx);
            Ok(Box::new(App {
                sh,
                web,
                fatal,
                tab: Tab::Mirror,
                drives: drives::list_drives(),
                drives_at: Instant::now(),
                picker: None,
                confirm_remove: None,
                confirm_drive: None,
                msg: None,
                share_kind: Kind::Data,
                fw: vec![],
                fw_at: None,
                acc_name: String::new(),
                acc_role: Role::Viewer,
                acc_typed: String::new(),
                acc_edit: Default::default(),
                acc_reveal: Default::default(),
                acc_confirm_del: None,
                trash: Default::default(),
                trash_confirm: None,
                cert_confirm: false,
                confirm_reuse: None,
                quit_dialog: false,
                quit_pending: false,
                unmount: None,
                path_edit: None,
            }))
        }),
    )
}

fn setup_style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = PANEL;
    v.extreme_bg_color = Color32::from_rgb(12, 15, 20);
    v.faint_bg_color = PANEL;
    v.override_text_color = Some(TEXT);
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = Color32::from_rgb(40, 84, 150);
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, LINE);
    v.widgets.inactive.bg_fill = Color32::from_rgb(33, 40, 54);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(33, 40, 54);
    v.widgets.hovered.bg_fill = Color32::from_rgb(45, 56, 76);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(45, 56, 76);
    v.widgets.active.bg_fill = Color32::from_rgb(55, 86, 140);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(55, 86, 140);
    ctx.set_visuals(v);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(10.0, 8.0);
        s.spacing.button_padding = egui::vec2(12.0, 6.0);
    });
}

fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(egui::Stroke::new(1.0, LINE))
        .corner_radius(10)
        .inner_margin(14)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

fn ago(t: Option<u64>) -> String {
    match t {
        None => "never".into(),
        Some(t) => {
            let d = mirror::now_secs().saturating_sub(t);
            if d < 60 { "just now".into() } else if d < 3600 { format!("{} min ago", d / 60) } else if d < 86400 { format!("{} h ago", d / 3600) } else { format!("{} days ago", d / 86400) }
        }
    }
}

/// "2026-12-20 10:04:12" in UTC (days-to-date conversion after H. Hinnant).
fn utc(ts: u64) -> String {
    let (days, secs) = ((ts / 86400) as i64, ts % 86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", secs / 3600, secs % 3600 / 60, secs % 60)
}

fn state_color(s: &State) -> Color32 {
    match s {
        State::Ok => OK,
        State::Running => ACCENT,
        State::Warning | State::NeedsApproval | State::NeedsConfirm => WARN,
        State::Blocked => BAD,
        State::Never => MUTED,
    }
}

fn state_name(s: &State) -> &'static str {
    match s {
        State::Ok => "Up to date",
        State::Running => "Syncing",
        State::Warning => "Problems",
        State::NeedsApproval => "Needs your approval",
        State::NeedsConfirm => "Needs your choice",
        State::Blocked => "Not syncing",
        State::Never => "Waiting",
    }
}

/// What a user should know before copying onto this kind of file system (empty when nothing special).
fn fs_warning(fstype: &str) -> String {
    match fstype {
        "vfat" => "\n\nThis drive is FAT32. FAT32 cannot hold any single file bigger than 4 GB: such files will fail to copy and will be listed as problems. It also does not keep Linux file permissions or owners, so copies are plain copies. Formatting the drive as exFAT or ext4 avoids the size limit (formatting erases it).".to_string(),
        "exfat" | "ntfs" | "ntfs3" | "fuseblk" => "\n\nThis drive does not keep Linux file permissions or owners, and some file names that Linux allows (for example with a colon or a trailing space) are not allowed on it. Such files are skipped and listed as problems; copies are otherwise plain copies.".to_string(),
        _ => String::new(),
    }
}

fn is_usable_dest(d: &Drive) -> bool {
    d.plain_root && d.mount_point != Path::new("/") && !config::is_system_path(&d.mount_point)
}

impl App {
    fn apply(&mut self, ctx: &egui::Context, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::SyncAll => self.sh.send(Cmd::SyncAll),
                Action::SyncOne(id, ap, first) => self.sh.send(Cmd::SyncOne { id, approve: ap, first }),
                Action::StopSync => self.sh.progress.stop.store(true, Ordering::Relaxed),
                Action::QuitRequest => {
                    if self.sh.running.lock().unwrap().is_some() {
                        self.quit_dialog = true;
                    } else {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                Action::Mount(uuid) => self.start_mount(uuid),
                Action::Unmount(d) => {
                    let name = d.label.clone().unwrap_or_else(|| d.mount_point.display().to_string());
                    self.sh.holds.lock().unwrap().push(d.uuid.clone());
                    self.unmount = Some(UnmountJob { drive: d, name, started: false, result: Arc::new(Mutex::new(None)) });
                }
                Action::SetMirrorPath(raw) => self.set_mirror_path(&raw),
                Action::ConfirmReuse(d) => self.set_sync_drive(d),
                Action::TogglePause => {
                    let mut c = self.sh.cfg.lock().unwrap();
                    c.paused = !c.paused;
                    self.sh.save_cfg(&c);
                }
                Action::SetInterval(s) => {
                    let mut c = self.sh.cfg.lock().unwrap();
                    c.interval_secs = s.max(config::MIN_INTERVAL);
                    self.sh.save_cfg(&c);
                }
                Action::ToggleEnabled(id) => {
                    let mut c = self.sh.cfg.lock().unwrap();
                    if let Some(m) = c.mirrors.iter_mut().find(|m| m.id == id) {
                        m.enabled = !m.enabled;
                        if !m.enabled && *self.sh.running.lock().unwrap() == Some(id) {
                            self.sh.progress.stop.store(true, Ordering::Relaxed);
                        }
                    }
                    self.sh.save_cfg(&c);
                }
                Action::AskRemove(id) => self.confirm_remove = Some(id),
                Action::Remove(id) => {
                    if *self.sh.running.lock().unwrap() == Some(id) {
                        self.sh.progress.stop.store(true, Ordering::Relaxed);
                    }
                    let mut c = self.sh.cfg.lock().unwrap();
                    c.mirrors.retain(|m| m.id != id);
                    self.sh.save_cfg(&c);
                    self.sh.status.lock().unwrap().remove(&id);
                }
                Action::UseDrive(d) => {
                    let has_other = self.sh.cfg.lock().unwrap().sync_drive.as_ref().map_or(false, |s| !s.uuid.eq_ignore_ascii_case(&d.uuid));
                    if has_other {
                        self.confirm_drive = Some(d);
                    } else {
                        self.check_marker_then_set(d);
                    }
                }
                Action::ConfirmUseDrive(d) => self.check_marker_then_set(d),
                Action::ReMark => {
                    let sd = self.sh.cfg.lock().unwrap().sync_drive.clone();
                    if let Some(sd) = sd {
                        if let Some(d) = drives::list_drives().into_iter().find(|d| d.uuid.eq_ignore_ascii_case(&sd.uuid) && d.plain_root) {
                            self.set_sync_drive(d);
                        } else {
                            self.msg = Some("The Mirror Drive is not mounted right now.".into());
                        }
                    }
                }
                Action::OpenPicker(purpose) => {
                    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(|| PathBuf::from("/"));
                    self.picker = Some(Picker { dir: home, show_hidden: false, purpose });
                }
                Action::PickFolder(p) => match self.picker.as_ref().map(|k| k.purpose) {
                    Some(Purpose::Share(kind)) => self.add_share(&p, kind),
                    _ => self.add_folder(&p),
                },
                Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            }
        }
    }

    /// A drive that already carries an SLNAS marker was used before (maybe by an earlier install): ask first, never overwrite it.
    fn check_marker_then_set(&mut self, d: Drive) {
        let known = self.sh.cfg.lock().unwrap().sync_drive.as_ref().and_then(|s| if s.uuid.eq_ignore_ascii_case(&d.uuid) { Some(s.marker.clone()) } else { None });
        let existing = std::fs::canonicalize(&d.mount_point).ok().and_then(|r| drives::read_marker(&r).ok().flatten());
        match (existing, known) {
            (Some(m), Some(k)) if m == k => self.set_sync_drive(d),
            (Some(_), _) => self.confirm_reuse = Some(d),
            (None, _) => self.set_sync_drive(d),
        }
    }

    fn set_mirror_path(&mut self, raw: &str) {
        if self.sh.running.lock().unwrap().is_some() {
            self.msg = Some("A sync is running. Wait until it has finished (or stop it on the Status tab), then change the folder.".into());
            return;
        }
        match config::clean_mirror_path(raw) {
            Ok(path) => {
                let mut c = self.sh.cfg.lock().unwrap();
                let Some(sd) = c.sync_drive.as_mut() else { return };
                if sd.path == path {
                    self.path_edit = None;
                    return;
                }
                sd.path = path.clone();
                for m in c.mirrors.iter_mut() {
                    m.first_done = false;
                }
                self.sh.save_cfg(&c);
                drop(c);
                self.path_edit = None;
                self.msg = Some(format!("Copies will now go into \"{path}\" on the Mirror Drive. Copies already in the old folder are not touched or moved. If the new folder already has files, you will be shown what would change before anything is copied."));
                self.sh.send(Cmd::SyncAll);
            }
            Err(e) => self.msg = Some(e),
        }
    }

    fn start_mount(&mut self, uuid: String) {
        let sh = self.sh.clone();
        std::thread::spawn(move || {
            let text = match drives::mount(&uuid) {
                Err(e) => format!("Could not mount the drive: {e}"),
                Ok(done) => {
                    let sd = sh.cfg.lock().unwrap().sync_drive.clone().filter(|s| s.uuid.eq_ignore_ascii_case(&uuid));
                    match sd {
                        None => format!("Mounted. {done}"),
                        Some(sd) => {
                            let found = drives::list_drives().into_iter().find(|d| d.uuid.eq_ignore_ascii_case(&uuid));
                            let marker = found.as_ref().and_then(|d| std::fs::canonicalize(&d.mount_point).ok()).and_then(|r| drives::read_marker(&r).ok().flatten());
                            match marker {
                                Some(m) if m == sd.marker => {
                                    sh.send(Cmd::SyncAll);
                                    format!("Mounted and checked: this is your Mirror Drive. {done}")
                                }
                                Some(_) => "The drive is mounted, but its SLNAS marker file is different from the one SLNAS remembers, so it looks like a different drive. Nothing will be synced to it. If you meant to use it, add it again as the Mirror Drive in the Drives tab.".to_string(),
                                None => "The drive is mounted, but SLNAS did not find its marker file on it, so nothing will be synced to it. If this is the right drive, add it again as the Mirror Drive in the Drives tab.".to_string(),
                            }
                        }
                    }
                }
            };
            sh.notice.lock().unwrap().push(text);
        });
    }

    /// Everything that currently stops a drive from being unmounted, in plain words. Empty means it is safe to start.
    fn unmount_blockers(&self, d: &Drive) -> Vec<String> {
        let cfg = self.sh.cfg.lock().unwrap().clone();
        let mut out = vec![];
        if let Some(id) = *self.sh.running.lock().unwrap() {
            if let Some(m) = cfg.mirrors.iter().find(|m| m.id == id) {
                let mirror_uuid = cfg.sync_drive.as_ref().map(|s| s.uuid.clone()).unwrap_or_default();
                if m.src_uuid.eq_ignore_ascii_case(&d.uuid) || mirror_uuid.eq_ignore_ascii_case(&d.uuid) {
                    let p = &self.sh.progress;
                    let name = p.cur_name.lock().unwrap().clone();
                    out.push(format!(
                        "A sync of {} is finishing the file it is copying{} ({} of {}). It stops right after this file and leaves nothing half-copied.",
                        m.src_display,
                        if name.is_empty() { String::new() } else { format!(": {name}") },
                        fmt_bytes(p.cur_done.load(Ordering::Relaxed)),
                        fmt_bytes(p.cur_size.load(Ordering::Relaxed)),
                    ));
                }
            }
        }
        for a in self.sh.activity.lock().unwrap().iter() {
            if let Some(sh) = cfg.shares.iter().find(|s| s.id == a.share && s.uuid.eq_ignore_ascii_case(&d.uuid)) {
                let done = a.done.load(Ordering::Relaxed);
                let pct = if a.total > 0 { format!(" ({}%)", (done * 100 / a.total).min(100)) } else { String::new() };
                out.push(format!("{} is using the shared folder \"{}\": {} {}{}. It has to finish or be closed in their browser first.", if a.who.is_empty() { "Someone" } else { &a.who }, sh.name, a.kind.to_lowercase(), a.what, pct));
            }
        }
        out
    }

    fn unmount_dialog(&mut self, ctx: &egui::Context) {
        let Some(job) = self.unmount.as_ref() else { return };
        let uuid = job.drive.uuid.clone();
        let name = job.name.clone();
        let done = job.result.lock().unwrap().clone();
        let mut close = false;
        if done.is_none() && !job.started {
            let blockers = self.unmount_blockers(&job.drive.clone());
            if blockers.is_empty() {
                let drive = job.drive.clone();
                let res = job.result.clone();
                if let Some(j) = self.unmount.as_mut() {
                    j.started = true;
                }
                std::thread::spawn(move || {
                    let r = drives::unmount(&drive);
                    *res.lock().unwrap() = Some(r);
                });
            } else {
                // make sure a running sync on this drive ends after its current file
                self.sh.progress.stop.store(true, Ordering::Relaxed);
            }
        }
        let started = self.unmount.as_ref().map_or(false, |j| j.started);
        let blockers = if started || done.is_some() { vec![] } else { self.unmount_blockers(&self.unmount.as_ref().unwrap().drive.clone()) };
        egui::Window::new(format!("Safe unmount: {name}")).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_max_width(460.0);
            match &done {
                Some(Ok(t)) => {
                    ui.colored_label(OK, "It is now safe to unplug this drive.");
                    ui.label(RichText::new(t).color(MUTED));
                    ui.label(RichText::new("Syncing and sharing from it resume when you plug it in and mount it again.").color(MUTED));
                }
                Some(Err(e)) => {
                    ui.colored_label(BAD, "The drive was NOT unmounted. Do not unplug it yet.");
                    ui.label(e);
                }
                None if started => {
                    ui.colored_label(WARN, "Finishing writes to the drive. Do not unplug it yet; this message changes when it is safe.");
                    ui.add(egui::ProgressBar::new(0.0).animate(true));
                }
                None => {
                    ui.colored_label(WARN, "Waiting before unmounting. Do not unplug the drive yet.");
                    for b in &blockers {
                        ui.label(format!("- {b}"));
                    }
                    ui.label(RichText::new("No new syncs start on this drive while you wait.").color(MUTED));
                }
            }
            if done.is_some() {
                if ui.button("OK").clicked() {
                    close = true;
                }
            } else if !started && ui.button("Cancel").clicked() {
                close = true;
            }
        });
        if close {
            self.sh.holds.lock().unwrap().retain(|u| !u.eq_ignore_ascii_case(&uuid));
            self.unmount = None;
            self.drives = drives::list_drives();
        }
    }

    fn set_sync_drive(&mut self, d: Drive) {
        let root = match std::fs::canonicalize(&d.mount_point) {
            Ok(r) => r,
            Err(e) => {
                self.msg = Some(format!("Cannot open the drive: {e}"));
                return;
            }
        };
        match drives::write_marker(&root) {
            Ok(marker) => {
                let mut c = self.sh.cfg.lock().unwrap();
                let keep = c.sync_drive.as_ref().filter(|s| s.uuid.eq_ignore_ascii_case(&d.uuid)).map(|s| s.path.clone());
                c.sync_drive = Some(SyncDrive { uuid: d.uuid.clone(), label: d.label.clone(), marker, path: keep.unwrap_or_else(|| config::DEFAULT_MIRROR_PATH.to_string()) });
                for m in c.mirrors.iter_mut() {
                    m.first_done = false;
                }
                self.sh.save_cfg(&c);
                drop(c);
                let mut text = format!("{} is now the Mirror Drive.", d.label.clone().unwrap_or(d.uuid.clone()));
                text.push_str(&fs_warning(&d.fstype));
                self.msg = Some(text);
                self.sh.send(Cmd::SyncAll);
            }
            Err(e) => {
                self.msg = Some(format!(
                    "Could not write the marker file on this drive ({e}). The drive may be read-only or owned by another user. Fix the permissions (for example: sudo chown $USER \"{}\") and try again.",
                    root.display()
                ));
            }
        }
    }

    fn add_share(&mut self, path: &Path, kind: Kind) {
        let (drive, rel) = match drives::owner_of(path) {
            Ok(x) => x,
            Err(e) => {
                self.msg = Some(e);
                return;
            }
        };
        let mut c = self.sh.cfg.lock().unwrap();
        match config::new_share(&c, &self.sh.data_dir, path, &drive, &rel, kind) {
            Ok(sh) => {
                c.shares.push(sh);
                self.sh.save_cfg(&c);
                drop(c);
                self.picker = None;
            }
            Err(e) => self.msg = Some(e),
        }
    }

    fn add_folder(&mut self, path: &Path) {
        let (drive, rel) = match drives::owner_of(path) {
            Ok(x) => x,
            Err(e) => {
                self.msg = Some(e);
                return;
            }
        };
        let mut c = self.sh.cfg.lock().unwrap();
        match config::new_mirror(&c, path, &drive, &rel) {
            Ok(m) => {
                let id = m.id;
                c.mirrors.push(m);
                self.sh.save_cfg(&c);
                drop(c);
                self.sh.send(Cmd::SyncOne { id, approve: None, first: None });
                self.picker = None;
            }
            Err(e) => self.msg = Some(e),
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("SLNAS").size(26.0).strong().color(ACCENT));
            ui.label(RichText::new("home storage mirror").color(MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("Quit").color(Color32::WHITE)).fill(Color32::from_rgb(150, 55, 55))).on_hover_text("Stops syncing and the web portal").clicked() {
                    acts.push(Action::QuitRequest);
                }
                if let Some(ip) = web::local_ip() {
                    if !web::is_local_network(ip) {
                        ui.colored_label(BAD, "This computer has a public network address. Do not expose the portal to the internet.");
                    }
                }
                match &self.web {
                    Ok(url) => {
                        ui.label(RichText::new(url).color(OK));
                        ui.label(RichText::new("Web portal:").color(MUTED));
                    }
                    Err(e) => {
                        ui.label(RichText::new(format!("Web portal off: {e}")).color(BAD));
                    }
                }
            });
        });
    }

    fn mirror_tab(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        let cfg: Config = self.sh.cfg.lock().unwrap().clone();
        let status = self.sh.status.lock().unwrap().clone();

        card(ui, |ui| {
            ui.label(RichText::new("Mirror Drive").strong());
            match &cfg.sync_drive {
                None => {
                    ui.colored_label(WARN, "No Mirror Drive chosen yet. Open the Drives tab and pick the drive that should hold the mirror.");
                }
                Some(sd) => {
                    let name = sd.label.clone().unwrap_or_else(|| sd.uuid.clone());
                    match self.drives.iter().find(|d| d.uuid.eq_ignore_ascii_case(&sd.uuid) && d.plain_root) {
                        Some(d) => {
                            ui.horizontal(|ui| {
                                ui.colored_label(OK, "Connected");
                                ui.label(format!("{name}  ({})", d.mount_point.display()));
                                if let Some((total, avail)) = mirror::free_space_of(&d.mount_point) {
                                    ui.label(RichText::new(format!("{} free of {}", fmt_bytes(avail), fmt_bytes(total))).color(MUTED));
                                }
                            });
                            if drives::read_marker(&d.mount_point).ok().flatten().is_none() {
                                ui.colored_label(BAD, "Marker file missing on this drive; syncing is blocked.");
                                if ui.button("This is the right drive: re-mark it").clicked() {
                                    acts.push(Action::ReMark);
                                }
                            }
                        }
                        None => {
                            ui.colored_label(BAD, format!("{name} is not mounted or not plugged in. Syncing is paused until it is back; nothing was deleted."));
                            if drives::device_of(&sd.uuid).is_some() {
                                ui.label(RichText::new("The drive is plugged in but not mounted (not opened yet by the system).").color(MUTED));
                                if ui.button("Mount it").on_hover_text("Opens the drive the same way your file manager does. SLNAS then checks that it is the right one.").clicked() {
                                    acts.push(Action::Mount(sd.uuid.clone()));
                                }
                            }
                        }
                    }
                }
            }
        });

        ui.horizontal(|ui| {
            if ui.button("Sync all now").clicked() {
                acts.push(Action::SyncAll);
            }
            if ui.button(if cfg.paused { "Resume automatic sync" } else { "Pause automatic sync" }).clicked() {
                acts.push(Action::TogglePause);
            }
            ui.label(RichText::new("Check every").color(MUTED));
            let mut cur = cfg.interval_secs;
            egui::ComboBox::from_id_salt("interval")
                .selected_text(format!("{} min", cur / 60))
                .show_ui(ui, |ui| {
                    for m in [1u64, 5, 15, 30, 60] {
                        ui.selectable_value(&mut cur, m * 60, format!("{m} min"));
                    }
                });
            if cur != cfg.interval_secs {
                acts.push(Action::SetInterval(cur));
            }
            if cfg.paused {
                ui.colored_label(WARN, "Automatic sync is paused");
            }
        });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Folders to mirror").strong().size(16.0));
            if ui.button("+ Add folder").clicked() {
                acts.push(Action::OpenPicker(Purpose::Mirror));
            }
        });
        if cfg.mirrors.is_empty() {
            ui.label(RichText::new("Nothing is mirrored yet. Add a folder; everything inside it, including new files and subfolders, is picked up automatically.").color(MUTED));
        }
        for m in &cfg.mirrors {
            let st = status.get(&m.id).cloned().unwrap_or_default();
            self.mirror_row(ui, m, &st, cfg.sync_drive.as_ref().map(|d| d.path.as_str()).unwrap_or(mirror::MIRROR_DIR), acts);
        }
    }

    fn mirror_row(&self, ui: &mut egui::Ui, m: &Mirror, st: &MirrorStatus, mirror_path: &str, acts: &mut Vec<Action>) {
        let running_here = *self.sh.running.lock().unwrap() == Some(m.id);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&m.src_display).strong());
                ui.label(RichText::new(format!("→ {}/{}", mirror_path, m.dest_name)).color(MUTED));
            });
            if running_here {
                self.progress_block(ui, acts);
            }
            if st.state == State::NeedsConfirm {
                if let Some(p) = &st.preview {
                    ui.colored_label(WARN, format!("This place on the Mirror Drive already has {} files. If you continue:", p.existing));
                    ui.label(format!("- {} are identical and stay as they are.", p.identical));
                    ui.label(format!("- {} are different and will be replaced by the version from the source.", p.replace));
                    ui.label(format!("- {} are not in the source and will be deleted.", p.delete));
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::new("Continue").fill(Color32::from_rgb(150, 105, 30))).clicked() {
                            acts.push(Action::SyncOne(m.id, Some(p.delete), Some(FirstChoice::Continue)));
                        }
                        if ui.button("Keep extra files").on_hover_text("Replace the different files and add new ones, but delete nothing.").clicked() {
                            acts.push(Action::SyncOne(m.id, None, Some(FirstChoice::KeepExtras)));
                        }
                        ui.label(RichText::new("To cancel, use Remove or the Enabled box.").color(MUTED).small());
                    });
                }
            }
            ui.horizontal_wrapped(|ui| {
                let (name, col) = if m.enabled { (state_name(&st.state), state_color(&st.state)) } else { ("Disabled", MUTED) };
                ui.label(RichText::new(name.to_string()).color(col).strong());
                if !running_here {
                    ui.label(RichText::new(&st.message).color(MUTED));
                }
            });
            ui.label(RichText::new(format!("Last successful sync: {}", ago(st.last_ok))).color(MUTED).small());
            if st.state == State::NeedsApproval {
                ui.colored_label(WARN, format!("{} deletions from the mirror are paused until you approve. If the source drive was unplugged or the folder emptied by mistake, do not approve.", st.pending_deletes));
                if ui.add(egui::Button::new("Approve and sync").fill(Color32::from_rgb(150, 105, 30))).clicked() {
                    acts.push(Action::SyncOne(m.id, Some(st.pending_deletes), None));
                }
            }
            ui.horizontal(|ui| {
                if ui.button("Sync now").clicked() {
                    acts.push(Action::SyncOne(m.id, None, None));
                }
                let mut en = m.enabled;
                if ui.checkbox(&mut en, "Enabled").changed() {
                    acts.push(Action::ToggleEnabled(m.id));
                }
                if ui.button("Remove").on_hover_text("Stops mirroring. Copies already on the Mirror Drive are kept.").clicked() {
                    acts.push(Action::AskRemove(m.id));
                }
            });
            if !st.errors.is_empty() || !st.skipped.is_empty() {
                egui::CollapsingHeader::new(format!("Details ({} problems, {} skipped)", st.errors.len(), st.skipped.len())).id_salt(m.id).show(ui, |ui| {
                    for e in &st.errors {
                        ui.colored_label(BAD, e);
                    }
                    for s in &st.skipped {
                        ui.colored_label(MUTED, s);
                    }
                });
            }
        });
    }

    /// Live numbers of the sync that is running: overall bar, current file bar, and a Stop button.
    fn progress_block(&self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        let p = &self.sh.progress;
        let (ft, fd) = (p.files_total.load(Ordering::Relaxed), p.files_done.load(Ordering::Relaxed));
        let (bt, bd) = (p.bytes_total.load(Ordering::Relaxed), p.bytes_done.load(Ordering::Relaxed));
        let (cs, cd) = (p.cur_size.load(Ordering::Relaxed), p.cur_done.load(Ordering::Relaxed));
        let name = p.cur_name.lock().unwrap().clone();
        let stopping = p.stop.load(Ordering::Relaxed);
        if ft == 0 {
            ui.label(RichText::new("Comparing folders and checking what changed...").color(ACCENT));
            ui.add(egui::ProgressBar::new(0.0).animate(true));
        } else {
            let frac = if bt > 0 { ((bd + cd) as f32 / bt as f32).min(1.0) } else { fd as f32 / ft as f32 };
            ui.label(format!("File {} of {}  ·  {} of {}", (fd + 1).min(ft), ft, fmt_bytes(bd + cd), fmt_bytes(bt)));
            ui.add(egui::ProgressBar::new(frac).show_percentage());
            if !name.is_empty() {
                let cf = if cs > 0 { (cd as f32 / cs as f32).min(1.0) } else { 1.0 };
                ui.label(RichText::new(format!("{name}  ({} of {})", fmt_bytes(cd), fmt_bytes(cs))).color(MUTED).small());
                ui.add(egui::ProgressBar::new(cf).desired_height(6.0));
            }
        }
        if stopping {
            ui.colored_label(WARN, "Stopping after this file. Nothing is left half-copied; the rest will be copied next time.");
        } else if ui.button("Stop after this file").on_hover_text("Finishes the file being copied, then stops. Nothing is left half-copied.").clicked() {
            acts.push(Action::StopSync);
        }
    }

    fn status_tab(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        let cfg: Config = self.sh.cfg.lock().unwrap().clone();
        let status = self.sh.status.lock().unwrap().clone();
        let running = *self.sh.running.lock().unwrap();

        ui.label(RichText::new("Mirroring").strong().size(16.0));
        card(ui, |ui| {
            match running.and_then(|id| cfg.mirrors.iter().find(|m| m.id == id)) {
                Some(m) => {
                    ui.label(RichText::new(format!("Syncing {}", m.src_display)).strong().color(ACCENT));
                    self.progress_block(ui, acts);
                }
                None => {
                    let busy = status.values().filter(|s| s.state == State::NeedsApproval || s.state == State::NeedsConfirm).count();
                    if cfg.mirrors.is_empty() {
                        ui.label(RichText::new("Nothing is mirrored yet.").color(MUTED));
                    } else if cfg.paused {
                        ui.colored_label(WARN, "Automatic sync is paused.");
                    } else {
                        ui.label(format!("Idle. Checking every {} min.", cfg.interval_secs / 60));
                    }
                    if busy > 0 {
                        ui.colored_label(WARN, format!("{busy} folder(s) are waiting for your choice on the Mirror tab."));
                    }
                }
            }
            for m in &cfg.mirrors {
                let st = status.get(&m.id).cloned().unwrap_or_default();
                ui.horizontal_wrapped(|ui| {
                    let (name, col) = if m.enabled { (state_name(&st.state), state_color(&st.state)) } else { ("Disabled", MUTED) };
                    ui.label(RichText::new(name).color(col).strong());
                    ui.label(&m.src_display);
                    ui.label(RichText::new(format!("last good sync {}", ago(st.last_ok))).color(MUTED).small());
                });
            }
        });

        ui.label(RichText::new("Web portal activity").strong().size(16.0));
        card(ui, |ui| {
            let act = self.sh.activity.lock().unwrap().clone();
            let conv = act.iter().filter(|a| a.kind == "Converting video").count();
            ui.label(RichText::new(format!("Video conversions running: {conv} of {}", crate::transcode::MAX_CONVERSIONS)).color(MUTED));
            if act.is_empty() {
                ui.label(RichText::new("Nobody is downloading, streaming or uploading right now.").color(MUTED));
            }
            for a in &act {
                let done = a.done.load(Ordering::Relaxed);
                let share = cfg.shares.iter().find(|s| s.id == a.share).map(|s| s.name.clone()).unwrap_or_default();
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(a.kind).strong());
                    ui.label(format!("{}  ·  {}  ·  {}", a.what, share, if a.who.is_empty() { "unknown".to_string() } else { a.who.clone() }));
                    ui.label(RichText::new(format!("{} so far", fmt_bytes(done))).color(MUTED).small());
                });
                if a.total > 0 {
                    ui.add(egui::ProgressBar::new((done as f32 / a.total as f32).min(1.0)).desired_height(6.0));
                }
            }
        });

        ui.label(RichText::new("Drive space").strong().size(16.0));
        card(ui, |ui| {
            let mut uuids: Vec<(String, String)> = vec![];
            if let Some(sd) = &cfg.sync_drive {
                uuids.push((sd.uuid.clone(), "Mirror Drive".into()));
            }
            for m in &cfg.mirrors {
                uuids.push((m.src_uuid.clone(), format!("Source of {}", m.src_display)));
            }
            for s in &cfg.shares {
                uuids.push((s.uuid.clone(), format!("Shared: {}", s.name)));
            }
            let mut shown: Vec<String> = vec![];
            for (u, why) in uuids {
                if shown.iter().any(|x| x.eq_ignore_ascii_case(&u)) {
                    continue;
                }
                shown.push(u.clone());
                match self.drives.iter().find(|d| d.uuid.eq_ignore_ascii_case(&u) && d.plain_root) {
                    Some(d) => {
                        let name = d.label.clone().unwrap_or_else(|| d.mount_point.display().to_string());
                        if let Some((t, a)) = mirror::free_space_of(&d.mount_point) {
                            let used = t.saturating_sub(a);
                            ui.label(format!("{name}  ({why})"));
                            ui.add(egui::ProgressBar::new(if t > 0 { used as f32 / t as f32 } else { 0.0 }).text(format!("{} used of {}  ·  {} free", fmt_bytes(used), fmt_bytes(t), fmt_bytes(a))));
                        }
                    }
                    None => {
                        ui.horizontal(|ui| {
                            ui.colored_label(BAD, "Not connected");
                            ui.label(why);
                        });
                    }
                }
            }
            if shown.is_empty() {
                ui.label(RichText::new("No drives are in use yet.").color(MUTED));
            }
        });

        ui.label(RichText::new("Recent activity").strong().size(16.0));
        card(ui, |ui| {
            let hist = self.sh.history.lock().unwrap().clone();
            if hist.is_empty() {
                ui.label(RichText::new("Nothing has happened since SLNAS started.").color(MUTED));
            }
            for h in hist.iter().take(20) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(utc(h.when)).monospace().color(MUTED));
                    ui.label(RichText::new(state_name(&h.state)).color(state_color(&h.state)).strong());
                    ui.label(&h.name);
                    ui.label(RichText::new(format!("copied {}, removed {}{}", h.copied, h.deleted, if h.problems > 0 { format!(", {} problems", h.problems) } else { String::new() })).color(MUTED));
                });
            }
            ui.label(RichText::new("This list is kept in memory and starts empty each time SLNAS opens. Times are UTC.").color(MUTED).small());
        });
    }

    fn sharing_tab(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        ui.label(RichText::new("Shared folders").strong().size(16.0));
        ui.label(RichText::new("These are the folders people can open from other computers and phones in the web portal, after signing in. Only the folders listed here are visible; the Mirror Drive and everything else stay private. Anyone using this computer directly needs no login.").color(MUTED));
        card(ui, |ui| {
            ui.label(RichText::new("Add a folder").strong());
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("share_kind").selected_text(self.share_kind.name()).show_ui(ui, |ui| {
                    for k in Kind::ALL {
                        ui.selectable_value(&mut self.share_kind, k, k.name());
                    }
                });
                if ui.button("+ Choose folder").clicked() {
                    acts.push(Action::OpenPicker(Purpose::Share(self.share_kind)));
                }
            });
            ui.label(RichText::new(self.share_kind.blurb()).color(MUTED));
        });

        let cfg: Config = self.sh.cfg.lock().unwrap().clone();
        if cfg.shares.is_empty() {
            ui.label(RichText::new("Nothing is shared yet.").color(MUTED));
        }
        let mut remove: Option<u32> = None;
        let mut retype: Option<(u32, Kind)> = None;
        for sh in &cfg.shares {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&sh.name).strong().size(15.0));
                    let mut k = sh.kind;
                    egui::ComboBox::from_id_salt(("kind", sh.id)).selected_text(k.name()).show_ui(ui, |ui| {
                        for o in Kind::ALL {
                            ui.selectable_value(&mut k, o, o.name());
                        }
                    });
                    if k != sh.kind {
                        retype = Some((sh.id, k));
                    }
                    match drives::resolve(&self.drives, &sh.uuid, &sh.rel) {
                        Ok(_) => { ui.colored_label(OK, "Available"); }
                        Err(_) => {
                            ui.colored_label(BAD, "Not connected");
                            if drives::device_of(&sh.uuid).is_some() && ui.button("Mount drive").on_hover_text("Opens the drive the same way your file manager does.").clicked() {
                                acts.push(Action::Mount(sh.uuid.clone()));
                            }
                        }
                    }
                });
                ui.label(RichText::new(&sh.display).color(MUTED));
                ui.label(RichText::new(sh.kind.blurb()).color(MUTED).small());
                if sh.kind == Kind::Storage {
                    if let Ok(root) = drives::resolve(&self.drives, &sh.uuid, &sh.rel) {
                        let stale = self.trash.get(&sh.id).map(|t| t.0.elapsed() > Duration::from_secs(5)).unwrap_or(true);
                        if stale {
                            let (n, b) = crate::fsops::trash_stats(&root);
                            self.trash.insert(sh.id, (Instant::now(), n, b));
                        }
                        let (_, n, b) = self.trash[&sh.id];
                        ui.horizontal(|ui| {
                            if n == 0 {
                                ui.label(RichText::new("Trash is empty.").color(MUTED));
                            } else if self.trash_confirm == Some(sh.id) {
                                ui.colored_label(WARN, format!("Permanently delete {n} item(s), {}?", crate::mirror::fmt_bytes(b)));
                                if ui.button("Yes, empty the trash").clicked() {
                                    match crate::fsops::empty_trash(&root) {
                                        Ok(()) => self.msg = Some("Trash emptied.".into()),
                                        Err(e) => self.msg = Some(e),
                                    }
                                    self.trash.remove(&sh.id);
                                    self.trash_confirm = None;
                                }
                                if ui.button("Cancel").clicked() {
                                    self.trash_confirm = None;
                                }
                            } else {
                                ui.label(RichText::new(format!("Trash: {n} item(s), {}. Things deleted from the portal wait here.", crate::mirror::fmt_bytes(b))).color(MUTED));
                                if ui.button("Empty trash").clicked() {
                                    self.trash_confirm = Some(sh.id);
                                }
                            }
                        });
                    }
                }
                if ui.button("Stop sharing").on_hover_text("Only stops offering it in the portal. No files are touched.").clicked() {
                    remove = Some(sh.id);
                }
            });
        }
        if remove.is_some() || retype.is_some() {
            let mut c = self.sh.cfg.lock().unwrap();
            if let Some(id) = remove {
                c.shares.retain(|s: &Share| s.id != id);
            }
            if let Some((id, k)) = retype {
                if let Some(s) = c.shares.iter_mut().find(|s| s.id == id) {
                    s.kind = k;
                }
            }
            self.sh.save_cfg(&c);
        }
    }

    fn drives_tab(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        let sd = self.sh.cfg.lock().unwrap().sync_drive.clone();
        ui.label(RichText::new("Drives").strong().size(16.0));
        ui.label(RichText::new("The Mirror Drive holds an automatic copy of the folders you choose to mirror. Pick a drive that is not your main one, ideally an external drive you can unplug. Folders to mirror can live on any drive, including the operating system drive. SLNAS writes a small marker file on the Mirror Drive so it can never mistake it for an empty folder.").color(MUTED));
        ui.label(RichText::new("A mirror is not a backup: if a file is deleted or damaged in the source, the mirror copy follows within minutes. Keep a separate copy of anything important, for example by unplugging the Mirror Drive (use Safe unmount) and keeping it somewhere safe.").color(WARN));
        let mut seen: Vec<String> = vec![];
        let mut hidden = 0;
        let list = self.drives.clone();
        for d in &list {
            if !d.plain_root {
                hidden += 1;
                continue;
            }
            if seen.contains(&d.uuid) {
                continue;
            }
            seen.push(d.uuid.clone());
            let is_os = d.mount_point == Path::new("/");
            let is_sys = !is_os && config::is_system_path(&d.mount_point);
            let is_sync = sd.as_ref().map_or(false, |s| s.uuid.eq_ignore_ascii_case(&d.uuid));
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    let name = match (&d.label, is_os, is_sys) {
                        (_, true, _) => "Operating system drive".to_string(),
                        (Some(l), _, _) => l.clone(),
                        (None, _, true) => "System partition".to_string(),
                        (None, _, _) => "Unnamed drive".to_string(),
                    };
                    ui.label(RichText::new(name).strong().size(15.0));
                    if is_os {
                        ui.colored_label(WARN, "Your computer runs from this drive");
                    } else if is_sys {
                        ui.colored_label(WARN, "Part of the operating system");
                    }
                    match drives::is_external(&d.dev) {
                        Some(true) => { ui.colored_label(MUTED, "External"); }
                        Some(false) => { ui.colored_label(MUTED, "Internal"); }
                        None => {}
                    }
                });
                if let Some((t, a)) = mirror::free_space_of(&d.mount_point) {
                    ui.label(RichText::new(format!("{} free of {}", fmt_bytes(a), fmt_bytes(t))).color(MUTED));
                }
                if is_sync {
                    ui.colored_label(OK, "This is the Mirror Drive");
                    if let Some(sdc) = &sd {
                        let mut edit = self.path_edit.clone().unwrap_or_else(|| sdc.path.clone());
                        ui.horizontal(|ui| {
                            ui.label("Folder for the copies on this drive:");
                            ui.add(egui::TextEdit::singleline(&mut edit).desired_width(220.0));
                            if edit != sdc.path && ui.button("Use this folder").clicked() {
                                acts.push(Action::SetMirrorPath(edit.clone()));
                            }
                        });
                        self.path_edit = if edit == sdc.path { None } else { Some(edit) };
                        ui.label(RichText::new("Changing it starts a fresh copy in the new folder; the old folder is left as it is, which also lets you keep a dated snapshot.").color(MUTED).small());
                    }
                } else if is_os {
                    ui.colored_label(MUTED, "Folders can be mirrored from here, but this drive cannot be the Mirror Drive.");
                } else if !is_usable_dest(d) {
                    ui.colored_label(MUTED, "Part of the operating system: cannot be the Mirror Drive.");
                } else if ui.button("Use as Mirror Drive").clicked() {
                    acts.push(Action::UseDrive(d.clone()));
                }
                if !is_os && !is_sys {
                    if ui.button("Safe unmount").on_hover_text("Stops anything using the drive, finishes writing, and tells you when it is safe to unplug.").clicked() {
                        acts.push(Action::Unmount(d.clone()));
                    }
                }
                let w = fs_warning(&d.fstype);
                if !w.is_empty() {
                    ui.label(RichText::new(w.trim()).color(WARN).small());
                }
                ui.label(RichText::new(format!("Details: {}  ·  {}  ·  ID {}", d.fstype, d.mount_point.display(), d.uuid)).small().color(MUTED));
            });
        }
        // Drives SLNAS already uses (Mirror Drive, shared folders) that are plugged in but not mounted.
        let cfg_now = self.sh.cfg.lock().unwrap().clone();
        let mut known: Vec<(String, String)> = vec![];
        if let Some(s) = &cfg_now.sync_drive {
            known.push((s.uuid.clone(), format!("Mirror Drive {}", s.label.clone().unwrap_or_default())));
        }
        for sh in &cfg_now.shares {
            known.push((sh.uuid.clone(), format!("Drive of the shared folder {}", sh.name)));
        }
        let mut listed: Vec<String> = vec![];
        for (u, why) in known {
            if seen.iter().any(|x| x.eq_ignore_ascii_case(&u)) || listed.iter().any(|x| x.eq_ignore_ascii_case(&u)) {
                continue;
            }
            listed.push(u.clone());
            card(ui, |ui| {
                ui.label(RichText::new(why.trim()).strong());
                if drives::device_of(&u).is_some() {
                    ui.colored_label(WARN, "Plugged in but not mounted.");
                    if ui.button("Mount").on_hover_text("Opens the drive the same way your file manager does. SLNAS then checks that it is the right one.").clicked() {
                        acts.push(Action::Mount(u.clone()));
                    }
                } else {
                    ui.colored_label(BAD, "Not plugged in.");
                }
            });
        }
        if seen.is_empty() && listed.is_empty() {
            ui.colored_label(WARN, "No drives found. External drives must be mounted (opened in your file manager) to appear here.");
        }
        if hidden > 0 {
            ui.label(RichText::new(format!("{hidden} special mounts (bind or subvolume mounts) are not shown because they are not supported yet.")).color(MUTED).small());
        }
    }

    fn accounts_tab(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Accounts").strong().size(16.0));
        card(ui, |ui| {
            ui.label(RichText::new("Accounts are for people using the web portal from other computers and phones. Everything about SLNAS itself is changed only in this window. You choose every password and can see or change it here at any time; there are no password rules.").color(MUTED));
            ui.add_space(4.0);
            ui.label(RichText::new("Viewer").strong());
            ui.label(RichText::new("Can browse, download and play everything that is shared. Cannot change anything.").color(MUTED));
            ui.label(RichText::new("Editor").strong());
            ui.label(RichText::new("Same as Viewer, and can also upload, create folders, rename and delete inside Storage folders. Deleted files go to a trash that only you can empty here.").color(MUTED));
        });

        card(ui, |ui| {
            ui.label(RichText::new("New account").strong());
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.acc_name).hint_text("name").desired_width(160.0));
                egui::ComboBox::from_id_salt("acc_role").selected_text(self.acc_role.name()).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.acc_role, Role::Viewer, "Viewer");
                    ui.selectable_value(&mut self.acc_role, Role::Editor, "Editor");
                });
                ui.add(egui::TextEdit::singleline(&mut self.acc_typed).hint_text("password").desired_width(220.0));
                if ui.button("Create").clicked() {
                    let res = self.sh.accounts.lock().unwrap().add(&self.acc_name, self.acc_role, &self.acc_typed);
                    match res {
                        Ok(()) => {
                            self.acc_name.clear();
                            self.acc_typed.clear();
                        }
                        Err(e) => self.msg = Some(e),
                    }
                }
            });
        });

        let list = self.sh.accounts.lock().unwrap().list.clone();
        if list.is_empty() {
            ui.label(RichText::new("No accounts yet. Without an account nobody can sign in to the portal.").color(MUTED));
        }
        for a in &list {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&a.name).strong().size(15.0));
                    ui.label(RichText::new(a.role.name()).color(MUTED));
                    if a.disabled {
                        let why = if a.fails >= crate::accounts::MAX_FAILS { "Disabled after too many wrong passwords" } else { "Disabled" };
                        ui.colored_label(BAD, why);
                    } else if a.password.is_none() {
                        ui.colored_label(WARN, "No password set: nobody can sign in until you set one");
                    } else {
                        ui.colored_label(OK, "Active");
                    }
                });
                let current = a.password.clone().unwrap_or_default();
                let shown = self.acc_reveal.contains(&a.name);
                let buf = self.acc_edit.entry(a.name.clone()).or_insert_with(|| current.clone());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Password").color(MUTED));
                    ui.add(egui::TextEdit::singleline(buf).password(!shown).desired_width(240.0));
                    if ui.button(if shown { "Hide" } else { "Show" }).clicked() {
                        if shown {
                            self.acc_reveal.remove(&a.name);
                        } else {
                            self.acc_reveal.insert(a.name.clone());
                        }
                    }
                    let changed = *buf != current;
                    if ui.add_enabled(changed && !buf.is_empty(), egui::Button::new("Save password")).clicked() {
                        let r = self.sh.accounts.lock().unwrap().set_password(&a.name, buf);
                        if let Err(e) = r {
                            self.msg = Some(e);
                        }
                    }
                    if changed && ui.button("Undo").clicked() {
                        *buf = current.clone();
                    }
                });
                ui.horizontal(|ui| {
                    let other = if a.role == Role::Viewer { Role::Editor } else { Role::Viewer };
                    if ui.button(format!("Make {}", other.name())).clicked() {
                        self.sh.accounts.lock().unwrap().set_role(&a.name, other);
                    }
                    if ui.button(if a.disabled { "Enable" } else { "Disable" }).clicked() {
                        self.sh.accounts.lock().unwrap().set_disabled(&a.name, !a.disabled);
                    }
                    if ui.button("Delete").clicked() {
                        self.acc_confirm_del = Some(a.name.clone());
                    }
                });
            });
        }
    }

    fn cert_card(&mut self, ui: &mut egui::Ui) {
        let dir = self.sh.data_dir.clone();
        card(ui, |ui| {
            ui.label(RichText::new("Certificate").strong().size(15.0));
            ui.label(RichText::new(format!("Browsers warn about the portal until a device trusts SLNAS's own certificate. Devices can click through the warning, or open http://<this computer>:{}/ once to install the certificate (the Set up this device page). The certificate is only valid for addresses on home and office networks.", web::SETUP_PORT)).color(MUTED));
            match crate::certs::info(&dir) {
                Some(i) => {
                    ui.label(RichText::new(format!("Server certificate expires {} (renewed automatically when less than 30 days remain).", utc(i.leaf_expires).split(' ').next().unwrap_or(""))).color(MUTED));
                    ui.label(RichText::new(format!("Certificate authority (installed on devices) expires {}.", utc(i.ca_expires).split(' ').next().unwrap_or(""))).color(MUTED));
                    ui.label(RichText::new(format!("Covers: {}", i.names.join(", "))).color(MUTED));
                }
                None => {
                    ui.colored_label(WARN, "No certificate yet. Restart SLNAS to create one.");
                }
            }
            if self.cert_confirm {
                ui.colored_label(WARN, "This deletes the certificates. Every device that installed the old one must install the new one. Restart SLNAS afterwards to create new ones.");
                ui.horizontal(|ui| {
                    if ui.button("Yes, reset certificates").clicked() {
                        crate::certs::reset(&dir);
                        self.cert_confirm = false;
                        self.msg = Some("Certificates deleted. Restart SLNAS to create new ones.".into());
                    }
                    if ui.button("Cancel").clicked() {
                        self.cert_confirm = false;
                    }
                });
            } else if ui.button("Reset certificates").clicked() {
                self.cert_confirm = true;
            }
        });
    }

    fn firewall_tab(&mut self, ui: &mut egui::Ui) {
        use crate::firewall::{self, Tool};
        if self.fw_at.map_or(true, |t| t.elapsed() > Duration::from_secs(10)) {
            self.fw = firewall::detect();
            self.fw_at = Some(Instant::now());
        }
        ui.label(RichText::new("Network").strong().size(18.0));
        self.cert_card(ui);
        ui.add_space(6.0);
        ui.label(RichText::new("Firewall").strong().size(16.0));
        ui.label(RichText::new("A firewall on this computer can block other devices from reaching the web portal. SLNAS never changes your firewall and never asks for your password: copy a command below and run it in a terminal. The rule covers port 8443 (the portal) and port 8080 (the optional page that offers the certificate). It only lets computers on your own network in, never the internet.").color(MUTED));
        let ports = [web::PORT, web::SETUP_PORT];
        let subnet = web::local_ip().and_then(firewall::subnet_of);
        card(ui, |ui| {
            ui.label(RichText::new("This computer").strong());
            if self.fw.is_empty() {
                ui.colored_label(MUTED, "No ufw or firewalld found. If you use another firewall, allow TCP ports 8443 (portal) and 8080 (the optional device setup page) from your local network only.");
            }
            for f in &self.fw {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(f.tool.name()).strong());
                    match f.running {
                        Some(true) => ui.colored_label(OK, "installed and running"),
                        Some(false) => ui.colored_label(WARN, "installed, not running (firewall is off)"),
                        None => ui.colored_label(MUTED, "installed (could not check if it is running)"),
                    };
                });
            }
            match &subnet {
                Some(s) => ui.label(RichText::new(format!("Your local network looks like {s}. If other devices use a different range, change it in the commands before running them.")).color(MUTED)),
                None => ui.colored_label(WARN, "Could not work out your local network address. Replace <your-network> in the commands."),
            };
        });
        let net = subnet.unwrap_or_else(|| "<your-network>/24".into());
        let tools: Vec<Tool> = if self.fw.is_empty() { vec![Tool::Ufw, Tool::Firewalld] } else { self.fw.iter().map(|f| f.tool).collect() };
        for t in tools {
            let c = firewall::commands(t, &net, &ports);
            card(ui, |ui| {
                ui.label(RichText::new(format!("Commands for {}", t.name())).strong().size(15.0));
                for (title, cmd) in [("1. Allow the portal from your network", &c.allow), ("2. Turn the firewall on", &c.turn_on), ("Undo: remove the portal rule", &c.remove)] {
                    ui.label(RichText::new(title).color(MUTED));
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(cmd).monospace().color(ACCENT));
                        if ui.button("Copy").clicked() {
                            ui.ctx().copy_text(cmd.clone());
                        }
                    });
                }
                ui.colored_label(WARN, c.warning);
            });
        }
    }

    fn logs_tab(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Failed logins").strong().size(16.0));
        ui.label(RichText::new("Wrong passwords and attempts on disabled or unknown accounts from the web portal, newest first. This list starts empty every time SLNAS starts. Times are UTC. An account is disabled after 5 wrong passwords in a row; re-enable it in the Accounts tab.").color(MUTED));
        let entries = self.sh.fails.lock().unwrap().entries.clone();
        if ui.button("Clear list").clicked() {
            self.sh.fails.lock().unwrap().clear();
        }
        if entries.is_empty() {
            ui.label(RichText::new("No failed logins.").color(MUTED));
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for e in entries.iter().rev() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(utc(e.ts)).monospace().color(MUTED));
                    ui.label(RichText::new(&e.ip).monospace());
                    ui.label(RichText::new(format!("account \"{}\"", e.name)).strong());
                    ui.colored_label(WARN, &e.reason);
                });
            }
        });
    }

    fn about_tab(&self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.label(RichText::new("How it works").strong());
            ui.label("Every few minutes SLNAS compares each chosen folder with its copy on the Mirror Drive and copies only what is new or changed. Files removed from the source are removed from the mirror. If the source drive is missing, or a large share of files would suddenly be deleted, nothing is deleted until you approve.");
            ui.add_space(6.0);
            ui.label(RichText::new("Source and Mirror").strong());
            ui.label("The Source is the folder you copy from. The Mirror is the drive that holds the copies. A mirror is not a backup on its own: unplug the Mirror Drive after a sync (use Safe unmount in the Drives tab) and it becomes one.");
            ui.add_space(6.0);
            ui.label(RichText::new("Starting SLNAS automatically").strong());
            ui.label("SLNAS does not set this up for you (it never writes outside its own folder). Most desktop environments, such as KDE Plasma, GNOME, Xfce, Cinnamon and MATE, can start a program at login: open their settings (often called Startup Applications or Autostart) and add the SLNAS AppImage file there.");
            ui.add_space(6.0);
            ui.label(RichText::new("Where things are stored").strong());
            ui.label(format!("Settings and certificate live next to the app, in: {}", self.sh.data_dir.display()));
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        ctx.request_repaint_after(Duration::from_millis(1000));
        if self.drives_at.elapsed() > Duration::from_secs(3) {
            self.drives = drives::list_drives();
            self.drives_at = Instant::now();
        }
        let mut acts: Vec<Action> = Vec::new();

        if let Some(f) = self.fatal.clone() {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(120.0);
                    ui.label(RichText::new("SLNAS").size(30.0).strong().color(ACCENT));
                    ui.add_space(12.0);
                    ui.colored_label(WARN, f);
                    ui.add_space(16.0);
                    if ui.button("Close").clicked() {
                        acts.push(Action::Quit);
                    }
                });
            });
            self.apply(&ctx, acts);
            return;
        }

        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(8.0);
            self.header(ui, &mut acts);
            ui.add_space(4.0);
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Mirror, "Mirror");
                ui.selectable_value(&mut self.tab, Tab::Status, "Status");
                ui.selectable_value(&mut self.tab, Tab::Sharing, "Sharing");
                ui.selectable_value(&mut self.tab, Tab::Drives, "Drives");
                ui.selectable_value(&mut self.tab, Tab::Accounts, "Accounts");
                ui.selectable_value(&mut self.tab, Tab::Firewall, "Network");
                ui.selectable_value(&mut self.tab, Tab::Logs, "Logs");
                ui.selectable_value(&mut self.tab, Tab::About, "About");
            });
            ui.add_space(4.0);
        });

        let notices: Vec<String> = std::mem::take(&mut *self.sh.notice.lock().unwrap());
        if let Some(n) = notices.into_iter().last() {
            self.msg = Some(n);
        }

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.tab {
                Tab::Mirror => self.mirror_tab(ui, &mut acts),
                Tab::Status => self.status_tab(ui, &mut acts),
                Tab::Sharing => self.sharing_tab(ui, &mut acts),
                Tab::Drives => self.drives_tab(ui, &mut acts),
                Tab::Accounts => self.accounts_tab(ui),
                Tab::Firewall => self.firewall_tab(ui),
                Tab::Logs => self.logs_tab(ui),
                Tab::About => self.about_tab(ui),
            });
        });

        // Dialogs
        if let Some(m) = self.msg.clone() {
            egui::Window::new("Notice").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(&ctx, |ui| {
                ui.set_max_width(420.0);
                ui.label(m);
                if ui.button("OK").clicked() {
                    self.msg = None;
                }
            });
        }
        if let Some(id) = self.confirm_remove {
            egui::Window::new("Remove folder?").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(&ctx, |ui| {
                ui.set_max_width(420.0);
                ui.label("This stops mirroring the folder. The copy already on the Mirror Drive is kept; delete it yourself if you do not want it.");
                if *self.sh.running.lock().unwrap() == Some(id) {
                    let name = self.sh.progress.cur_name.lock().unwrap().clone();
                    ui.colored_label(WARN, format!("A sync of this folder is running right now. It will finish the file it is copying{} and then stop. Nothing is left half-copied.", if name.is_empty() { String::new() } else { format!(" ({name}: {} of {})", fmt_bytes(self.sh.progress.cur_done.load(Ordering::Relaxed)), fmt_bytes(self.sh.progress.cur_size.load(Ordering::Relaxed))) }));
                }
                ui.horizontal(|ui| {
                    if ui.button("Remove").clicked() {
                        acts.push(Action::Remove(id));
                        self.confirm_remove = None;
                    }
                    if ui.button("Cancel").clicked() {
                        self.confirm_remove = None;
                    }
                });
            });
        }
        if let Some(d) = self.confirm_drive.clone() {
            egui::Window::new("Change the Mirror Drive?").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(&ctx, |ui| {
                ui.set_max_width(420.0);
                ui.label("Your folders will be copied in full to the new drive. Copies on the old drive are not touched or deleted.");
                ui.horizontal(|ui| {
                    if ui.button("Use this drive").clicked() {
                        acts.push(Action::ConfirmUseDrive(d.clone()));
                        self.confirm_drive = None;
                    }
                    if ui.button("Cancel").clicked() {
                        self.confirm_drive = None;
                    }
                });
            });
        }
        if let Some(d) = self.confirm_reuse.clone() {
            egui::Window::new("Use this drive again?").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(&ctx, |ui| {
                ui.set_max_width(440.0);
                ui.label(format!("{} was used by SLNAS before (it carries SLNAS's marker file). Use it again as the Mirror Drive?", d.label.clone().unwrap_or_else(|| d.mount_point.display().to_string())));
                ui.label(RichText::new("Nothing on it is deleted just by choosing it. Before the first sync into a folder that already has files, you are shown what would be replaced or deleted.").color(MUTED));
                ui.horizontal(|ui| {
                    if ui.button("Use it again").clicked() {
                        acts.push(Action::ConfirmReuse(d.clone()));
                        self.confirm_reuse = None;
                    }
                    if ui.button("Cancel").clicked() {
                        self.confirm_reuse = None;
                    }
                });
            });
        }
        if self.quit_dialog {
            if self.sh.running.lock().unwrap().is_none() {
                self.quit_dialog = false;
                acts.push(Action::Quit);
            } else {
                egui::Window::new("A sync is running").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(&ctx, |ui| {
                    ui.set_max_width(460.0);
                    let p = &self.sh.progress;
                    let name = p.cur_name.lock().unwrap().clone();
                    ui.label(format!("Copying {}: {} of {}.", if name.is_empty() { "files".to_string() } else { name }, fmt_bytes(p.cur_done.load(Ordering::Relaxed)), fmt_bytes(p.cur_size.load(Ordering::Relaxed))));
                    ui.label(RichText::new("Quitting never leaves a half-written file. Choose how to quit:").color(MUTED));
                    ui.horizontal(|ui| {
                        if ui.button("Wait for the sync to finish, then quit").clicked() {
                            self.quit_pending = true;
                            self.quit_dialog = false;
                        }
                        if ui.button("Stop after this file, then quit").clicked() {
                            p.stop.store(true, Ordering::Relaxed);
                            self.quit_pending = true;
                            self.quit_dialog = false;
                        }
                        if ui.button("Keep running").clicked() {
                            self.quit_dialog = false;
                        }
                    });
                });
            }
        }
        if self.quit_pending {
            if self.sh.running.lock().unwrap().is_none() {
                acts.push(Action::Quit);
            } else {
                egui::Window::new("Quitting").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_BOTTOM, [0.0, -20.0]).show(&ctx, |ui| {
                    let p = &self.sh.progress;
                    ui.label(format!("Finishing the current sync before quitting ({} of {} on this file)...", fmt_bytes(p.cur_done.load(Ordering::Relaxed)), fmt_bytes(p.cur_size.load(Ordering::Relaxed))));
                    if ui.button("Cancel quitting").clicked() {
                        self.quit_pending = false;
                    }
                });
            }
        }
        if self.unmount.is_some() {
            self.unmount_dialog(&ctx);
        }
        if let Some(name) = self.acc_confirm_del.clone() {
            egui::Window::new("Delete this account?").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(&ctx, |ui| {
                ui.set_max_width(420.0);
                ui.label(format!("{name} will no longer be able to sign in. Their files are not touched."));
                ui.horizontal(|ui| {
                    if ui.button("Delete").clicked() {
                        self.sh.accounts.lock().unwrap().delete(&name);
                        self.acc_confirm_del = None;
                    }
                    if ui.button("Cancel").clicked() {
                        self.acc_confirm_del = None;
                    }
                });
            });
        }
        if self.picker.is_some() {
            self.picker_window(&ctx, &mut acts);
        }
        self.apply(&ctx, acts);
    }
}

impl App {
    fn picker_window(&mut self, ctx: &egui::Context, acts: &mut Vec<Action>) {
        let mut close = false;
        let Some(p) = self.picker.as_mut() else { return };
        let dir = p.dir.clone();
        let purpose = p.purpose;
        egui::Window::new(match purpose { Purpose::Mirror => "Choose a folder to mirror".to_string(), Purpose::Share(k) => format!("Choose a folder to share as {}", k.name()) }).collapsible(false).default_size([520.0, 460.0]).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Home").clicked() {
                    if let Some(h) = std::env::var_os("HOME") {
                        p.dir = PathBuf::from(h);
                    }
                }
                if ui.button("Drives (/media, /mnt)").clicked() {
                    let user = std::env::var("USER").unwrap_or_default();
                    let cand = [PathBuf::from("/media").join(&user), PathBuf::from("/run/media").join(&user), PathBuf::from("/mnt"), PathBuf::from("/media")];
                    if let Some(c) = cand.into_iter().find(|c| c.is_dir()) {
                        p.dir = c;
                    }
                }
                if ui.add_enabled(dir.parent().is_some(), egui::Button::new("Up")).clicked() {
                    if let Some(par) = dir.parent() {
                        p.dir = par.to_path_buf();
                    }
                }
                ui.checkbox(&mut p.show_hidden, "Hidden");
            });
            ui.label(RichText::new(dir.display().to_string()).color(ACCENT));
            let mut subs: Vec<PathBuf> = std::fs::read_dir(&dir)
                .map(|rd| rd.flatten().filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false)).map(|e| e.path()).collect())
                .unwrap_or_default();
            subs.sort_by_key(|s| s.file_name().map(|n| n.to_string_lossy().to_lowercase()));
            egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, false]).show(ui, |ui| {
                for s in subs {
                    let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    if !p.show_hidden && name.starts_with('.') {
                        continue;
                    }
                    if ui.selectable_label(false, format!("{name}/")).clicked() {
                        p.dir = s;
                    }
                }
            });
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(match purpose { Purpose::Mirror => "Mirror this folder", Purpose::Share(_) => "Share this folder" }).fill(Color32::from_rgb(40, 84, 150))).clicked() {
                    acts.push(Action::PickFolder(dir.clone()));
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
        });
        if close {
            self.picker = None;
        }
    }
}
