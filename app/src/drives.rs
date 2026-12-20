//! Drive identity. Drives are identified by filesystem UUID, never by /dev name or mount path,
//! because both can change when a drive is unplugged and plugged back in.
//! A location is (drive UUID, path relative to the drive root).
//! A marker file at the drive root proves it is the real drive and not an empty mount point.

use std::{
    collections::HashSet,
    fmt, fs, io,
    path::{Component, Path, PathBuf},
};

const MARKER: &str = ".slnas-drive";
const FS_ALLOW: &[&str] = &[
    "ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "ntfs", "ntfs3", "fuseblk", "vfat", "exfat",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Drive {
    pub uuid: String,
    pub label: Option<String>,
    pub dev: PathBuf,
    pub fstype: String,
    pub mount_point: PathBuf,
    /// False for bind mounts and subvolume mounts (mountinfo root != "/"): unsupported for now.
    pub plain_root: bool,
}

#[derive(Debug, PartialEq)]
pub enum DriveError {
    NotMounted(String),
    Ambiguous(String),
    UnsupportedMount(String),
    BadPath(String),
    PathMissing(PathBuf),
    EscapesDrive(PathBuf),
    MarkerMissing,
    MarkerMismatch,
    Io(String),
}

impl fmt::Display for DriveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use DriveError::*;
        match self {
            NotMounted(u) => write!(f, "drive {u} is not mounted; mount it or update the path"),
            Ambiguous(u) => write!(f, "more than one device has UUID {u}; refusing to guess"),
            UnsupportedMount(u) => write!(f, "drive {u} is mounted as a bind/subvolume mount, which is not supported yet"),
            BadPath(p) => write!(f, "invalid relative path {p:?}"),
            PathMissing(p) => write!(f, "folder {} does not exist on the drive", p.display()),
            EscapesDrive(p) => write!(f, "{} resolves outside the drive (symlink?); refusing", p.display()),
            MarkerMissing => write!(f, "drive marker file is missing; the drive may be unmounted or replaced"),
            MarkerMismatch => write!(f, "drive marker does not match; this is a different drive"),
            Io(e) => write!(f, "I/O error: {e}"),
        }
    }
}

