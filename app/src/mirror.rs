//! Orchestrates mirroring: checks the drives are really there, plans, applies, and keeps status.
//! The worker thread runs every `interval_secs`, or when asked.

use crate::{
    config::{self, Config, Mirror},
    drives::{self, Drive, DriveError},
    sync,
};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub use config::DEFAULT_MIRROR_PATH as MIRROR_DIR;

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Never,
    Running,
    Ok,
    Warning,
    NeedsApproval,
    /// First sync into a mirror folder that already has files: the user must see and confirm what will happen.
    NeedsConfirm,
    Blocked,
}

/// What the first sync into an existing mirror folder would do (shown before anything is touched).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FirstPreview {
    pub existing: usize,
    pub identical: usize,
    pub replace: usize,
    pub delete: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FirstChoice {
    /// Replace differing files and delete files that are not in the source.
    Continue,
    /// Replace differing files, add new ones, delete nothing.
    KeepExtras,
}

#[derive(Clone, Debug)]
pub struct MirrorStatus {
    pub state: State,
    pub message: String,
    pub last_ok: Option<u64>,
    pub last_attempt: Option<u64>,
    pub copied: usize,
    pub deleted: usize,
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
    /// Number of deletions waiting for approval (only meaningful in NeedsApproval).
    pub pending_deletes: usize,
    pub preview: Option<FirstPreview>,
}

/// One line of the Status tab's recent history.
#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub when: u64,
    pub name: String,
    pub state: State,
    pub message: String,
    pub copied: usize,
    pub deleted: usize,
    pub problems: usize,
}

impl Default for MirrorStatus {
    fn default() -> Self {
        MirrorStatus { state: State::Never, message: "Not synced yet".into(), last_ok: None, last_attempt: None, copied: 0, deleted: 0, skipped: vec![], errors: vec![], pending_deletes: 0, preview: None }
    }
}

/// One transfer or conversion happening in the web portal right now (shown in the Status tab).
#[derive(Clone, Debug)]
pub struct Activity {
    pub id: u64,
    pub kind: &'static str,
    pub who: String,
    pub share: u32,
    pub what: String,
    pub total: u64,
    pub done: Arc<std::sync::atomic::AtomicU64>,
    pub started: u64,
}

/// Registers an activity while alive; the entry disappears when this is dropped (finished, failed or the browser went away).
pub struct ActivityGuard {
    sh: Arc<Shared>,
    id: u64,
    done: Arc<std::sync::atomic::AtomicU64>,
}

impl ActivityGuard {
    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        self.sh.activity.lock().unwrap().retain(|a| a.id != self.id);
    }
}

pub enum Cmd {
    SyncAll,
    SyncOne { id: u32, approve: Option<usize>, first: Option<FirstChoice> },
}

pub struct Shared {
    pub data_dir: PathBuf,
    pub cfg: Mutex<Config>,
    pub accounts: Mutex<crate::accounts::Accounts>,
    pub fails: Mutex<crate::accounts::FailLog>,
    pub status: Mutex<HashMap<u32, MirrorStatus>>,
    pub notice: Mutex<Vec<String>>,
    pub cancel: AtomicBool,
    /// Live numbers for the copy in progress, and which folder it belongs to.
    pub progress: sync::Progress,
    pub running: Mutex<Option<u32>>,
    pub history: Mutex<VecDeque<HistoryEntry>>,
    pub activity: Mutex<Vec<Activity>>,
    /// Drives (by UUID) that are being unmounted: nothing new is started on them.
    pub holds: Mutex<Vec<String>>,
    cmds: Mutex<VecDeque<Cmd>>,
    cv: Condvar,
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl Shared {
    pub fn new(data_dir: PathBuf, cfg: Config) -> Arc<Shared> {
        let (accounts, warn) = crate::accounts::Accounts::load(&data_dir);
        let data_dir2 = data_dir.clone();
        Arc::new(Shared {
            data_dir,
            cfg: Mutex::new(cfg),
            accounts: Mutex::new(accounts),
            fails: Mutex::new(crate::accounts::FailLog::new(&data_dir2)),
            status: Mutex::new(HashMap::new()),
            notice: Mutex::new(warn.into_iter().collect()),
            cancel: AtomicBool::new(false),
            progress: sync::Progress::default(),
            running: Mutex::new(None),
            history: Mutex::new(VecDeque::new()),
            activity: Mutex::new(Vec::new()),
            holds: Mutex::new(Vec::new()),
            cmds: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
        })
    }
    pub fn begin(self: &Arc<Self>, kind: &'static str, who: &str, share: u32, what: &str, total: u64) -> ActivityGuard {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let done = Arc::new(std::sync::atomic::AtomicU64::new(0));
        self.activity.lock().unwrap().push(Activity { id, kind, who: who.to_string(), share, what: what.to_string(), total, done: done.clone(), started: now_secs() });
        ActivityGuard { sh: self.clone(), id, done }
    }
    pub fn send(&self, c: Cmd) {
        self.cmds.lock().unwrap().push_back(c);
        self.cv.notify_all();
    }
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cv.notify_all();
    }
    /// Save the config; on failure tell the user instead of continuing silently.
    pub fn save_cfg(&self, cfg: &Config) {
        if let Err(e) = config::save(&self.data_dir, cfg) {
            self.notice.lock().unwrap().push(format!("Could not save settings: {e}"));
        }
    }
}

