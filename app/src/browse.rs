//! Read-only access to shared folders for the portal: safe path lookup, listings, content types, byte ranges.
//! Nothing here ever writes. Every request path is checked so it cannot leave the shared folder.

use crate::{config::Share, drives::{self, Drive}};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq)]
pub enum BrowseErr {
    /// The shared folder's drive is not mounted (or the folder is gone).
    NotConnected,
    /// No such file or folder, or it is not allowed to be seen.
    NotFound,
}

#[derive(Debug, PartialEq)]
pub enum Target {
    Dir(PathBuf),
    File(PathBuf, u64),
}

#[derive(Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

/// Names starting with "." (dotfiles, .git, trash folders, ...) are never listed or served.
fn hidden(name: &str) -> bool {
    name.starts_with('.')
}

/// Split a request path into safe segments. Empty segments (double or trailing slash) are dropped;
/// ".." and ".", hidden names and NUL bytes are refused outright.
pub fn segments(rest: &str) -> Result<Vec<String>, BrowseErr> {
    let mut out = vec![];
    for s in rest.split('/') {
        if s.is_empty() {
            continue;
        }
        if s == "." || s == ".." || hidden(s) || s.contains('\0') || s.contains('\\') {
            return Err(BrowseErr::NotFound);
        }
        out.push(s.to_string());
    }
    Ok(out)
}

/// Find what `segs` points at inside the share. Symlinks are followed only if they stay inside the shared folder.
pub fn locate(drives_now: &[Drive], share: &Share, segs: &[String]) -> Result<Target, BrowseErr> {
    let root = drives::resolve(drives_now, &share.uuid, &share.rel).map_err(|_| BrowseErr::NotConnected)?;
    let mut p = root.clone();
    for s in segs {
        p.push(s);
    }
    let real = fs::canonicalize(&p).map_err(|_| BrowseErr::NotFound)?;
    if !real.starts_with(&root) {
        return Err(BrowseErr::NotFound);
    }
    let md = fs::metadata(&real).map_err(|_| BrowseErr::NotFound)?;
    if md.is_dir() {
        Ok(Target::Dir(real))
    } else if md.is_file() {
        Ok(Target::File(real, md.len()))
    } else {
        Err(BrowseErr::NotFound)
    }
}

/// Folders first, then files, each sorted by name ignoring case. Hidden, unreadable, special
/// and outside-pointing entries are left out.
pub fn list(dir: &Path, root: &Path) -> Vec<Entry> {
    let Ok(rd) = fs::read_dir(dir) else { return vec![] };
    let mut out = vec![];
    for e in rd.flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        if hidden(&name) {
            continue;
        }
        let path = e.path();
        let is_link = e.file_type().map(|t| t.is_symlink()).unwrap_or(true);
        if is_link {
            match fs::canonicalize(&path) {
                Ok(r) if r.starts_with(root) => {}
                _ => continue,
            }
        }
        let Ok(md) = fs::metadata(&path) else { continue };
        if md.is_dir() {
            out.push(Entry { name, is_dir: true, size: 0 });
        } else if md.is_file() {
            out.push(Entry { name, is_dir: false, size: md.len() });
        }
    }
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Media {
    Video,
    Audio,
}

/// Is this a video or audio file the portal can offer to play?
pub fn media_of(name: &str) -> Option<Media> {
    let (t, inline) = mime(name);
    if !inline {
        None
    } else if t.starts_with("video/") {
        Some(Media::Video)
    } else if t.starts_with("audio/") {
        Some(Media::Audio)
    } else {
        None
    }
}

/// Which shared folder types get a player (Data and Emulation never do; emulation has its own player later).
pub fn has_player(kind: crate::config::Kind) -> bool {
    use crate::config::Kind;
    matches!(kind, Kind::Video | Kind::Music | Kind::Storage)
}

/// (content type, may be shown in the browser). Anything not on this short list is offered as a download only,
/// so a shared file can never run as a web page inside the portal.
pub fn mime(name: &str) -> (&'static str, bool) {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "mp4" | "m4v" => ("video/mp4", true),
        "webm" => ("video/webm", true),
        "mkv" => ("video/x-matroska", true),
        "mov" => ("video/quicktime", true),
        "avi" => ("video/x-msvideo", true),
        "mp3" => ("audio/mpeg", true),
        "flac" => ("audio/flac", true),
        "ogg" | "oga" | "opus" => ("audio/ogg", true),
        "m4a" => ("audio/mp4", true),
        "aac" => ("audio/aac", true),
        "wav" => ("audio/wav", true),
        "jpg" | "jpeg" => ("image/jpeg", true),
        "png" => ("image/png", true),
        "gif" => ("image/gif", true),
        "webp" => ("image/webp", true),
        "avif" => ("image/avif", true),
        "txt" | "log" | "md" | "nfo" => ("text/plain; charset=utf-8", true),
        _ => ("application/octet-stream", false),
    }
}

