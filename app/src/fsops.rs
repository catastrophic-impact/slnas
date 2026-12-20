//! Changes made from the web portal inside Storage folders. The rules: names are plain (no folders,
//! no dot-names), nothing is ever overwritten, and "delete" only moves things into a trash folder
//! inside the share that only the admin can empty.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const TRASH: &str = ".slnas-trash";
pub const UPLOAD_PREFIX: &str = ".slnas-upload-";

/// A name for one file or folder. No path parts, no hidden (dot) names, no control characters.
pub fn valid_name(raw: &str) -> Result<String, String> {
    let n = raw.trim();
    if n.is_empty() {
        return Err("Type a name.".into());
    }
    if n.len() > 200 {
        return Err("That name is too long.".into());
    }
    if n == "." || n == ".." || n.starts_with('.') {
        return Err("Names cannot start with a dot.".into());
    }
    if n.chars().any(|c| c == '/' || c == '\\' || c == '\0' || c.is_control()) {
        return Err("Names cannot contain slashes or control characters.".into());
    }
    Ok(n.to_string())
}

/// "name (2).ext" style alternatives, starting with the name itself.
fn candidates(name: &str) -> impl Iterator<Item = String> + '_ {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1u32..10_000).map(move |n| if n == 1 { name.to_string() } else { format!("{stem} ({n}){ext}") })
}

fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

/// Move a finished temporary upload to its final name without ever replacing a file; returns the name used.
pub fn finish_upload(tmp: &Path, dir: &Path, name: &str) -> io::Result<String> {
    for cand in candidates(name) {
        let dest = dir.join(&cand);
        match fs::hard_link(tmp, &dest) {
            Ok(()) => {
                fs::remove_file(tmp)?;
                return Ok(cand);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                // Filesystems without hard links (FAT, exFAT): check, then rename.
                if exists(&dest) {
                    continue;
                }
                fs::rename(tmp, &dest)?;
                return Ok(cand);
            }
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "too many files with that name"))
}

pub fn make_dir(dir: &Path, name: &str) -> Result<(), String> {
    let p = dir.join(name);
    if exists(&p) {
        return Err("Something with that name already exists.".into());
    }
    fs::create_dir(&p).map_err(|e| format!("Could not create the folder: {e}"))
}

