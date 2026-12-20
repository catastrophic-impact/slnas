//! Settings stored next to the AppImage (slnas-data/config.json). Never in ~/.config.

use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SyncDrive {
    pub uuid: String,
    pub label: Option<String>,
    pub marker: String,
    /// Folder on the Mirror Drive that holds the copies (relative to the drive root).
    #[serde(default = "default_mirror_path")]
    pub path: String,
}

pub const DEFAULT_MIRROR_PATH: &str = "slnas-mirror";

fn default_mirror_path() -> String {
    DEFAULT_MIRROR_PATH.into()
}

fn yes() -> bool {
    true
}

/// A folder name or relative path for the mirror folder: plain names only, no "..", no hidden names, no slashes at the ends.
pub fn clean_mirror_path(input: &str) -> Result<String, String> {
    let t = input.trim().trim_matches('/');
    if t.is_empty() {
        return Err("The folder name cannot be empty.".into());
    }
    let mut parts = vec![];
    for c in Path::new(t).components() {
        match c {
            std::path::Component::Normal(n) => {
                let n = n.to_string_lossy();
                if n.starts_with('.') || n.contains('\\') || n.chars().any(|c| c.is_control()) {
                    return Err("Folder names cannot start with a dot or contain special characters.".into());
                }
                if n.eq_ignore_ascii_case("lost+found") || n.eq_ignore_ascii_case("slnas-data") {
                    return Err(format!("\"{n}\" cannot be used as the mirror folder."));
                }
                parts.push(n.into_owned());
            }
            _ => return Err("Use a simple folder name such as slnas-mirror or Backups/mirror (no \"..\" and no leading slash).".into()),
        }
    }
    Ok(parts.join("/"))
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Mirror {
    pub id: u32,
    /// Folder name on the Mirror Drive, under slnas-mirror/.
    pub dest_name: String,
    pub src_uuid: String,
    pub src_rel: String,
    /// Path as the user chose it; display only, never used to find the folder.
    pub src_display: String,
    pub enabled: bool,
    /// False until the first sync finished (or the user confirmed using an existing folder); then the first-sync preview no longer applies.
    #[serde(default = "yes")]
    pub first_done: bool,
}

/// What remote people may do with a shared folder. Only Storage is ever writable.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Data,
    Video,
    Music,
    Emulation,
    Storage,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Data, Kind::Video, Kind::Music, Kind::Emulation, Kind::Storage];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Data => "Data",
            Kind::Video => "Video",
            Kind::Music => "Music",
            Kind::Emulation => "Emulation",
            Kind::Storage => "Storage",
        }
    }

    pub fn blurb(self) -> &'static str {
        match self {
            Kind::Data => "Browse and download. Read-only.",
            Kind::Video => "Browse, download and play in the browser. Read-only.",
            Kind::Music => "Browse, download and play in the browser. Read-only.",
            Kind::Emulation => "Game files (ROMs). Browse, download and play in the browser. Read-only.",
            Kind::Storage => "Editors can also upload, create folders, rename and delete here. The only type that can be changed from the web.",
        }
    }
}

/// A folder offered to portal users. Located like a mirror source: by drive UUID plus path on that drive.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Share {
    pub id: u32,
    pub kind: Kind,
    /// Name shown in the portal; unique among shares.
    pub name: String,
    pub uuid: String,
    pub rel: String,
    /// Path as the user chose it; display only.
    pub display: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    pub sync_drive: Option<SyncDrive>,
    pub mirrors: Vec<Mirror>,
    pub shares: Vec<Share>,
    pub interval_secs: u64,
    pub paused: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { version: 1, sync_drive: None, mirrors: vec![], shares: vec![], interval_secs: 300, paused: false }
    }
}

pub const MIN_INTERVAL: u64 = 60;

