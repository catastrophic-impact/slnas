//! One-way mirror engine: plan first, then apply. Pure filesystem logic (no drive/GUI knowledge).
//! Safety rules: never follow symlinks; never delete when either tree could not be fully read;
//! copy via temp file + atomic rename; verify the source did not change while copying;
//! large or suspicious deletions need explicit approval (see `needs_approval`).

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Mutex,
    },
    time::SystemTime,
};

pub const TMP_PREFIX: &str = ".slnas-tmp-";
const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1",
    "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    File { size: u64, mtime: SystemTime },
    Dir,
    Symlink,
    /// A directory on a different filesystem (another drive mounted inside the tree): never entered.
    Mount,
    Other,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub rel: PathBuf,
    pub kind: Kind,
}

#[derive(Clone, Debug)]
pub struct Options {
    /// Destination filesystem ignores letter case (FAT, exFAT, NTFS).
    pub case_insensitive: bool,
    /// Destination forbids characters/names that Windows filesystems forbid.
    pub restricted_names: bool,
    /// Modification times closer than this many seconds count as equal (FAT stores 2 s).
    pub mtime_window_secs: f64,
    /// Absolute source paths never mirrored (e.g. the app's own data folder).
    pub exclude: Vec<PathBuf>,
    /// Destination may store local time (FAT, exFAT, NTFS): times that differ by exactly 1 or 2 whole hours count as equal.
    pub hour_shift: bool,
}

/// Live numbers about the copy that is running, read by the window. Reset at the start of every run.
#[derive(Default)]
pub struct Progress {
    /// Asked to stop: the file being copied is finished, then the run ends. Never leaves a half-written file.
    pub stop: AtomicBool,
    pub files_total: AtomicUsize,
    pub files_done: AtomicUsize,
    pub bytes_total: AtomicU64,
    pub bytes_done: AtomicU64,
    pub cur_size: AtomicU64,
    pub cur_done: AtomicU64,
    pub cur_name: Mutex<String>,
}

impl Progress {
    pub fn reset(&self) {
        for a in [&self.bytes_total, &self.bytes_done, &self.cur_size, &self.cur_done] {
            a.store(0, Ordering::Relaxed);
        }
        self.files_total.store(0, Ordering::Relaxed);
        self.files_done.store(0, Ordering::Relaxed);
        self.cur_name.lock().unwrap().clear();
    }
}

impl Default for Options {
    fn default() -> Self {
        Options { case_insensitive: false, restricted_names: false, mtime_window_secs: 2.0, exclude: vec![], hour_shift: false }
    }
}

#[derive(Clone, Debug)]
pub struct CopyItem {
    pub rel: PathBuf,
    pub size: u64,
    pub mtime: SystemTime,
}

#[derive(Default, Debug)]
pub struct Plan {
    pub mkdirs: Vec<PathBuf>,
    /// Destination items of the wrong type that must be removed before copying (path, is_dir).
    pub conflicts: Vec<(PathBuf, bool)>,
    pub copies: Vec<CopyItem>,
    /// Destination items missing from the source (path, is_dir).
    pub deletes: Vec<(PathBuf, bool)>,
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
    /// A tree could not be fully read: nothing destructive is planned.
    pub incomplete: bool,
    pub bytes_to_copy: u64,
    /// Files that exist on both sides but differ (they will be replaced).
    pub replaced: usize,
    pub src_files: usize,
    pub dst_files: usize,
}

#[derive(Default, Debug)]
pub struct Report {
    pub copied: usize,
    pub deleted: usize,
    pub bytes: u64,
    pub errors: Vec<String>,
    pub extra_errors: usize,
    pub cancelled: bool,
    pub disk_full: bool,
}

impl Report {
    fn err(&mut self, msg: String) {
        if self.errors.len() < 100 {
            self.errors.push(msg);
        } else {
            self.extra_errors += 1;
        }
    }
}