fn drive_msg(e: &DriveError, what: &str) -> String {
    match e {
        DriveError::NotMounted(_) => format!("{what} is not connected or not mounted. Mount the drive or update the path; syncing is paused until then."),
        DriveError::MarkerMissing => format!("{what} is connected, but SLNAS did not find its marker file on it (a small hidden file that tells SLNAS this is the right drive). Nothing was synced and nothing was changed. If this is the right drive, add it again as the Mirror Drive in the Drives tab. If you do not recognise this drive, it may have been reformatted or replaced."),
        DriveError::MarkerMismatch => format!("{what} is connected, but its SLNAS marker file is different from the one SLNAS remembers, so it looks like a different drive. Nothing was synced and nothing was changed. If you meant to use this drive, add it again as the Mirror Drive in the Drives tab."),
        other => format!("{what}: {other}"),
    }
}

fn is_ci_fs(fstype: &str) -> bool {
    matches!(fstype, "vfat" | "exfat" | "ntfs" | "ntfs3" | "fuseblk")
}

fn free_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let fr = st.f_frsize as u64;
    Some((st.f_blocks as u64 * fr, st.f_bavail as u64 * fr))
}

pub fn fmt_bytes(b: u64) -> String {
    let f = b as f64;
    if f >= 1e12 { format!("{:.2} TB", f / 1e12) } else if f >= 1e9 { format!("{:.1} GB", f / 1e9) } else if f >= 1e6 { format!("{:.1} MB", f / 1e6) } else { format!("{b} B") }
}

pub fn free_space_of(path: &Path) -> Option<(u64, u64)> {
    free_space(path)
}

struct Gate {
    dest_root: PathBuf,
    src_root: PathBuf,
    mirror_dir: PathBuf,
    ci: bool,
}

/// Every precondition for touching files. Called before planning and again before deleting.
fn gate(cfg: &Config, m: &Mirror, drives: &[Drive]) -> Result<Gate, String> {
    let sd = cfg.sync_drive.as_ref().ok_or("No Mirror Drive is chosen yet. Pick one in the Drives tab.")?;
    if sd.uuid.eq_ignore_ascii_case(&m.src_uuid) {
        return Err("The source folder is on the Mirror Drive itself; refusing to mirror a drive onto itself.".into());
    }
    let dest_root = drives::ensure_ready(drives, &sd.uuid, "", &sd.marker).map_err(|e| drive_msg(&e, "The Mirror Drive"))?;
    let src_root = drives::resolve(drives, &m.src_uuid, &m.src_rel).map_err(|e| drive_msg(&e, "The source folder"))?;
    let rel_base = config::clean_mirror_path(&sd.path).map_err(|e| format!("The mirror folder setting is not valid: {e}"))?;
    let mirror_base = dest_root.join(&rel_base);
    let mirror_dir = mirror_base.join(&m.dest_name);
    let mut walk_p = dest_root.clone();
    for part in rel_base.split('/').chain(std::iter::once(m.dest_name.as_str())) {
        walk_p.push(part);
        if std::fs::symlink_metadata(&walk_p).map(|md| md.file_type().is_symlink()).unwrap_or(false) {
            return Err(format!("{} is a symbolic link; refusing to write through it.", walk_p.display()));
        }
    }
    if mirror_dir.starts_with(&src_root) || src_root.starts_with(&mirror_dir) {
        return Err("Source and destination overlap; refusing.".into());
    }
    let ci = drives::find_drive(drives, &sd.uuid).map(|d| is_ci_fs(&d.fstype)).unwrap_or(false);
    Ok(Gate { dest_root, src_root, mirror_dir, ci })
}