#[derive(Debug, PartialEq)]
pub enum Rng {
    /// No usable Range header: send everything.
    Full,
    /// Inclusive byte range to send.
    Part(u64, u64),
    /// Range outside the file: answer 416.
    Bad,
}

/// Single `bytes=` ranges only (what browsers use for seeking); anything fancier gets the whole file.
pub fn parse_range(h: Option<&str>, len: u64) -> Rng {
    let Some(spec) = h.and_then(|h| h.trim().strip_prefix("bytes=")) else { return Rng::Full };
    if spec.contains(',') || len == 0 {
        return Rng::Full;
    }
    let Some((a, b)) = spec.split_once('-') else { return Rng::Full };
    let (a, b) = (a.trim(), b.trim());
    match (a.is_empty(), b.is_empty()) {
        (true, false) => match b.parse::<u64>() {
            Ok(n) if n > 0 => Rng::Part(len.saturating_sub(n), len - 1),
            _ => Rng::Bad,
        },
        (false, true) => match a.parse::<u64>() {
            Ok(s) if s < len => Rng::Part(s, len - 1),
            _ => Rng::Bad,
        },
        (false, false) => match (a.parse::<u64>(), b.parse::<u64>()) {
            (Ok(s), Ok(e)) if s <= e && s < len => Rng::Part(s, e.min(len - 1)),
            _ => Rng::Bad,
        },
        _ => Rng::Full,
    }
}