/// Read a whole tree without following symlinks. Any unreadable directory is reported.
pub fn walk(root: &Path, exclude: &[PathBuf]) -> (Vec<Entry>, Vec<String>) {
    let mut out = Vec::new();
    let mut errs = Vec::new();
    let root_dev = fs::metadata(root).map(|m| m.dev()).ok();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let dir = root.join(&rel);
        let rd = match fs::read_dir(&dir) {
            Ok(r) => r,
            Err(e) => {
                errs.push(format!("cannot read folder {}: {e}", dir.display()));
                continue;
            }
        };
        for ent in rd {
            let ent = match ent {
                Ok(e) => e,
                Err(e) => {
                    errs.push(format!("error listing {}: {e}", dir.display()));
                    continue;
                }
            };
            let path = ent.path();
            if exclude.iter().any(|x| *x == path) {
                continue;
            }
            let rel_child = rel.join(ent.file_name());
            let ft = match ent.file_type() {
                Ok(t) => t,
                Err(e) => {
                    errs.push(format!("cannot inspect {}: {e}", path.display()));
                    continue;
                }
            };
            let kind = if ft.is_symlink() {
                Kind::Symlink
            } else if ft.is_dir() {
                let dev = ent.metadata().map(|m| m.dev()).ok();
                if root_dev.is_some() && dev.is_some() && dev != root_dev {
                    Kind::Mount
                } else {
                    stack.push(rel_child.clone());
                    Kind::Dir
                }
            } else if ft.is_file() {
                match ent.metadata() {
                    Ok(m) => Kind::File { size: m.len(), mtime: m.modified().unwrap_or(SystemTime::UNIX_EPOCH) },
                    Err(e) => {
                        errs.push(format!("cannot inspect {}: {e}", path.display()));
                        continue;
                    }
                }
            } else {
                Kind::Other
            };
            out.push(Entry { rel: rel_child, kind });
        }
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    (out, errs)
}

fn name_problem(rel: &Path, restricted: bool) -> Option<String> {
    for c in rel.components() {
        let Component::Normal(n) = c else { continue };
        if n.as_encoded_bytes().len() > 255 {
            return Some("name is longer than 255 bytes".into());
        }
        let s = n.to_string_lossy();
        if s.starts_with(TMP_PREFIX) {
            return Some("reserved name".into());
        }
        if restricted {
            if s.chars().any(|ch| ch < ' ' || "<>:\"\\|?*".contains(ch)) {
                return Some("name has characters this drive's filesystem does not allow".into());
            }
            if s.ends_with('.') || s.ends_with(' ') {
                return Some("name ends with a dot or space, not allowed on this drive".into());
            }
            let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
            if RESERVED.contains(&stem.as_str()) {
                return Some("reserved Windows name".into());
            }
        }
    }
    None
}

fn key(rel: &Path, ci: bool) -> PathBuf {
    if ci {
        PathBuf::from(rel.to_string_lossy().to_lowercase())
    } else {
        rel.to_path_buf()
    }
}

fn mtime_differs(a: SystemTime, b: SystemTime, window: f64, hour_shift: bool) -> bool {
    let d = match a.duration_since(b) {
        Ok(d) => d,
        Err(e) => e.duration(),
    }
    .as_secs_f64();
    if d <= window {
        return false;
    }
    if hour_shift {
        let k = (d / 3600.0).round();
        if (1.0..=2.0).contains(&k) && (d - k * 3600.0).abs() <= window {
            return false;
        }
    }
    true
}