pub fn run_mirror(
    cfg: &Config,
    m: &Mirror,
    approve: Option<usize>,
    first: Option<FirstChoice>,
    get_drives: &dyn Fn() -> Vec<Drive>,
    data_dir: &Path,
    cancel: &AtomicBool,
    prog: &sync::Progress,
) -> MirrorStatus {
    let mut st = MirrorStatus { last_attempt: Some(now_secs()), ..Default::default() };
    let blocked = |mut st: MirrorStatus, msg: String| {
        st.state = State::Blocked;
        st.message = msg;
        st
    };
    let g = match gate(cfg, m, &get_drives()) {
        Ok(g) => g,
        Err(e) => return blocked(st, e),
    };
    let data_abs = std::fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    let opts = sync::Options { case_insensitive: g.ci, restricted_names: g.ci, mtime_window_secs: 2.0, exclude: vec![data_abs], hour_shift: g.ci };
    let plan = sync::build_plan(&g.src_root, &g.mirror_dir, &opts);
    st.skipped = plan.skipped.iter().take(50).cloned().collect();
    if plan.incomplete {
        st.errors = plan.errors.iter().take(20).cloned().collect();
    }
    if plan.src_files == 0 && plan.incomplete && !g.src_root.is_dir() {
        return blocked(st, "The source folder could not be read; nothing was changed.".into());
    }

    if let Some((_, avail)) = free_space(&g.dest_root) {
        let total = free_space(&g.dest_root).map(|t| t.0).unwrap_or(0);
        let reserve = (total / 100).max(64 << 20);
        if plan.bytes_to_copy + reserve > avail {
            return blocked(st, format!("Not enough space on the Mirror Drive: {} to copy, {} free. Nothing was changed.", fmt_bytes(plan.bytes_to_copy), fmt_bytes(avail)));
        }
    }

    // An approval covers only the number of deletions the user was shown, not whatever is planned later.
    let planned_deletes = plan.deletes.len() + plan.conflicts.len();
    // First sync into a mirror folder that already holds files: show exactly what would happen and wait for a choice.
    if !m.first_done && first.is_none() && plan.dst_files > 0 {
        st.state = State::NeedsConfirm;
        st.message = format!("This place on the Mirror Drive already has {} files.", plan.dst_files);
        st.preview = Some(FirstPreview {
            existing: plan.dst_files,
            identical: plan.src_files.saturating_sub(plan.copies.len()),
            replace: plan.replaced,
            delete: planned_deletes,
        });
        return st;
    }
    let keep_extras = first == Some(FirstChoice::KeepExtras);
    if let Some(why) = sync::needs_approval(&plan).filter(|_| !keep_extras) {
        if approve.map_or(true, |n| planned_deletes > n) {
            st.state = State::NeedsApproval;
            st.message = why;
            st.pending_deletes = planned_deletes;
            return st;
        }
    }

    let mut rep = sync::Report::default();
    let destructive = !keep_extras && (!plan.deletes.is_empty() || !plan.conflicts.is_empty());
    if destructive {
        sync::apply_conflicts(&plan, &g.mirror_dir, &mut rep);
    }
    sync::apply_copies(&plan, &g.src_root, &g.mirror_dir, cancel, prog, &mut rep);

    let mut deletes_skipped = None;
    if !plan.deletes.is_empty() && !keep_extras {
        if rep.cancelled {
            deletes_skipped = Some("stopped early");
        } else if !rep.errors.is_empty() {
            deletes_skipped = Some("copy errors occurred");
        } else if plan.incomplete {
            deletes_skipped = Some("some folders could not be read");
        } else if gate(cfg, m, &get_drives()).is_err() {
            deletes_skipped = Some("a drive changed while syncing");
        }
        if deletes_skipped.is_none() {
            sync::apply_deletes(&plan, &g.mirror_dir, cancel, &mut rep);
        }
    }

    st.copied = rep.copied;
    st.deleted = rep.deleted;
    st.errors.extend(rep.errors.iter().cloned());
    if rep.extra_errors > 0 {
        st.errors.push(format!("... and {} more errors", rep.extra_errors));
    }
    if rep.cancelled {
        st.state = State::Never;
        st.message = "Stopped before finishing. Nothing was left half-copied; the rest will be copied next time.".into();
    } else if rep.disk_full {
        st.state = State::Blocked;
        st.message = "The Mirror Drive ran out of space.".into();
    } else if !st.errors.is_empty() || deletes_skipped.is_some() {
        st.state = State::Warning;
        st.message = match deletes_skipped {
            Some(why) => format!("Copied new files, but deletions were skipped ({why}). It will try again next cycle."),
            None => "Finished with problems; see details.".into(),
        };
    } else {
        st.state = State::Ok;
        st.last_ok = Some(now_secs());
        st.message = format!("Up to date. Copied {}, removed {}.", rep.copied, rep.deleted);
        if !st.skipped.is_empty() {
            st.message.push_str(&format!(" {} item(s) skipped.", st.skipped.len()));
        }
    }
    st
}