/// Returns the config and, if the file was unreadable, a warning. A broken file is moved aside, never overwritten silently.
pub fn load(dir: &Path) -> (Config, Option<String>) {
    let path = dir.join("config.json");
    match fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Config>(&text) {
            Ok(mut c) => {
                c.interval_secs = c.interval_secs.max(MIN_INTERVAL);
                (c, None)
            }
            Err(e) => {
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                let bad = dir.join(format!("config.json.bad-{stamp}"));
                let _ = fs::rename(&path, &bad);
                (Config::default(), Some(format!("Settings file was unreadable ({e}). It was kept as {} and defaults are in use.", bad.file_name().unwrap_or_default().to_string_lossy())))
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => (Config::default(), None),
        Err(e) => (Config::default(), Some(format!("Could not read settings: {e}"))),
    }
}

pub fn save(dir: &Path, cfg: &Config) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let json = serde_json::to_string_pretty(cfg).map_err(io::Error::other)?;
    let tmp = dir.join("config.json.tmp");
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(json.as_bytes())?;
    f.sync_all()?;
    fs::rename(tmp, dir.join("config.json"))
}

const SYSTEM_DIRS: &[&str] = &[
    "bin", "boot", "dev", "etc", "lib", "lib32", "lib64", "libx32", "proc", "root", "run", "sbin", "snap", "sys", "usr", "var",
    "opt", "lost+found",
];

pub fn is_system_path(real: &Path) -> bool {
    use std::path::Component;
    let comps: Vec<_> = real.components().filter(|c| !matches!(c, Component::RootDir)).collect();
    match comps.first() {
        None => true, // "/"
        Some(Component::Normal(n)) => {
            let n = n.to_string_lossy();
            SYSTEM_DIRS.contains(&n.as_ref()) || (n == "home" && comps.len() <= 1)
        }
        _ => true,
    }
}

fn sanitize(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_alphanumeric() || "-_. ".contains(c) { c } else { '_' }).collect();
    let s = s.trim().trim_matches('.').to_string();
    if s.is_empty() { "folder".into() } else { s.chars().take(100).collect() }
}

/// Validate a folder chosen by the user and build the mirror entry. `exclude_uuid` is the Mirror Drive.
pub fn new_mirror(cfg: &Config, abs: &Path, drive: &crate::drives::Drive, rel: &Path) -> Result<Mirror, String> {
    let real = fs::canonicalize(abs).map_err(|e| format!("cannot open folder: {e}"))?;
    if !real.is_dir() {
        return Err("that is not a folder".into());
    }
    if is_system_path(&real) {
        return Err("system folders cannot be mirrored".into());
    }
    if let Some(sd) = &cfg.sync_drive {
        if sd.uuid.eq_ignore_ascii_case(&drive.uuid) {
            return Err("this folder is on the Mirror Drive itself; mirroring a drive onto itself is not allowed".into());
        }
    }
    let rel_s = rel.to_string_lossy().into_owned();
    for m in &cfg.mirrors {
        if m.src_uuid.eq_ignore_ascii_case(&drive.uuid) {
            let other = Path::new(&m.src_rel);
            if other == rel {
                return Err("this folder is already in the mirror list".into());
            }
            if rel.starts_with(other) {
                return Err("this folder is inside a folder that is already mirrored".into());
            }
            if other.starts_with(rel) {
                return Err("a folder inside this one is already mirrored; remove it first".into());
            }
        }
    }
    let base = real.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "drive".into());
    let dest = sanitize(&base);
    if let Some(other) = cfg.mirrors.iter().find(|m| m.dest_name.eq_ignore_ascii_case(&dest)) {
        return Err(format!(
            "A folder called \"{dest}\" is already being mirrored ({}). Two folders with the same name would share one place on the Mirror Drive. Rename this folder, then add it again.",
            other.src_display
        ));
    }
    let id = cfg.mirrors.iter().map(|m| m.id).max().unwrap_or(0) + 1;
    Ok(Mirror { id, dest_name: dest, src_uuid: drive.uuid.clone(), src_rel: rel_s, src_display: real.display().to_string(), enabled: true, first_done: false })
}