/// mountinfo escapes space, tab, newline and backslash as \040 \011 \012 \134.
pub fn unescape_octal(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() + 0 && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            let v = (b[i + 1] - b'0') as u32 * 64 + (b[i + 2] - b'0') as u32 * 8 + (b[i + 3] - b'0') as u32;
            if v < 256 {
                out.push(v as u8);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// /dev/disk/by-label escapes bytes as \xNN.
fn unescape_hex(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() + 0 && b[i + 1] == b'x' {
            if let Ok(v) = u8::from_str_radix(&s[i + 2..i + 4], 16) {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Debug, PartialEq)]
pub struct MountEntry {
    pub root: String,
    pub mount_point: PathBuf,
    pub fstype: String,
    pub source: String,
}

pub fn parse_mountinfo_line(line: &str) -> Option<MountEntry> {
    let parts: Vec<&str> = line.split(' ').collect();
    let dash = parts.iter().position(|p| *p == "-")?;
    if parts.len() < 6 || parts.len() < dash + 3 {
        return None;
    }
    Some(MountEntry {
        root: unescape_octal(parts[3]),
        mount_point: PathBuf::from(unescape_octal(parts[4])),
        fstype: parts[dash + 1].to_string(),
        source: unescape_octal(parts[dash + 2]),
    })
}

fn uuid_maps() -> std::collections::HashMap<PathBuf, (String, Option<String>)> {
    let mut by_dev = std::collections::HashMap::new(); // canonical dev -> (uuid, label)
    if let Ok(rd) = fs::read_dir("/dev/disk/by-uuid") {
        for e in rd.flatten() {
            if let Ok(dev) = fs::canonicalize(e.path()) {
                by_dev.insert(dev, (e.file_name().to_string_lossy().into_owned(), None::<String>));
            }
        }
    }
    if let Ok(rd) = fs::read_dir("/dev/disk/by-label") {
        for e in rd.flatten() {
            if let Ok(dev) = fs::canonicalize(e.path()) {
                if let Some(v) = by_dev.get_mut(&dev) {
                    v.1 = Some(unescape_hex(&e.file_name().to_string_lossy()));
                }
            }
        }
    }
    by_dev
}

fn drive_from(m: &MountEntry, by_dev: &std::collections::HashMap<PathBuf, (String, Option<String>)>) -> Option<Drive> {
    if !FS_ALLOW.contains(&m.fstype.as_str()) || !m.source.starts_with('/') {
        return None;
    }
    let dev = fs::canonicalize(&m.source).ok()?;
    let (uuid, label) = by_dev.get(&dev)?.clone();
    Some(Drive { uuid, label, dev, fstype: m.fstype.clone(), mount_point: m.mount_point.clone(), plain_root: m.root == "/" })
}

/// Is this device plugged in from outside (USB, SD card, other removable)? None when it cannot be told.
pub fn is_external(dev: &Path) -> Option<bool> {
    let name = dev.file_name()?.to_str()?;
    let sys = fs::canonicalize(Path::new("/sys/class/block").join(name)).ok()?;
    if sys.to_string_lossy().contains("/usb") {
        return Some(true);
    }
    let disk = if sys.join("partition").exists() { sys.parent()?.to_path_buf() } else { sys };
    match fs::read_to_string(disk.join("removable")) {
        Ok(v) => Some(v.trim() == "1"),
        Err(_) => None,
    }
}

/// Current mounts of real disk filesystems with a UUID. Re-read on every call: state changes on replug.
pub fn list_drives() -> Vec<Drive> {
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let by_dev = uuid_maps();
    mounts.lines().filter_map(parse_mountinfo_line).filter_map(|m| drive_from(&m, &by_dev)).collect()
}

/// Which drive holds this path? Uses the innermost mount, so network shares, tmpfs and similar
/// are refused instead of being mistaken for the disk underneath them.
pub fn owner_of(path: &Path) -> Result<(Drive, PathBuf), String> {
    let real = fs::canonicalize(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mounts = fs::read_to_string("/proc/self/mountinfo").map_err(|e| e.to_string())?;
    let mut best: Option<MountEntry> = None;
    for m in mounts.lines().filter_map(parse_mountinfo_line) {
        if real.starts_with(&m.mount_point)
            && best.as_ref().map_or(true, |b| m.mount_point.components().count() >= b.mount_point.components().count())
        {
            best = Some(m);
        }
    }
    let m = best.ok_or("could not tell which drive this folder is on")?;
    let d = drive_from(&m, &uuid_maps())
        .ok_or_else(|| format!("this folder is on a {} mount, not an ordinary local disk; choose a folder on a normal drive", m.fstype))?;
    if !d.plain_root {
        return Err("this folder is on a bind or subvolume mount, which is not supported yet".into());
    }
    let rel = real.strip_prefix(&d.mount_point).map_err(|e| e.to_string())?.to_path_buf();
    Ok((d, rel))
}

/// Only plain relative paths: no absolute, no "..", no NUL. "" means the drive root.
pub fn validate_rel(rel: &str) -> Result<PathBuf, DriveError> {
    if rel.contains('\0') {
        return Err(DriveError::BadPath(rel.into()));
    }
    let mut out = PathBuf::new();
    for c in Path::new(rel).components() {
        match c {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return Err(DriveError::BadPath(rel.into())),
        }
    }
    Ok(out)
}

/// Find the one mounted drive with this UUID (case-insensitive: FAT UUIDs are uppercase).
pub fn find_drive<'a>(drives: &'a [Drive], uuid: &str) -> Result<&'a Drive, DriveError> {
    let hits: Vec<&Drive> = drives.iter().filter(|d| d.uuid.eq_ignore_ascii_case(uuid)).collect();
    if hits.is_empty() {
        return Err(DriveError::NotMounted(uuid.into()));
    }
    let devs: HashSet<&PathBuf> = hits.iter().map(|d| &d.dev).collect();
    if devs.len() > 1 {
        return Err(DriveError::Ambiguous(uuid.into()));
    }
    hits.iter().find(|d| d.plain_root).copied().ok_or_else(|| DriveError::UnsupportedMount(uuid.into()))
}

/// Resolve (uuid, rel) to a real directory that is verified to stay inside the drive.
pub fn resolve(drives: &[Drive], uuid: &str, rel: &str) -> Result<PathBuf, DriveError> {
    let rel = validate_rel(rel)?;
    let d = find_drive(drives, uuid)?;
    let root = fs::canonicalize(&d.mount_point).map_err(|e| DriveError::Io(e.to_string()))?;
    let full = root.join(&rel);
    let real = fs::canonicalize(&full).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => DriveError::PathMissing(full.clone()),
        _ => DriveError::Io(e.to_string()),
    })?;
    if !real.starts_with(&root) {
        return Err(DriveError::EscapesDrive(real));
    }
    Ok(real)
}