/// Background loop. Syncs everything shortly after start, then every interval, and on request.
pub fn worker(sh: Arc<Shared>) {
    let mut next = Instant::now() + Duration::from_secs(3);
    loop {
        let mut cmds: Vec<Cmd> = Vec::new();
        {
            let mut q = sh.cmds.lock().unwrap();
            if q.is_empty() && !sh.cancel.load(Ordering::Relaxed) {
                let wait = next.saturating_duration_since(Instant::now());
                if !wait.is_zero() {
                    q = sh.cv.wait_timeout(q, wait).unwrap().0;
                }
            }
            cmds.extend(q.drain(..));
        }
        if sh.cancel.load(Ordering::Relaxed) {
            return;
        }
        let timer = Instant::now() >= next;
        let cfg = sh.cfg.lock().unwrap().clone();
        let mut jobs: Vec<(Mirror, Option<usize>, Option<FirstChoice>)> = Vec::new();
        let mut all = timer && !cfg.paused;
        for c in &cmds {
            match c {
                Cmd::SyncAll => all = true,
                Cmd::SyncOne { id, approve, first } => {
                    if let Some(m) = cfg.mirrors.iter().find(|m| m.id == *id) {
                        jobs.push((m.clone(), *approve, *first));
                    }
                }
            }
        }
        if all {
            for m in cfg.mirrors.iter().filter(|m| m.enabled) {
                if !jobs.iter().any(|(j, _, _)| j.id == m.id) {
                    jobs.push((m.clone(), None, None));
                }
            }
        }
        sh.progress.stop.store(false, Ordering::Relaxed);
        for (m, approve, first) in jobs {
            if sh.cancel.load(Ordering::Relaxed) {
                return;
            }
            if sh.progress.stop.load(Ordering::Relaxed) {
                break;
            }
            {
                let holds = sh.holds.lock().unwrap();
                let mirror_uuid = cfg.sync_drive.as_ref().map(|d| d.uuid.clone()).unwrap_or_default();
                if holds.iter().any(|u| u.eq_ignore_ascii_case(&m.src_uuid) || u.eq_ignore_ascii_case(&mirror_uuid)) {
                    continue;
                }
            }
            sh.progress.reset();
            *sh.running.lock().unwrap() = Some(m.id);
            let prev = sh.status.lock().unwrap().get(&m.id).cloned().unwrap_or_default();
            sh.status.lock().unwrap().insert(m.id, MirrorStatus { state: State::Running, message: "Syncing...".into(), ..prev.clone() });
            let data_dir = sh.data_dir.clone();
            let cfg2 = cfg.clone();
            let m2 = m.clone();
            let sh2 = sh.clone();
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                run_mirror(&cfg2, &m2, approve, first, &drives::list_drives, &data_dir, &sh2.cancel, &sh2.progress)
            }));
            *sh.running.lock().unwrap() = None;
            let mut st = match res {
                Ok(s) => s,
                Err(_) => MirrorStatus { state: State::Warning, message: "Internal error while syncing; please report this.".into(), ..Default::default() },
            };
            if st.last_ok.is_none() {
                st.last_ok = prev.last_ok;
            }
            // First sync finished (or the user chose how to treat what was already there): the preview no longer applies.
            if !m.first_done && matches!(st.state, State::Ok | State::Warning) {
                let mut c = sh.cfg.lock().unwrap();
                if let Some(x) = c.mirrors.iter_mut().find(|x| x.id == m.id) {
                    x.first_done = true;
                }
                sh.save_cfg(&c);
            }
            let still_listed = sh.cfg.lock().unwrap().mirrors.iter().any(|x| x.id == m.id);
            if st.copied + st.deleted > 0 || st.state != prev.state {
                if !matches!(st.state, State::NeedsConfirm) || prev.state != State::NeedsConfirm {
                    let mut h = sh.history.lock().unwrap();
                    h.push_front(HistoryEntry { when: now_secs(), name: m.src_display.clone(), state: st.state.clone(), message: st.message.clone(), copied: st.copied, deleted: st.deleted, problems: st.errors.len() });
                    h.truncate(50);
                }
            }
            if still_listed {
                sh.status.lock().unwrap().insert(m.id, st);
            }
        }
        if timer {
            next = Instant::now() + Duration::from_secs(cfg.interval_secs.max(config::MIN_INTERVAL));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SyncDrive;
    use std::fs;

    fn tmp(n: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("slnas-mir-{n}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        fs::canonicalize(&p).unwrap()
    }
    fn drive(uuid: &str, dev: &str, mp: &Path) -> Drive {
        Drive { uuid: uuid.into(), label: None, dev: dev.into(), fstype: "ext4".into(), mount_point: mp.into(), plain_root: true }
    }
    struct Env {
        src_drive: PathBuf,
        dst_drive: PathBuf,
        cfg: Config,
        data: PathBuf,
    }
    fn env(n: &str) -> Env {
        let src_drive = tmp(&format!("{n}-src"));
        let dst_drive = tmp(&format!("{n}-dst"));
        let data = tmp(&format!("{n}-data"));
        fs::create_dir_all(src_drive.join("Videos")).unwrap();
        let marker = drives::write_marker(&dst_drive).unwrap();
        let cfg = Config {
            sync_drive: Some(SyncDrive { uuid: "DST".into(), label: None, marker, path: MIRROR_DIR.into() }),
            mirrors: vec![Mirror { id: 1, dest_name: "Videos".into(), src_uuid: "SRC".into(), src_rel: "Videos".into(), src_display: "x".into(), enabled: true, first_done: true }],
            ..Config::default()
        };
        Env { src_drive, dst_drive, cfg, data }
    }
    fn go(e: &Env, mounted: &[(&str, &Path)], approve: Option<usize>) -> MirrorStatus {
        let list: Vec<Drive> = mounted.iter().enumerate().map(|(i, (u, p))| drive(u, &format!("/dev/t{i}"), p)).collect();
        run_mirror(&e.cfg, &e.cfg.mirrors[0], approve, None, &move || list.clone(), &e.data, &AtomicBool::new(false), &sync::Progress::default())
    }

    fn stamp(p: &Path, secs: u64) {
        fs::File::options().write(true).open(p).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
    }
    fn go_first(e: &Env, approve: Option<usize>, first: Option<FirstChoice>) -> MirrorStatus {
        let list = vec![drive("SRC", "/dev/t0", &e.src_drive), drive("DST", "/dev/t1", &e.dst_drive)];
        run_mirror(&e.cfg, &e.cfg.mirrors[0], approve, first, &move || list.clone(), &e.data, &AtomicBool::new(false), &sync::Progress::default())
    }
    /// Source: new.mkv, same.mkv, diff.mkv. Mirror folder already holds same.mkv (identical), diff.mkv (older version), extra.txt.
    fn existing_mirror(n: &str) -> Env {
        let mut e = env(n);
        e.cfg.mirrors[0].first_done = false;
        let (s, d) = (e.src_drive.join("Videos"), e.dst_drive.join("slnas-mirror/Videos"));
        fs::create_dir_all(&d).unwrap();
        fs::write(s.join("new.mkv"), "n").unwrap();
        fs::write(s.join("same.mkv"), "s").unwrap();
        fs::write(d.join("same.mkv"), "s").unwrap();
        fs::write(s.join("diff.mkv"), "new version").unwrap();
        fs::write(d.join("diff.mkv"), "old").unwrap();
        fs::write(d.join("extra.txt"), "keep me?").unwrap();
        stamp(&s.join("same.mkv"), 1_000_000);
        stamp(&d.join("same.mkv"), 1_000_000);
        e
    }

    #[test]
    fn first_sync_into_existing_folder_shows_a_preview_and_changes_nothing() {
        let e = existing_mirror("prev");
        let s = go_first(&e, None, None);
        assert_eq!(s.state, State::NeedsConfirm, "{}", s.message);
        assert_eq!(s.preview, Some(FirstPreview { existing: 3, identical: 1, replace: 1, delete: 1 }));
        let d = e.dst_drive.join("slnas-mirror/Videos");
        assert_eq!(fs::read_to_string(d.join("diff.mkv")).unwrap(), "old");
        assert!(d.join("extra.txt").exists() && !d.join("new.mkv").exists());
    }

    #[test]
    fn first_sync_keep_extras_deletes_nothing() {
        let e = existing_mirror("keep");
        let s = go_first(&e, None, Some(FirstChoice::KeepExtras));
        assert_eq!(s.state, State::Ok, "{}", s.message);
        let d = e.dst_drive.join("slnas-mirror/Videos");
        assert!(d.join("extra.txt").exists());
        assert_eq!(fs::read_to_string(d.join("diff.mkv")).unwrap(), "new version");
        assert!(d.join("new.mkv").exists());
    }

    #[test]
    fn first_sync_continue_replaces_and_deletes_as_shown() {
        let e = existing_mirror("cont");
        let s = go_first(&e, Some(1), Some(FirstChoice::Continue));
        assert_eq!(s.state, State::Ok, "{}", s.message);
        let d = e.dst_drive.join("slnas-mirror/Videos");
        assert!(!d.join("extra.txt").exists());
        assert_eq!(fs::read_to_string(d.join("diff.mkv")).unwrap(), "new version");
    }

    #[test]
    fn mirror_folder_can_be_chosen_per_drive() {
        let mut e = env("path");
        e.cfg.sync_drive.as_mut().unwrap().path = "Backups/mirror".into();
        fs::write(e.src_drive.join("Videos/a.mkv"), "aaa").unwrap();
        let both = [("SRC", e.src_drive.as_path()), ("DST", e.dst_drive.as_path())];
        let s = go(&e, &both, None);
        assert_eq!(s.state, State::Ok, "{}", s.message);
        assert!(e.dst_drive.join("Backups/mirror/Videos/a.mkv").exists());
        assert!(!e.dst_drive.join("slnas-mirror").exists());
    }

    #[test]
    fn stop_request_ends_the_run_cleanly() {
        let e = env("stop");
        for i in 0..3 {
            fs::write(e.src_drive.join(format!("Videos/{i}.mkv")), "x").unwrap();
        }
        let prog = sync::Progress::default();
        prog.stop.store(true, Ordering::Relaxed);
        let list = vec![drive("SRC", "/dev/t0", &e.src_drive), drive("DST", "/dev/t1", &e.dst_drive)];
        let s = run_mirror(&e.cfg, &e.cfg.mirrors[0], None, None, &move || list.clone(), &e.data, &AtomicBool::new(false), &prog);
        assert!(s.message.contains("Stopped"), "{}", s.message);
        let left: Vec<_> = fs::read_dir(e.dst_drive.join("slnas-mirror/Videos")).map(|r| r.flatten().collect()).unwrap_or_default();
        assert!(left.is_empty(), "no files, no temp files: {left:?}");
    }

    #[test]
    fn missing_marker_message_says_what_to_do() {
        let e = env("mk");
        fs::remove_file(e.dst_drive.join(".slnas-drive")).unwrap();
        let both = [("SRC", e.src_drive.as_path()), ("DST", e.dst_drive.as_path())];
        let s = go(&e, &both, None);
        assert_eq!(s.state, State::Blocked);
        assert!(s.message.contains("marker file") && s.message.contains("add it again as the Mirror Drive"), "{}", s.message);
    }

    #[test]
    fn happy_path_and_updates() {
        let e = env("ok");
        fs::write(e.src_drive.join("Videos/a.mkv"), "aaa").unwrap();
        let both = [("SRC", e.src_drive.as_path()), ("DST", e.dst_drive.as_path())];
        let s = go(&e, &both, None);
        assert_eq!(s.state, State::Ok, "{}", s.message);
        assert_eq!(fs::read_to_string(e.dst_drive.join("slnas-mirror/Videos/a.mkv")).unwrap(), "aaa");
        fs::remove_file(e.src_drive.join("Videos/a.mkv")).unwrap();
        fs::write(e.src_drive.join("Videos/b.mkv"), "bbb").unwrap();
        let s = go(&e, &both, None);
        assert_eq!(s.state, State::Ok);
        assert!(!e.dst_drive.join("slnas-mirror/Videos/a.mkv").exists());
        assert!(e.dst_drive.join("slnas-mirror/Videos/b.mkv").exists());
    }

    #[test]
    fn unmounted_source_changes_nothing() {
        let e = env("nosrc");
        fs::write(e.src_drive.join("Videos/a.mkv"), "aaa").unwrap();
        let both = [("SRC", e.src_drive.as_path()), ("DST", e.dst_drive.as_path())];
        assert_eq!(go(&e, &both, None).state, State::Ok);
        // source drive disappears: only destination is mounted
        let s = go(&e, &[("DST", e.dst_drive.as_path())], None);
        assert_eq!(s.state, State::Blocked);
        assert!(s.message.contains("not connected"), "{}", s.message);
        assert!(e.dst_drive.join("slnas-mirror/Videos/a.mkv").exists());
    }

    #[test]
    fn emptied_source_folder_needs_approval() {
        let e = env("empty");
        for i in 0..4 {
            fs::write(e.src_drive.join(format!("Videos/{i}.mkv")), "x").unwrap();
        }
        let both = [("SRC", e.src_drive.as_path()), ("DST", e.dst_drive.as_path())];
        assert_eq!(go(&e, &both, None).state, State::Ok);
        for i in 0..4 {
            fs::remove_file(e.src_drive.join(format!("Videos/{i}.mkv"))).unwrap();
        }
        let s = go(&e, &both, None);
        assert_eq!(s.state, State::NeedsApproval);
        assert!(e.dst_drive.join("slnas-mirror/Videos/0.mkv").exists(), "nothing deleted without approval");
        let s = go(&e, &both, Some(100));
        assert_eq!(s.state, State::Ok);
        assert!(!e.dst_drive.join("slnas-mirror/Videos/0.mkv").exists());
    }

    #[test]
    fn approval_covers_only_what_was_shown() {
        let e = env("appr");
        for i in 0..20 {
            fs::write(e.src_drive.join(format!("Videos/{i}.mkv")), "x").unwrap();
        }
        let both = [("SRC", e.src_drive.as_path()), ("DST", e.dst_drive.as_path())];
        assert_eq!(go(&e, &both, None).state, State::Ok);
        for i in 0..20 {
            fs::remove_file(e.src_drive.join(format!("Videos/{i}.mkv"))).unwrap();
        }
        let s = go(&e, &both, None);
        assert_eq!((s.state, s.pending_deletes), (State::NeedsApproval, 20));
        // user approved 5 deletions earlier; 20 are planned now -> asks again, deletes nothing
        assert_eq!(go(&e, &both, Some(5)).state, State::NeedsApproval);
        assert!(e.dst_drive.join("slnas-mirror/Videos/3.mkv").exists());
        assert_eq!(go(&e, &both, Some(20)).state, State::Ok);
    }

    #[test]
    fn drive_vanishing_before_delete_phase_skips_deletes() {
        use std::cell::Cell;
        let e = env("vanish");
        for i in 0..3 {
            fs::write(e.src_drive.join(format!("Videos/{i}")), "x").unwrap();
        }
        let both = [("SRC", e.src_drive.as_path()), ("DST", e.dst_drive.as_path())];
        assert_eq!(go(&e, &both, None).state, State::Ok);
        fs::remove_file(e.src_drive.join("Videos/0")).unwrap();
        fs::write(e.src_drive.join("Videos/new"), "n").unwrap();
        let calls = Cell::new(0);
        let (src, dst) = (e.src_drive.clone(), e.dst_drive.clone());
        let list = move || {
            calls.set(calls.get() + 1);
            let mut v = vec![drive("DST", "/dev/t1", &dst)];
            if calls.get() == 1 {
                v.push(drive("SRC", "/dev/t0", &src)); // present for planning, gone before deleting
            }
            v
        };
        let s = run_mirror(&e.cfg, &e.cfg.mirrors[0], None, None, &list, &e.data, &AtomicBool::new(false), &sync::Progress::default());
        assert_eq!(s.state, State::Warning, "{}", s.message);
        assert!(e.dst_drive.join("slnas-mirror/Videos/new").exists(), "copies still happen");
        assert!(e.dst_drive.join("slnas-mirror/Videos/0").exists(), "deletion must be skipped");
    }

    #[test]
    fn symlinked_mirror_dir_is_refused() {
        let e = env("symdir");
        let elsewhere = tmp("symdir-else");
        fs::create_dir_all(e.dst_drive.join("slnas-mirror")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, e.dst_drive.join("slnas-mirror/Videos")).unwrap();
        fs::write(e.src_drive.join("Videos/a"), "x").unwrap();
        let both = [("SRC", e.src_drive.as_path()), ("DST", e.dst_drive.as_path())];
        let s = go(&e, &both, None);
        assert_eq!(s.state, State::Blocked);
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
    }

    #[test]
    fn dest_marker_problems_block() {
        let e = env("marker");
        fs::write(e.src_drive.join("Videos/a"), "x").unwrap();
        let both = [("SRC", e.src_drive.as_path()), ("DST", e.dst_drive.as_path())];
        fs::remove_file(e.dst_drive.join(".slnas-drive")).unwrap();
        let s = go(&e, &both, None);
        assert_eq!(s.state, State::Blocked);
        assert!(!e.dst_drive.join("slnas-mirror").exists(), "must not write to an unmarked drive");
        fs::write(e.dst_drive.join(".slnas-drive"), "0".repeat(32)).unwrap();
        assert!(go(&e, &both, None).message.contains("different"));
    }

    #[test]
    fn same_drive_and_missing_folder_blocked() {
        let mut e = env("same");
        let both = [("SRC", e.src_drive.as_path()), ("DST", e.dst_drive.as_path())];
        fs::remove_dir_all(e.src_drive.join("Videos")).unwrap();
        let s = go(&e, &both, None);
        assert_eq!(s.state, State::Blocked, "{}", s.message);
        e.cfg.mirrors[0].src_uuid = "DST".into();
        assert!(go(&e, &both, None).message.contains("itself"));
        e.cfg.sync_drive = None;
        assert!(go(&e, &both, None).message.contains("No Mirror Drive"));
    }

    #[test]
    fn app_data_folder_not_mirrored() {
        let e = env("data");
        let data_inside = e.src_drive.join("Videos/slnas-data");
        fs::create_dir_all(&data_inside).unwrap();
        fs::write(data_inside.join("key.pem"), "PRIVATE").unwrap();
        fs::write(e.src_drive.join("Videos/a"), "x").unwrap();
        let e2 = Env { data: data_inside.clone(), ..e };
        let both = [("SRC", e2.src_drive.as_path()), ("DST", e2.dst_drive.as_path())];
        assert_eq!(go(&e2, &both, None).state, State::Ok);
        assert!(!e2.dst_drive.join("slnas-mirror/Videos/slnas-data").exists());
    }

    #[test]
    fn no_space_blocks() {
        // pretend the copy is bigger than the free space by faking a huge sparse file
        let e = env("space");
        let f = fs::File::create(e.src_drive.join("Videos/huge")).unwrap();
        f.set_len(1 << 50).unwrap();
        let both = [("SRC", e.src_drive.as_path()), ("DST", e.dst_drive.as_path())];
        let s = go(&e, &both, None);
        assert_eq!(s.state, State::Blocked, "{}", s.message);
        assert!(s.message.contains("Not enough space"));
    }
}