pub fn build_plan(src_root: &Path, dst_root: &Path, opts: &Options) -> Plan {
    let mut plan = Plan::default();
    let (src, serrs) = walk(src_root, &opts.exclude);
    let (dst, derrs) = if dst_root.exists() { walk(dst_root, &[]) } else { (vec![], vec![]) };
    plan.errors.extend(serrs);
    plan.errors.extend(derrs);
    plan.incomplete = !plan.errors.is_empty();
    let ci = opts.case_insensitive;

    let mut src_map: HashMap<PathBuf, Entry> = HashMap::new();
    let mut skipped_rels: HashSet<PathBuf> = HashSet::new();
    let mut protected: HashSet<PathBuf> = HashSet::new();
    let mut ordered: Vec<Entry> = Vec::new();
    for e in src {
        if e.rel.ancestors().skip(1).any(|a| skipped_rels.contains(a)) {
            skipped_rels.insert(e.rel.clone());
            continue;
        }
        let k = key(&e.rel, ci);
        match &e.kind {
            Kind::Symlink | Kind::Mount | Kind::Other => {
                let why = if e.kind == Kind::Mount { "is a separate drive or mount inside the folder and is not mirrored" } else { "symbolic links and special files are not mirrored" };
                plan.skipped.push(format!("{}: {why}", e.rel.display()));
                skipped_rels.insert(e.rel.clone());
                protected.insert(k);
                continue;
            }
            _ => {}
        }
        if let Some(why) = name_problem(&e.rel, opts.restricted_names) {
            plan.skipped.push(format!("{}: {why}", e.rel.display()));
            skipped_rels.insert(e.rel.clone());
            protected.insert(k);
            continue;
        }
        if src_map.contains_key(&k) {
            plan.skipped.push(format!("{}: differs only by letter case from another item; this drive ignores case", e.rel.display()));
            skipped_rels.insert(e.rel.clone());
            continue;
        }
        src_map.insert(k, e.clone());
        ordered.push(e);
    }

    let mut dst_map: HashMap<PathBuf, Entry> = HashMap::new();
    for e in &dst {
        if matches!(e.kind, Kind::File { .. }) {
            plan.dst_files += 1;
        }
        dst_map.insert(key(&e.rel, ci), e.clone());
    }

    for e in &ordered {
        let k = key(&e.rel, ci);
        let existing = dst_map.get(&k);
        match (&e.kind, existing.map(|d| &d.kind)) {
            (Kind::Dir, Some(Kind::Dir)) => {}
            (Kind::Dir, None) => plan.mkdirs.push(e.rel.clone()),
            (Kind::File { size, mtime }, None) => {
                plan.src_files += 1;
                plan.bytes_to_copy += size;
                plan.copies.push(CopyItem { rel: e.rel.clone(), size: *size, mtime: *mtime });
            }
            (Kind::File { size, mtime }, Some(Kind::File { size: ds, mtime: dm })) => {
                plan.src_files += 1;
                if ds != size || mtime_differs(*mtime, *dm, opts.mtime_window_secs, opts.hour_shift) {
                    plan.replaced += 1;
                    plan.bytes_to_copy += size;
                    plan.copies.push(CopyItem { rel: e.rel.clone(), size: *size, mtime: *mtime });
                }
            }
            (src_kind, Some(dk)) => {
                // Wrong type at destination: remove it first, then create the right thing.
                let d = existing.unwrap();
                plan.conflicts.push((d.rel.clone(), matches!(dk, Kind::Dir)));
                match src_kind {
                    Kind::Dir => plan.mkdirs.push(e.rel.clone()),
                    Kind::File { size, mtime } => {
                        plan.src_files += 1;
                        plan.bytes_to_copy += size;
                        plan.copies.push(CopyItem { rel: e.rel.clone(), size: *size, mtime: *mtime });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    plan.mkdirs.sort_by_key(|p| p.components().count());

    let conflict_dirs: HashSet<PathBuf> = plan.conflicts.iter().filter(|c| c.1).map(|c| c.0.clone()).collect();
    for d in &dst {
        let k = key(&d.rel, ci);
        // children of a directory that is replaced wholesale are removed with it
        if d.rel.ancestors().skip(1).any(|a| conflict_dirs.contains(a)) {
            continue;
        }
        let under_protected = d.rel.ancestors().skip(1).filter(|a| !a.as_os_str().is_empty()).any(|a| protected.contains(&key(a, ci)));
        if !src_map.contains_key(&k) && !protected.contains(&k) && !under_protected {
            plan.deletes.push((d.rel.clone(), matches!(d.kind, Kind::Dir)));
        }
    }
    // files first, then directories deepest first
    plan.deletes.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.components().count().cmp(&a.0.components().count())));
    plan.conflicts.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.components().count().cmp(&a.0.components().count())));

    if plan.incomplete {
        plan.deletes.clear();
        plan.conflicts.clear();
    }
    plan
}

/// Some reason to stop and ask the user before deleting, or None if deletions are routine.
pub fn needs_approval(plan: &Plan) -> Option<String> {
    let del_files = plan.deletes.iter().filter(|d| !d.1).count() + plan.conflicts.iter().filter(|d| !d.1).count();
    let del_total = plan.deletes.len() + plan.conflicts.len();
    if del_total == 0 {
        return None;
    }
    if plan.src_files == 0 && plan.dst_files > 0 {
        return Some(format!(
            "The source folder looks empty, but the mirror holds {} files. Its drive may have been unmounted or the folder emptied. Syncing would delete the mirror's copies.",
            plan.dst_files
        ));
    }
    if del_files > 10 && del_files * 5 > plan.dst_files {
        return Some(format!(
            "{} of the mirror's {} files are no longer in the source and would be deleted.",
            del_files, plan.dst_files
        ));
    }
    None
}

fn safe_rel(rel: &Path) -> bool {
    rel.components().all(|c| matches!(c, Component::Normal(_)))
}

fn push_io_err(r: &mut Report, what: &str, p: &Path, e: &io::Error) {
    if e.raw_os_error() == Some(28) {
        r.disk_full = true;
    }
    r.err(format!("{what} {}: {e}", p.display()));
}

fn remove_item(path: &Path, is_dir: bool) -> io::Result<()> {
    let r = if is_dir { fs::remove_dir(path) } else { fs::remove_file(path) };
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(20) => Ok(()),
        other => other,
    }
}