fn valid_marker(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit())
}

pub fn read_marker(drive_root: &Path) -> Result<Option<String>, DriveError> {
    match fs::read_to_string(drive_root.join(MARKER)) {
        Ok(s) => {
            let s = s.trim().to_string();
            if valid_marker(&s) { Ok(Some(s)) } else { Ok(None) }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(DriveError::Io(e.to_string())),
    }
}

/// Create the marker (explicit user action only). Never overwrites an existing one.
pub fn write_marker(drive_root: &Path) -> Result<String, DriveError> {
    use std::io::{Read, Write};
    if let Some(m) = read_marker(drive_root)? {
        return Ok(m);
    }
    let mut raw = [0u8; 16];
    fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut raw)).map_err(|e| DriveError::Io(e.to_string()))?;
    let id: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(drive_root.join(MARKER))
        .map_err(|e| DriveError::Io(e.to_string()))?;
    f.write_all(id.as_bytes()).and_then(|_| f.sync_all()).map_err(|e| DriveError::Io(e.to_string()))?;
    Ok(id)
}

/// Device node of a drive by filesystem UUID, whether or not it is mounted.
pub fn device_of(uuid: &str) -> Option<PathBuf> {
    if uuid.is_empty() || uuid.contains('/') || uuid.starts_with('.') {
        return None;
    }
    fs::canonicalize(Path::new("/dev/disk/by-uuid").join(uuid)).ok()
}

/// Run udisksctl (the same service file managers use). Returns the text it printed, or a plain-words reason.
fn udisks(args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("udisksctl")
        .args(args)
        .arg("--no-user-interaction")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                "This computer has no udisksctl command, so SLNAS cannot do this. Use your file manager instead.".to_string()
            } else {
                format!("Could not run udisksctl: {e}")
            }
        })?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)).trim().to_string();
    if out.status.success() {
        return Ok(text);
    }
    let low = text.to_lowercase();
    Err(if low.contains("busy") {
        "Something is still using this drive (a file manager window, a terminal inside it, or a program with a file open). Close it and try again.".to_string()
    } else if low.contains("not authorized") || low.contains("authentication") || low.contains("polkit") {
        format!("Your desktop wants a password for this action, and SLNAS never asks for one. Do it from your file manager instead. ({text})")
    } else {
        text
    })
}

/// Mount a drive that SLNAS already knows (the caller checks that). Returns where it was mounted.
pub fn mount(uuid: &str) -> Result<String, String> {
    let dev = device_of(uuid).ok_or("The drive is not plugged in.")?;
    udisks(&["mount", "-b", &dev.to_string_lossy()])
}

/// The whole disk a partition belongs to (itself when it is already a disk).
fn parent_disk(dev: &Path) -> Option<PathBuf> {
    let name = dev.file_name()?.to_str()?;
    let sys = fs::canonicalize(Path::new("/sys/class/block").join(name)).ok()?;
    let disk = if sys.join("partition").exists() { sys.parent()?.to_path_buf() } else { sys };
    Some(Path::new("/dev").join(disk.file_name()?))
}

/// Unmount a drive (and power it off when it is an external disk with nothing else mounted from it).
pub fn unmount(d: &Drive) -> Result<String, String> {
    if d.mount_point == Path::new("/") || crate::config::is_system_path(&d.mount_point) || !d.plain_root {
        return Err("This drive is part of the operating system and cannot be unmounted here.".into());
    }
    udisks(&["unmount", "-b", &d.dev.to_string_lossy()])?;
    let mut note = "Unmounted.".to_string();
    if is_external(&d.dev) == Some(true) {
        if let Some(disk) = parent_disk(&d.dev) {
            let still = list_drives().iter().any(|o| parent_disk(&o.dev).as_deref() == Some(disk.as_path()));
            if !still {
                match udisks(&["power-off", "-b", &disk.to_string_lossy()]) {
                    Ok(_) => note = "Unmounted and powered off.".into(),
                    Err(e) => note = format!("Unmounted. (Power-off was not possible: {e})"),
                }
            }
        }
    }
    Ok(note)
}