/// Validate a folder chosen for sharing. Refuses anything that could expose SLNAS's own settings,
/// the Mirror Drive, system folders, or overlap another shared folder (so one folder never has two rule sets).
pub fn new_share(cfg: &Config, data_dir: &Path, abs: &Path, drive: &crate::drives::Drive, rel: &Path, kind: Kind) -> Result<Share, String> {
    let real = fs::canonicalize(abs).map_err(|e| format!("cannot open folder: {e}"))?;
    if !real.is_dir() {
        return Err("that is not a folder".into());
    }
    if is_system_path(&real) {
        return Err("system folders cannot be shared".into());
    }
    if let Some(sd) = &cfg.sync_drive {
        if sd.uuid.eq_ignore_ascii_case(&drive.uuid) {
            return Err("this folder is on the Mirror Drive; the Mirror Drive is never shared with remote users".into());
        }
    }
    if let Ok(data) = fs::canonicalize(data_dir) {
        if data.starts_with(&real) || real.starts_with(&data) {
            return Err("this folder contains SLNAS's own settings (the slnas-data folder next to the app). Move the app out of it, or choose a subfolder".into());
        }
    }
    for sh in &cfg.shares {
        if sh.uuid.eq_ignore_ascii_case(&drive.uuid) {
            let other = Path::new(&sh.rel);
            if other == rel {
                return Err(format!("this folder is already shared as \"{}\"", sh.name));
            }
            if rel.starts_with(other) {
                return Err(format!("this folder is inside \"{}\", which is already shared", sh.name));
            }
            if other.starts_with(rel) {
                return Err(format!("\"{}\" is inside this folder and already shared; remove it first", sh.name));
            }
        }
    }
    let base = real.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "drive".into());
    let base = sanitize(&base);
    let mut name = base.clone();
    let mut n = 2;
    while cfg.shares.iter().any(|s| s.name.eq_ignore_ascii_case(&name)) {
        name = format!("{base} ({n})");
        n += 1;
    }
    let id = cfg.shares.iter().map(|s| s.id).max().unwrap_or(0) + 1;
    Ok(Share { id, kind, name, uuid: drive.uuid.clone(), rel: rel.to_string_lossy().into_owned(), display: real.display().to_string() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drives::Drive;
    use std::path::PathBuf;

    fn drive(uuid: &str) -> Drive {
        Drive { uuid: uuid.into(), label: None, dev: "/dev/x".into(), fstype: "ext4".into(), mount_point: "/".into(), plain_root: true }
    }
    fn tmp(n: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("slnas-cfg-{n}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn system_paths() {
        for p in ["/", "/etc", "/usr/share", "/var/lib", "/home", "/proc/1"] {
            assert!(is_system_path(Path::new(p)), "{p}");
        }
        for p in ["/home/me", "/media/me/disk", "/mnt/data", "/srv/files"] {
            assert!(!is_system_path(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn config_roundtrip_and_corrupt() {
        let d = tmp("rt");
        let mut c = Config::default();
        c.paused = true;
        c.sync_drive = Some(SyncDrive { uuid: "U".into(), label: None, marker: "m".into(), path: DEFAULT_MIRROR_PATH.into() });
        save(&d, &c).unwrap();
        let (c2, w) = load(&d);
        assert!(w.is_none() && c2.paused && c2.sync_drive == c.sync_drive);
        fs::write(d.join("config.json"), "{ broken").unwrap();
        let (c3, w) = load(&d);
        assert!(w.is_some() && c3.mirrors.is_empty());
        assert!(!d.join("config.json").exists(), "bad file must be moved aside, not deleted");
        assert!(fs::read_dir(&d).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with("config.json.bad-")));
        let (c4, _) = load(&tmp("empty"));
        assert_eq!(c4.interval_secs, 300);
    }

    #[test]
    fn old_config_without_new_settings_still_loads() {
        let old = r#"{"version":1,"sync_drive":{"uuid":"U","label":null,"marker":"m"},"mirrors":[{"id":1,"dest_name":"Photos","src_uuid":"S","src_rel":"Photos","src_display":"/x/Photos","enabled":true}],"shares":[],"interval_secs":300,"paused":false}"#;
        let c: Config = serde_json::from_str(old).unwrap();
        assert_eq!(c.sync_drive.unwrap().path, "slnas-mirror");
        assert!(c.mirrors[0].first_done, "existing mirrors must not ask the first-sync question");
    }

    #[test]
    fn mirror_validation() {
        let base = tmp("mv");
        let a = base.join("Photos");
        let b = base.join("Photos/2020");
        fs::create_dir_all(&b).unwrap();
        let mut cfg = Config::default();
        let m = new_mirror(&cfg, &a, &drive("D1"), Path::new("x/Photos")).unwrap();
        assert_eq!(m.dest_name, "Photos");
        cfg.mirrors.push(m);
        assert!(new_mirror(&cfg, &a, &drive("D1"), Path::new("x/Photos")).unwrap_err().contains("already"));
        assert!(new_mirror(&cfg, &b, &drive("D1"), Path::new("x/Photos/2020")).unwrap_err().contains("inside"));
        assert!(new_mirror(&cfg, &base, &drive("D1"), Path::new("x")).unwrap_err().contains("inside this one"));
        // same folder name on another drive is refused with a clear message
        let e = new_mirror(&cfg, &a, &drive("D2"), Path::new("y/Photos")).unwrap_err();
        assert!(e.contains("Rename this folder"), "{e}");
        assert_eq!(clean_mirror_path(" /Backups/mirror/ ").unwrap(), "Backups/mirror");
        assert!(clean_mirror_path("../x").is_err() && clean_mirror_path(".hid").is_err() && clean_mirror_path("").is_err());
        cfg.sync_drive = Some(SyncDrive { uuid: "d1".into(), label: None, marker: "m".into(), path: DEFAULT_MIRROR_PATH.into() });
        assert!(new_mirror(&cfg, &base.join("Photos/2020"), &drive("D1"), Path::new("z")).unwrap_err().contains("Mirror Drive"));
        assert!(new_mirror(&cfg, Path::new("/etc"), &drive("D3"), Path::new("etc")).unwrap_err().contains("system"));
    }

    #[test]
    fn share_validation() {
        let base = tmp("sv");
        let data = base.join("app/slnas-data");
        fs::create_dir_all(&data).unwrap();
        let (a, b, c) = (base.join("media/Films"), base.join("media/Films/Old"), base.join("Other/Films"));
        for d in [&a, &b, &c] {
            fs::create_dir_all(d).unwrap();
        }
        let mut cfg = Config::default();
        let sh = new_share(&cfg, &data, &a, &drive("D1"), Path::new("x/media/Films"), Kind::Video).unwrap();
        assert_eq!((sh.name.as_str(), sh.id, sh.kind), ("Films", 1, Kind::Video));
        cfg.shares.push(sh);
        assert!(new_share(&cfg, &data, &a, &drive("D1"), Path::new("x/media/Films"), Kind::Data).unwrap_err().contains("already shared"));
        assert!(new_share(&cfg, &data, &b, &drive("D1"), Path::new("x/media/Films/Old"), Kind::Storage).unwrap_err().contains("inside"));
        assert!(new_share(&cfg, &data, &base.join("media"), &drive("D1"), Path::new("x/media"), Kind::Data).unwrap_err().contains("inside this folder"));
        // same name elsewhere gets a distinct portal name
        let sh2 = new_share(&cfg, &data, &c, &drive("D1"), Path::new("x/Other/Films"), Kind::Music).unwrap();
        assert_eq!(sh2.name, "Films (2)");
        // SLNAS's own settings can never be shared, directly or through a parent
        assert!(new_share(&cfg, &data, &data, &drive("D1"), Path::new("x/app/slnas-data"), Kind::Data).unwrap_err().contains("settings"));
        assert!(new_share(&cfg, &data, &base.join("app"), &drive("D1"), Path::new("x/app"), Kind::Data).unwrap_err().contains("settings"));
        // Mirror Drive and system folders
        assert!(new_share(&cfg, &data, Path::new("/etc"), &drive("D3"), Path::new("etc"), Kind::Data).unwrap_err().contains("system"));
        cfg.sync_drive = Some(SyncDrive { uuid: "d9".into(), label: None, marker: "m".into(), path: DEFAULT_MIRROR_PATH.into() });
        assert!(new_share(&cfg, &data, &c, &drive("D9"), Path::new("q"), Kind::Data).unwrap_err().contains("Mirror Drive"));
        // old config files without shares still load
        let (c0, _) = load(&tmp("noshares"));
        assert!(c0.shares.is_empty());
    }
}