/// Remove wrong-type items so the right ones can be created. Call only when deletions are allowed.
pub fn apply_conflicts(plan: &Plan, dst_root: &Path, rep: &mut Report) {
    for (rel, is_dir) in &plan.conflicts {
        if !safe_rel(rel) {
            continue;
        }
        let p = dst_root.join(rel);
        let r = if *is_dir {
            match fs::remove_dir_all(&p) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                o => o,
            }
        } else {
            remove_item(&p, false)
        };
        match r {
            Ok(()) => rep.deleted += 1,
            Err(e) => push_io_err(rep, "could not replace", &p, &e),
        }
    }
}

pub fn apply_copies(plan: &Plan, src_root: &Path, dst_root: &Path, cancel: &AtomicBool, prog: &Progress, rep: &mut Report) {
    prog.files_total.store(plan.copies.len(), Ordering::Relaxed);
    prog.bytes_total.store(plan.bytes_to_copy, Ordering::Relaxed);
    if let Err(e) = fs::create_dir_all(dst_root) {
        push_io_err(rep, "could not create", dst_root, &e);
        return;
    }
    for rel in &plan.mkdirs {
        if !safe_rel(rel) {
            continue;
        }
        let p = dst_root.join(rel);
        if let Err(e) = fs::create_dir_all(&p) {
            push_io_err(rep, "could not create folder", &p, &e);
        }
    }
    for item in &plan.copies {
        if cancel.load(Ordering::Relaxed) || prog.stop.load(Ordering::Relaxed) {
            rep.cancelled = true;
            return;
        }
        *prog.cur_name.lock().unwrap() = item.rel.display().to_string();
        prog.cur_size.store(item.size, Ordering::Relaxed);
        prog.cur_done.store(0, Ordering::Relaxed);
        if !safe_rel(&item.rel) {
            continue;
        }
        let from = src_root.join(&item.rel);
        let to = dst_root.join(&item.rel);
        if let Some(parent) = to.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                push_io_err(rep, "could not create folder", parent, &e);
                continue;
            }
        }
        match copy_one(&from, &to, item, cancel, prog) {
            Ok(()) => {
                rep.copied += 1;
                rep.bytes += item.size;
                prog.files_done.fetch_add(1, Ordering::Relaxed);
                prog.bytes_done.fetch_add(item.size, Ordering::Relaxed);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                rep.cancelled = true;
                return;
            }
            Err(e) => {
                push_io_err(rep, "could not copy", &from, &e);
                if rep.disk_full {
                    return;
                }
            }
        }
    }
}

pub fn copy_one(src: &Path, dst: &Path, item: &CopyItem, cancel: &AtomicBool, prog: &Progress) -> io::Result<()> {
    let tmp = dst.with_file_name(format!("{TMP_PREFIX}{}", std::process::id()));
    let mut input = fs::File::open(src)?;
    let mut out = fs::OpenOptions::new().write(true).create(true).truncate(true).open(&tmp)?;
    let res = (|| -> io::Result<()> {
        let mut buf = vec![0u8; 1 << 20];
        let mut total = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            total += n as u64;
            prog.cur_done.store(total, Ordering::Relaxed);
        }
        let m = fs::metadata(src)?;
        if total != item.size || m.len() != item.size || m.modified()? != item.mtime {
            return Err(io::Error::other("file changed while it was being copied; it will be retried next cycle"));
        }
        let _ = out.set_permissions(fs::Permissions::from_mode(m.mode() & 0o777));
        let _ = out.set_modified(item.mtime);
        out.sync_all()?;
        Ok(())
    })();
    drop(out);
    match res {
        Ok(()) => fs::rename(&tmp, dst).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        }),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Remove destination items no longer in the source. Call only when deletions are allowed.