/// The gate every sync must pass for BOTH source and destination before touching any file.
pub fn ensure_ready(drives: &[Drive], uuid: &str, rel: &str, expected_marker: &str) -> Result<PathBuf, DriveError> {
    let dir = resolve(drives, uuid, rel)?;
    let root = fs::canonicalize(&find_drive(drives, uuid)?.mount_point).map_err(|e| DriveError::Io(e.to_string()))?;
    match read_marker(&root)? {
        None => Err(DriveError::MarkerMissing),
        Some(m) if m == expected_marker => Ok(dir),
        Some(_) => Err(DriveError::MarkerMismatch),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("slnas-test-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }
    fn fake(uuid: &str, dev: &str, mp: &Path, plain: bool) -> Drive {
        Drive { uuid: uuid.into(), label: None, dev: dev.into(), fstype: "ext4".into(), mount_point: mp.into(), plain_root: plain }
    }

    #[test]
    fn unescape() {
        assert_eq!(unescape_octal("/media/u/My\\040Drive"), "/media/u/My Drive");
        assert_eq!(unescape_octal("a\\134b"), "a\\b");
        assert_eq!(unescape_octal("trailing\\04"), "trailing\\04");
        assert_eq!(unescape_hex("My\\x20Disk"), "My Disk");
    }

    #[test]
    fn parse_line() {
        let l = "36 35 8:17 / /media/u/My\\040Drive rw,nosuid shared:1 - ext4 /dev/sdb1 rw";
        let m = parse_mountinfo_line(l).unwrap();
        assert_eq!(m.mount_point, PathBuf::from("/media/u/My Drive"));
        assert_eq!(m.fstype, "ext4");
        assert_eq!(m.source, "/dev/sdb1");
        assert_eq!(m.root, "/");
        assert!(parse_mountinfo_line("garbage").is_none());
        let sub = parse_mountinfo_line("1 0 0:25 /@home /home rw - btrfs /dev/nvme0n1p2 rw").unwrap();
        assert_eq!(sub.root, "/@home");
    }

    #[test]
    fn rel_validation() {
        assert_eq!(validate_rel("").unwrap(), PathBuf::new());
        assert_eq!(validate_rel("a/./b").unwrap(), PathBuf::from("a/b"));
        for bad in ["/etc", "../x", "a/../../x", "a/\0b"] {
            assert!(validate_rel(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn resolve_cases() {
        let root = tmp("resolve");
        fs::create_dir_all(root.join("videos")).unwrap();
        let outside = tmp("outside");
        std::os::unix::fs::symlink(&outside, root.join("evil")).unwrap();
        let d = vec![fake("ABCD-1234", "/dev/a", &root, true)];
        assert!(resolve(&d, "abcd-1234", "videos").is_ok());
        assert_eq!(resolve(&d, "ABCD-1234", "nope"), Err(DriveError::PathMissing(root.canonicalize().unwrap().join("nope"))));
        assert!(matches!(resolve(&d, "ABCD-1234", "evil"), Err(DriveError::EscapesDrive(_))));
        assert!(matches!(resolve(&d, "ABCD-1234", "../x"), Err(DriveError::BadPath(_))));
        assert!(matches!(resolve(&d, "OTHER", ""), Err(DriveError::NotMounted(_))));
        let amb = vec![fake("U", "/dev/a", &root, true), fake("U", "/dev/b", &outside, true)];
        assert!(matches!(resolve(&amb, "U", ""), Err(DriveError::Ambiguous(_))));
        let same = vec![fake("U", "/dev/a", &root, true), fake("U", "/dev/a", &root, true)];
        assert!(resolve(&same, "U", "").is_ok());
        let sub = vec![fake("U", "/dev/a", &root, false)];
        assert!(matches!(resolve(&sub, "U", ""), Err(DriveError::UnsupportedMount(_))));
    }

    #[test]
    fn marker_gate() {
        let root = tmp("marker");
        let d = vec![fake("U", "/dev/a", &root, true)];
        assert_eq!(ensure_ready(&d, "U", "", "x"), Err(DriveError::MarkerMissing));
        let id = write_marker(&root).unwrap();
        assert!(valid_marker(&id));
        assert_eq!(write_marker(&root).unwrap(), id, "must not overwrite");
        assert!(ensure_ready(&d, "U", "", &id).is_ok());
        assert_eq!(ensure_ready(&d, "U", "", &"0".repeat(32)), Err(DriveError::MarkerMismatch));
        fs::write(root.join(MARKER), "junk").unwrap();
        assert_eq!(ensure_ready(&d, "U", "", &id), Err(DriveError::MarkerMissing));
    }
}