/// Rename an entry inside `dir`. Never replaces anything.
pub fn rename(dir: &Path, old: &str, new: &str) -> Result<(), String> {
    let (from, to) = (dir.join(old), dir.join(new));
    if !exists(&from) {
        return Err("That item no longer exists.".into());
    }
    if exists(&to) {
        return Err("Something with that name already exists.".into());
    }
    fs::rename(&from, &to).map_err(|e| format!("Could not rename: {e}"))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Move `dir/name` into `<root>/.slnas-trash/`. The item itself is moved (a link is moved, not what it points to).
pub fn to_trash(root: &Path, dir: &Path, name: &str) -> Result<(), String> {
    let from = dir.join(name);
    if !exists(&from) {
        return Err("That item no longer exists.".into());
    }
    let trash = root.join(TRASH);
    if let Ok(md) = fs::symlink_metadata(&trash) {
        if !md.is_dir() {
            return Err("The trash folder is not usable.".into());
        }
    } else {
        fs::create_dir(&trash).map_err(|e| format!("Could not create the trash: {e}"))?;
    }
    for n in 0..1000u32 {
        let to = trash.join(format!("{}-{n}-{name}", now()));
        if !exists(&to) {
            return fs::rename(&from, &to).map_err(|e| format!("Could not move it to the trash: {e}"));
        }
    }
    Err("Could not find a free name in the trash.".into())
}

fn size_of(p: &Path) -> u64 {
    let Ok(md) = fs::symlink_metadata(p) else { return 0 };
    if md.is_dir() {
        fs::read_dir(p).map(|rd| rd.flatten().map(|e| size_of(&e.path())).sum()).unwrap_or(0)
    } else {
        md.len()
    }
}

/// (items, bytes) in the trash of a share.
pub fn trash_stats(root: &Path) -> (usize, u64) {
    let trash = root.join(TRASH);
    match fs::read_dir(&trash) {
        Ok(rd) => rd.flatten().fold((0, 0), |(c, b), e| (c + 1, b + size_of(&e.path()))),
        Err(_) => (0, 0),
    }
}

/// Permanently remove everything in the trash. Only ever touches `<root>/.slnas-trash`.
pub fn empty_trash(root: &Path) -> Result<(), String> {
    let trash: PathBuf = root.join(TRASH);
    match fs::symlink_metadata(&trash) {
        Err(_) => return Ok(()),
        Ok(md) if !md.is_dir() => return Err("The trash folder is not usable.".into()),
        Ok(_) => {}
    }
    for e in fs::read_dir(&trash).map_err(|e| e.to_string())?.flatten() {
        let p = e.path();
        let is_dir = fs::symlink_metadata(&p).map(|m| m.is_dir()).unwrap_or(false);
        let r = if is_dir { fs::remove_dir_all(&p) } else { fs::remove_file(&p) };
        r.map_err(|e| format!("Could not remove {}: {e}", p.file_name().unwrap_or_default().to_string_lossy()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("slnas-fsops-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn names() {
        assert_eq!(valid_name("  My file.txt ").unwrap(), "My file.txt");
        assert_eq!(valid_name("é ü 日本.mp3").unwrap(), "é ü 日本.mp3");
        for bad in ["", "  ", ".", "..", ".hidden", "a/b", "a\\b", "a\0b", "a\nb", &"x".repeat(201), "../up"] {
            assert!(valid_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn uploads_never_replace_files() {
        let d = tmp("up");
        fs::write(d.join("a.txt"), "original").unwrap();
        for (i, want) in ["a (2).txt", "a (3).txt"].iter().enumerate() {
            let t = d.join(format!(".slnas-upload-{i}.part"));
            fs::write(&t, format!("new{i}")).unwrap();
            assert_eq!(finish_upload(&t, &d, "a.txt").unwrap(), *want);
            assert!(!t.exists());
        }
        assert_eq!(fs::read_to_string(d.join("a.txt")).unwrap(), "original");
        assert_eq!(fs::read_to_string(d.join("a (3).txt")).unwrap(), "new1");
        // names without an extension, and dotted names
        fs::write(d.join("README"), "x").unwrap();
        let t = d.join(".slnas-upload-9.part");
        fs::write(&t, "y").unwrap();
        assert_eq!(finish_upload(&t, &d, "README").unwrap(), "README (2)");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn rename_and_mkdir_refuse_clashes() {
        let d = tmp("rn");
        fs::write(d.join("a"), "1").unwrap();
        fs::write(d.join("b"), "2").unwrap();
        assert!(rename(&d, "a", "b").is_err());
        assert_eq!(fs::read_to_string(d.join("b")).unwrap(), "2");
        rename(&d, "a", "c").unwrap();
        assert!(d.join("c").exists() && !d.join("a").exists());
        assert!(rename(&d, "zzz", "q").is_err());
        make_dir(&d, "Docs").unwrap();
        assert!(make_dir(&d, "Docs").is_err() && make_dir(&d, "c").is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn trash_keeps_everything_until_emptied() {
        let root = tmp("tr");
        let sub = root.join("Sub");
        fs::create_dir_all(sub.join("inner")).unwrap();
        fs::write(sub.join("inner/f.bin"), vec![0u8; 100]).unwrap();
        fs::write(sub.join("same"), "1").unwrap();
        to_trash(&root, &sub, "inner").unwrap();
        assert!(!sub.join("inner").exists());
        fs::write(sub.join("same"), "2").unwrap();
        let _ = to_trash(&root, &sub, "same");
        assert_eq!(trash_stats(&root), (2, 101));
        assert!(to_trash(&root, &sub, "missing").is_err());
        // deleting a link moves the link, never what it points to
        let outside = tmp("tr-out");
        fs::write(outside.join("keep.txt"), "keep").unwrap();
        std::os::unix::fs::symlink(&outside, sub.join("lnk")).unwrap();
        to_trash(&root, &sub, "lnk").unwrap();
        assert!(outside.join("keep.txt").exists());
        empty_trash(&root).unwrap();
        assert_eq!(trash_stats(&root), (0, 0));
        assert!(outside.join("keep.txt").exists(), "emptying the trash must not follow links");
        assert!(sub.exists());
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }
}