/// Percent-encode everything except unreserved characters (for URL path segments and filenames).
pub fn pct(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// Content-Disposition value that is safe for any file name.
pub fn disposition(inline: bool, name: &str) -> String {
    let ascii: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || " ._-()".contains(c) { c } else { '_' }).collect();
    format!("{}; filename=\"{}\"; filename*=UTF-8''{}", if inline { "inline" } else { "attachment" }, ascii, pct(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn setup(tag: &str) -> (PathBuf, Vec<Drive>, Share) {
        let base = std::env::temp_dir().join(format!("slnas-br-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let share_dir = base.join("drive/Media");
        fs::create_dir_all(share_dir.join("Sub/Deep")).unwrap();
        fs::create_dir_all(base.join("drive/Private")).unwrap();
        fs::write(share_dir.join("b.mp4"), b"0123456789").unwrap();
        fs::write(share_dir.join("A.txt"), b"hello").unwrap();
        fs::write(share_dir.join(".secret"), b"x").unwrap();
        fs::write(share_dir.join("Sub/inner.mp3"), b"abc").unwrap();
        fs::write(base.join("drive/Private/passwords.txt"), b"nope").unwrap();
        symlink(base.join("drive/Private"), share_dir.join("escape")).unwrap();
        symlink(share_dir.join("Sub"), share_dir.join("inside")).unwrap();
        let d = Drive { uuid: "U1".into(), label: None, dev: "/dev/x".into(), fstype: "ext4".into(), mount_point: base.join("drive"), plain_root: true };
        let sh = Share { id: 1, kind: crate::config::Kind::Video, name: "Media".into(), uuid: "U1".into(), rel: "Media".into(), display: "x".into() };
        (base, vec![d], sh)
    }

    fn segs(s: &str) -> Vec<String> {
        segments(s).unwrap()
    }

    #[test]
    fn locate_files_and_dirs() {
        let (_b, d, sh) = setup("a");
        assert!(matches!(locate(&d, &sh, &[]), Ok(Target::Dir(_))));
        assert!(matches!(locate(&d, &sh, &segs("Sub/")), Ok(Target::Dir(_))));
        assert!(matches!(locate(&d, &sh, &segs("b.mp4")), Ok(Target::File(_, 10))));
        assert!(matches!(locate(&d, &sh, &segs("//Sub//inner.mp3")), Ok(Target::File(_, 3))));
        assert_eq!(locate(&d, &sh, &segs("nothing")), Err(BrowseErr::NotFound));
        // a symlink that stays inside the share works
        assert!(matches!(locate(&d, &sh, &segs("inside/inner.mp3")), Ok(Target::File(_, 3))));
        // no drive: not connected
        assert_eq!(locate(&[], &sh, &[]), Err(BrowseErr::NotConnected));
    }

    #[test]
    fn nothing_escapes_the_share() {
        let (_b, d, sh) = setup("b");
        for bad in ["..", "../Private/passwords.txt", "Sub/../../Private", ".secret", "Sub/.hidden", "a\\b", "x\0y"] {
            assert!(segments(bad).is_err(), "{bad:?} must be refused");
        }
        // symlink pointing outside is invisible and unreachable
        assert_eq!(locate(&d, &sh, &segs("escape")), Err(BrowseErr::NotFound));
        assert_eq!(locate(&d, &sh, &segs("escape/passwords.txt")), Err(BrowseErr::NotFound));
        // absolute-looking input cannot jump out either (leading slashes are just dropped)
        assert_eq!(locate(&d, &sh, &segs("/etc/passwd")), Err(BrowseErr::NotFound));
    }

    #[test]
    fn listing_order_and_filtering() {
        let (_b, d, sh) = setup("c");
        let Ok(Target::Dir(dir)) = locate(&d, &sh, &[]) else { panic!() };
        let root = drives::resolve(&d, "U1", "Media").unwrap();
        let names: Vec<(String, bool)> = list(&dir, &root).into_iter().map(|e| (e.name, e.is_dir)).collect();
        // folders first, then files; dotfiles and the outside-pointing link are gone
        assert_eq!(names, vec![("inside".into(), true), ("Sub".into(), true), ("A.txt".into(), false), ("b.mp4".into(), false)]);
    }

    #[test]
    fn content_types_are_conservative() {
        assert_eq!(mime("Movie.MP4"), ("video/mp4", true));
        assert_eq!(mime("song.flac"), ("audio/flac", true));
        for n in ["page.html", "image.svg", "x.js", "doc.pdf", "noext", "a.exe", "rom.nes"] {
            assert_eq!(mime(n), ("application/octet-stream", false), "{n}");
        }
    }

    #[test]
    fn media_and_players() {
        use crate::config::Kind;
        assert_eq!(media_of("a.MKV"), Some(Media::Video));
        assert_eq!(media_of("a.flac"), Some(Media::Audio));
        for n in ["a.jpg", "a.txt", "a.html", "a.nes", "a"] {
            assert_eq!(media_of(n), None, "{n}");
        }
        assert!(has_player(Kind::Video) && has_player(Kind::Music) && has_player(Kind::Storage));
        assert!(!has_player(Kind::Data) && !has_player(Kind::Emulation));
    }

    #[test]
    fn byte_ranges() {
        assert_eq!(parse_range(None, 10), Rng::Full);
        assert_eq!(parse_range(Some("bytes=0-3"), 10), Rng::Part(0, 3));
        assert_eq!(parse_range(Some("bytes=4-"), 10), Rng::Part(4, 9));
        assert_eq!(parse_range(Some("bytes=-3"), 10), Rng::Part(7, 9));
        assert_eq!(parse_range(Some("bytes=-30"), 10), Rng::Part(0, 9));
        assert_eq!(parse_range(Some("bytes=5-500"), 10), Rng::Part(5, 9));
        assert_eq!(parse_range(Some("bytes=10-"), 10), Rng::Bad);
        assert_eq!(parse_range(Some("bytes=7-2"), 10), Rng::Bad);
        assert_eq!(parse_range(Some("bytes=0-1,5-6"), 10), Rng::Full);
        assert_eq!(parse_range(Some("items=0-1"), 10), Rng::Full);
        assert_eq!(parse_range(Some("bytes=0-1"), 0), Rng::Full);
    }

    #[test]
    fn encoding() {
        assert_eq!(pct("a b/é.mp4"), "a%20b%2F%C3%A9.mp4");
        let d = disposition(false, "evil\"\r\nname é.mp4");
        assert!(!d.contains('\r') && !d.contains('\n'));
        assert!(d.starts_with("attachment; filename=\"evil___name __.mp4\"") || d.contains("filename*=UTF-8''evil%22%0D%0Aname%20%C3%A9.mp4"));
    }
}