pub fn apply_deletes(plan: &Plan, dst_root: &Path, cancel: &AtomicBool, rep: &mut Report) {
    for (rel, is_dir) in &plan.deletes {
        if cancel.load(Ordering::Relaxed) {
            rep.cancelled = true;
            return;
        }
        if !safe_rel(rel) {
            continue;
        }
        let p = dst_root.join(rel);
        match remove_item(&p, *is_dir) {
            Ok(()) => rep.deleted += 1,
            Err(e) => push_io_err(rep, "could not delete", &p, &e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::Duration;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("slnas-sync-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }
    fn write(p: &Path, body: &str, secs: u64) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
        let f = fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
    }
    fn run(src: &Path, dst: &Path, opts: &Options, allow_del: bool) -> (Plan, Report) {
        let plan = build_plan(src, dst, opts);
        let cancel = AtomicBool::new(false);
        let mut rep = Report::default();
        if allow_del {
            apply_conflicts(&plan, dst, &mut rep);
        }
        apply_copies(&plan, src, dst, &cancel, &Progress::default(), &mut rep);
        if allow_del {
            apply_deletes(&plan, dst, &cancel, &mut rep);
        }
        (plan, rep)
    }
    fn read(p: &Path) -> String {
        fs::read_to_string(p).unwrap()
    }

    #[test]
    fn copy_then_idempotent() {
        let (s, d) = (tmp("a-s"), tmp("a-d"));
        write(&s.join("x.txt"), "hello", 1_000_000);
        write(&s.join("sub/deep/y.txt"), "yy", 1_000_100);
        fs::create_dir_all(s.join("emptydir")).unwrap();
        let (_, rep) = run(&s, &d, &Options::default(), true);
        assert_eq!(rep.copied, 2);
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        assert_eq!(read(&d.join("sub/deep/y.txt")), "yy");
        assert!(d.join("emptydir").is_dir());
        assert_eq!(fs::metadata(d.join("x.txt")).unwrap().modified().unwrap(), SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000));
        let plan = build_plan(&s, &d, &Options::default());
        assert!(plan.copies.is_empty() && plan.deletes.is_empty() && plan.mkdirs.is_empty() && plan.conflicts.is_empty());
        assert!(!fs::read_dir(&d).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with(TMP_PREFIX)));
    }

    #[test]
    fn changes_detected_and_window() {
        let (s, d) = (tmp("b-s"), tmp("b-d"));
        write(&s.join("f"), "one", 1_000_000);
        run(&s, &d, &Options::default(), true);
        write(&s.join("f"), "two", 1_000_001); // same size, 1 s later: inside the 2 s window
        assert!(build_plan(&s, &d, &Options::default()).copies.is_empty());
        write(&s.join("f"), "two", 1_000_010); // same size, 10 s later
        let (p, _) = run(&s, &d, &Options::default(), true);
        assert_eq!(p.copies.len(), 1);
        assert_eq!(read(&d.join("f")), "two");
        write(&s.join("f"), "three!", 1_000_010); // size differs
        run(&s, &d, &Options::default(), true);
        assert_eq!(read(&d.join("f")), "three!");
    }

    #[test]
    fn deletes_propagate_in_order() {
        let (s, d) = (tmp("c-s"), tmp("c-d"));
        write(&s.join("keep"), "k", 5);
        write(&d.join("keep"), "k", 5);
        write(&d.join("gone/a/b.txt"), "x", 5);
        write(&d.join("gone.txt"), "x", 5);
        let (p, rep) = run(&s, &d, &Options::default(), true);
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        assert_eq!(p.deletes.len(), 4);
        assert!(!d.join("gone").exists() && !d.join("gone.txt").exists());
        assert!(d.join("keep").exists());
    }

    #[test]
    fn empty_source_requires_approval() {
        let (s, d) = (tmp("d-s"), tmp("d-d"));
        for i in 0..5 {
            write(&d.join(format!("f{i}")), "x", 5);
        }
        let plan = build_plan(&s, &d, &Options::default());
        assert!(needs_approval(&plan).is_some());
        let (s2, d2) = (tmp("d-s2"), tmp("d-d2"));
        assert!(needs_approval(&build_plan(&s2, &d2, &Options::default())).is_none());
    }

    #[test]
    fn mass_delete_requires_approval() {
        let (s, d) = (tmp("e-s"), tmp("e-d"));
        write(&s.join("one"), "1", 5);
        for i in 0..30 {
            write(&d.join(format!("old{i}")), "x", 5);
        }
        assert!(needs_approval(&build_plan(&s, &d, &Options::default())).is_some());
        // a few deletions among many files is routine
        let (s2, d2) = (tmp("e-s2"), tmp("e-d2"));
        for i in 0..100 {
            write(&s2.join(format!("f{i}")), "x", 5);
            write(&d2.join(format!("f{i}")), "x", 5);
        }
        write(&d2.join("extra"), "x", 5);
        assert!(needs_approval(&build_plan(&s2, &d2, &Options::default())).is_none());
    }

    #[test]
    fn unreadable_source_dir_blocks_all_deletes() {
        let (s, d) = (tmp("f-s"), tmp("f-d"));
        write(&s.join("ok"), "x", 5);
        write(&s.join("locked/secret"), "x", 5);
        write(&d.join("locked/secret"), "x", 5);
        write(&d.join("orphan"), "x", 5);
        fs::set_permissions(s.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let plan = build_plan(&s, &d, &Options::default());
        fs::set_permissions(s.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        if unsafe { libc::geteuid() } == 0 {
            return; // root ignores permissions
        }
        assert!(plan.incomplete);
        assert!(plan.deletes.is_empty() && plan.conflicts.is_empty(), "must not delete anything: {:?}", plan.deletes);
    }

    #[test]
    fn missing_source_root_is_incomplete() {
        let d = tmp("g-d");
        write(&d.join("a"), "x", 5);
        let plan = build_plan(Path::new("/definitely/not/here"), &d, &Options::default());
        assert!(plan.incomplete && plan.deletes.is_empty());
    }

    #[test]
    fn symlinks_not_followed_and_protected() {
        let (s, d) = (tmp("h-s"), tmp("h-d"));
        let outside = tmp("h-out");
        write(&outside.join("secret.txt"), "top", 5);
        symlink(&outside, s.join("link")).unwrap();
        symlink("nowhere", s.join("dangling")).unwrap();
        write(&s.join("real"), "r", 5);
        write(&d.join("link"), "old regular file", 5); // protected from deletion
        let (plan, rep) = run(&s, &d, &Options::default(), true);
        assert_eq!(plan.skipped.len(), 2);
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        assert!(d.join("real").exists());
        assert!(!d.join("link").join("secret.txt").exists());
        assert!(d.join("link").is_file(), "protected entry must survive");
        assert!(outside.join("secret.txt").exists());
    }

    #[test]
    fn type_conflicts_resolved() {
        let (s, d) = (tmp("i-s"), tmp("i-d"));
        write(&s.join("a"), "file now", 5);
        write(&d.join("a/inner.txt"), "was a dir", 5);
        write(&s.join("b/inner"), "dir now", 5);
        write(&d.join("b"), "was a file", 5);
        let (plan, rep) = run(&s, &d, &Options::default(), true);
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        assert_eq!(plan.conflicts.len(), 2);
        assert_eq!(read(&d.join("a")), "file now");
        assert_eq!(read(&d.join("b/inner")), "dir now");
    }

    #[test]
    fn restricted_names_and_case_collisions() {
        let (s, d) = (tmp("j-s"), tmp("j-d"));
        write(&s.join("bad:name.txt"), "x", 5);
        write(&s.join("trail."), "x", 5);
        write(&s.join("NUL.txt"), "x", 5);
        write(&s.join("good.txt"), "x", 5);
        write(&s.join("Photo.jpg"), "1", 5);
        write(&s.join("photo.JPG"), "2", 5);
        let o = Options { case_insensitive: true, restricted_names: true, ..Options::default() };
        let plan = build_plan(&s, &d, &o);
        assert_eq!(plan.skipped.len(), 4, "{:?}", plan.skipped);
        assert_eq!(plan.copies.len(), 2);
        // on a case-sensitive, unrestricted destination everything is copied
        let plan2 = build_plan(&s, &d, &Options::default());
        assert_eq!(plan2.copies.len(), 6);
    }

    #[test]
    fn case_insensitive_dest_does_not_delete_renamed_case() {
        let (s, d) = (tmp("k-s"), tmp("k-d"));
        write(&s.join("Report.TXT"), "x", 5);
        write(&d.join("report.txt"), "x", 5);
        let o = Options { case_insensitive: true, ..Options::default() };
        let plan = build_plan(&s, &d, &o);
        assert!(plan.deletes.is_empty() && plan.copies.is_empty());
    }

    #[test]
    fn changed_while_copying_is_rejected() {
        let (s, d) = (tmp("l-s"), tmp("l-d"));
        write(&s.join("f"), "12345", 100);
        write(&d.join("f"), "old", 50);
        let item = CopyItem { rel: "f".into(), size: 3, mtime: SystemTime::UNIX_EPOCH }; // stale plan
        let r = copy_one(&s.join("f"), &d.join("f"), &item, &AtomicBool::new(false), &Progress::default());
        assert!(r.is_err());
        assert_eq!(read(&d.join("f")), "old", "destination must be untouched");
        assert!(!fs::read_dir(&d).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with(TMP_PREFIX)));
    }

    #[test]
    fn stale_tmp_removed_and_excludes_work() {
        let (s, d) = (tmp("m-s"), tmp("m-d"));
        write(&s.join("a"), "x", 5);
        write(&s.join("slnas-data/key.pem"), "PRIVATE", 5);
        write(&d.join(format!("{TMP_PREFIX}1234")), "junk", 5);
        let o = Options { exclude: vec![s.join("slnas-data")], ..Options::default() };
        run(&s, &d, &o, true);
        assert!(!d.join("slnas-data").exists());
        assert!(!d.join(format!("{TMP_PREFIX}1234")).exists());
        assert!(d.join("a").exists());
    }

    #[test]
    fn replaced_by_symlink_keeps_mirror_children() {
        let (s, d) = (tmp("o-s"), tmp("o-d"));
        let outside = tmp("o-out");
        symlink(&outside, s.join("photos")).unwrap(); // used to be a real folder
        write(&d.join("photos/a.jpg"), "x", 5);
        write(&d.join("photos/sub/b.jpg"), "x", 5);
        let plan = build_plan(&s, &d, &Options::default());
        assert!(plan.deletes.is_empty(), "mirror copies must survive: {:?}", plan.deletes);
    }

    #[test]
    fn other_filesystems_are_not_entered() {
        // /dev/pts, /dev/shm etc. are separate mounts inside /dev; skip quietly if not present here
        let root = Path::new("/dev");
        let rd = fs::metadata(root).unwrap().dev();
        let Some(sub) = fs::read_dir(root).unwrap().flatten().find(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false) && e.metadata().map(|m| m.dev() != rd).unwrap_or(false)) else { return };
        let (entries, _) = walk(root, &[]);
        let name = sub.file_name();
        assert!(entries.iter().any(|e| e.rel == Path::new(&name) && e.kind == Kind::Mount));
        assert!(!entries.iter().any(|e| e.rel.starts_with(&name) && e.rel != Path::new(&name)), "must not descend into the mount");
    }

    #[test]
    fn whole_hour_differences_are_ignored_only_when_asked() {
        let t = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        let plus = |s: u64| t + std::time::Duration::from_secs(s);
        assert!(mtime_differs(t, plus(3600), 2.0, false));
        assert!(!mtime_differs(t, plus(3600), 2.0, true));
        assert!(!mtime_differs(plus(7201), t, 2.0, true));
        assert!(mtime_differs(t, plus(1800), 2.0, true));
        assert!(mtime_differs(t, plus(3 * 3600), 2.0, true));
        assert!(mtime_differs(t, plus(3610), 2.0, true));
    }

    #[test]
    fn cancel_stops_before_next_file() {
        let (s, d) = (tmp("n-s"), tmp("n-d"));
        write(&s.join("a"), "x", 5);
        let plan = build_plan(&s, &d, &Options::default());
        let mut rep = Report::default();
        apply_copies(&plan, &s, &d, &AtomicBool::new(true), &Progress::default(), &mut rep);
        assert!(rep.cancelled && rep.copied == 0);
    }
}
