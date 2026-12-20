//! Emulation folders: which game system a file belongs to, and what is bundled.
//! File type decides when it is unambiguous; folder names break ties (a ".iso" in a folder called PSP);
//! otherwise the player page asks.

/// (EmulatorJS system key, name shown to people). Only systems whose cores are bundled.
pub const SYSTEMS: &[(&str, &str)] = &[
    ("nes", "Nintendo NES"),
    ("snes", "Super Nintendo"),
    ("gb", "Game Boy / Game Boy Color"),
    ("gba", "Game Boy Advance"),
    ("n64", "Nintendo 64"),
    ("nds", "Nintendo DS"),
    ("psx", "PlayStation"),
    ("psp", "PlayStation Portable"),
    ("segaMD", "Sega Genesis / Mega Drive"),
    ("segaMS", "Sega Master System"),
    ("segaGG", "Sega Game Gear"),
    ("pce", "PC Engine / TurboGrafx-16"),
    ("atari2600", "Atari 2600"),
    ("atari5200", "Atari 5200"),
    ("atari7800", "Atari 7800"),
    ("lynx", "Atari Lynx"),
    ("ngp", "Neo Geo Pocket"),
    ("ws", "WonderSwan"),
    ("vb", "Virtual Boy"),
    ("coleco", "ColecoVision"),
];

pub fn system_name(key: &str) -> Option<&'static str> {
    SYSTEMS.iter().find(|(k, _)| *k == key).map(|(_, n)| *n)
}

fn ext(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// Extensions that identify one system on their own.
fn by_extension(e: &str) -> Option<&'static str> {
    Some(match e {
        "nes" => "nes",
        "smc" | "sfc" | "fig" | "swc" => "snes",
        "gb" | "gbc" => "gb",
        "gba" => "gba",
        "n64" | "z64" | "v64" => "n64",
        "nds" => "nds",
        "md" | "gen" | "smd" => "segaMD",
        "sms" => "segaMS",
        "gg" => "segaGG",
        "pce" => "pce",
        "a26" => "atari2600",
        "a52" => "atari5200",
        "a78" => "atari7800",
        "lnx" => "lynx",
        "ngp" | "ngc" => "ngp",
        "ws" | "wsc" => "ws",
        "vb" | "vboy" => "vb",
        "col" | "cv" => "coleco",
        "cso" => "psp",
        "chd" => "psx",
        _ => return None,
    })
}

/// Types that could be any system; the folder name or the person decides.
fn ambiguous(e: &str) -> bool {
    matches!(e, "zip" | "7z" | "iso" | "bin" | "pbp" | "cue")
}

/// Is this file something the emulator page should offer to play?
pub fn is_rom(name: &str) -> bool {
    let e = ext(name);
    by_extension(&e).is_some() || ambiguous(&e)
}

/// Folder-name words, most specific first, so "Game Boy Advance" is not mistaken for "Game Boy".
const HINTS: &[(&str, &[&str])] = &[
    ("psp", &["psp", "playstationportable", "sonypsp"]),
    ("psx", &["psx", "ps1", "playstation", "playstation1", "sonyplaystation"]),
    ("gba", &["gba", "gameboyadvance"]),
    ("gb", &["gb", "gbc", "gameboy", "gameboycolor"]),
    ("n64", &["n64", "nintendo64"]),
    ("nds", &["nds", "ds", "nintendods"]),
    ("snes", &["snes", "supernintendo", "superfamicom", "sfc"]),
    ("nes", &["nes", "famicom", "nintendoentertainmentsystem"]),
    ("segaMD", &["genesis", "megadrive", "md", "segagenesis", "segamegadrive"]),
    ("segaMS", &["mastersystem", "sms", "segamastersystem"]),
    ("segaGG", &["gamegear", "gg", "segagamegear"]),
    ("pce", &["pce", "pcengine", "turbografx16", "turbografx", "tg16"]),
    ("atari2600", &["atari2600", "a2600", "2600"]),
    ("atari5200", &["atari5200", "5200"]),
    ("atari7800", &["atari7800", "7800"]),
    ("lynx", &["lynx", "atarilynx"]),
    ("ngp", &["ngp", "ngpc", "neogeopocket", "neogeopocketcolor"]),
    ("ws", &["ws", "wsc", "wonderswan", "wonderswancolor"]),
    ("vb", &["vb", "virtualboy"]),
    ("coleco", &["coleco", "colecovision"]),
];

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect()
}

fn from_folders(hints: &[String]) -> Option<&'static str> {
    // deepest folder first
    for h in hints.iter().rev() {
        let n = norm(h);
        for (key, words) in HINTS {
            if words.iter().any(|w| n == *w) {
                return Some(key);
            }
        }
    }
    None
}

/// The system for a file, or None when the person has to choose. `hints` are the share name and folder names above the file.
pub fn guess(name: &str, hints: &[String]) -> Option<&'static str> {
    let e = ext(name);
    if let Some(k) = by_extension(&e) {
        return Some(k);
    }
    if e == "cue" {
        // disc sheets are almost always PlayStation; a folder name can say otherwise
        return from_folders(hints).or(Some("psx"));
    }
    if ambiguous(&e) {
        return from_folders(hints);
    }
    None
}

/// Systems where a BIOS file matters, and what to tell people when none was found.
pub fn bios_note(key: &str) -> Option<&'static str> {
    match key {
        "psx" => Some("Most PlayStation games run without one, but some need a BIOS file."),
        "lynx" | "atari5200" | "atari7800" => Some("This system needs a BIOS file to start."),
        "nds" | "gba" => Some("Some games on this system work better with a BIOS file."),
        _ => None,
    }
}

/// Is this file the BIOS for `key`? Files in the BIOS folder are named after the system key, e.g. psx.bin.
pub fn is_bios_for(file: &str, key: &str) -> bool {
    let stem = file.rsplit_once('.').map(|(s, _)| s).unwrap_or(file);
    norm(stem) == norm(key)
}

/// Systems that need threads (SharedArrayBuffer); the page tells people when the connection cannot provide them.
pub fn needs_threads(key: &str) -> bool {
    key == "psp"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn extension_decides_when_clear() {
        assert_eq!(guess("Mario.SFC", &[]), Some("snes"));
        assert_eq!(guess("a.gba", &h(&["PSP"])), Some("gba"), "file type beats folder name");
        assert_eq!(guess("a.cso", &[]), Some("psp"));
        assert_eq!(guess("a.chd", &[]), Some("psx"));
        assert_eq!(guess("a.z64", &[]), Some("n64"));
        assert_eq!(guess("a.md", &[]), Some("segaMD"));
    }

    #[test]
    fn folder_names_break_ties() {
        assert_eq!(guess("game.iso", &h(&["Roms", "PSP"])), Some("psp"));
        assert_eq!(guess("game.iso", &h(&["Roms", "PlayStation"])), Some("psx"));
        assert_eq!(guess("game.zip", &h(&["Game Boy Advance"])), Some("gba"));
        assert_eq!(guess("game.zip", &h(&["Game Boy"])), Some("gb"));
        assert_eq!(guess("game.bin", &h(&["Sega", "Genesis"])), Some("segaMD"));
        assert_eq!(guess("game.7z", &h(&["Nintendo DS"])), Some("nds"));
        // deepest folder wins
        assert_eq!(guess("g.zip", &h(&["PSP", "SNES"])), Some("snes"));
        // nothing helpful: the person is asked
        assert_eq!(guess("game.iso", &h(&["Media", "Games"])), None);
        assert_eq!(guess("game.zip", &[]), None);
    }

    #[test]
    fn disc_sheets_and_bios_names() {
        assert_eq!(guess("Game.cue", &[]), Some("psx"));
        assert_eq!(guess("Game.cue", &h(&["PC Engine"])), Some("pce"));
        assert!(is_bios_for("psx.bin", "psx") && is_bios_for("Atari5200.ROM", "atari5200") && is_bios_for("segaMD.bin", "segamd"));
        assert!(!is_bios_for("psx2.bin", "psx") && !is_bios_for("readme.txt", "psx"));
        assert!(bios_note("lynx").is_some() && bios_note("nes").is_none());
    }

    #[test]
    fn what_counts_as_a_game() {
        for n in ["a.nes", "a.GBA", "a.zip", "a.iso", "a.chd", "a.pbp", "a.cue"] {
            assert!(is_rom(n), "{n}");
        }
        for n in ["a.txt", "a.mp3", "a.png", "noext"] {
            assert!(!is_rom(n), "{n}");
        }
        assert_eq!(guess("a.txt", &h(&["PSP"])), None);
    }

    #[test]
    fn systems_list_is_consistent() {
        let keys: Vec<&str> = SYSTEMS.iter().map(|(k, _)| *k).collect();
        for (k, _) in HINTS {
            assert!(keys.contains(k), "hint for unknown system {k}");
        }
        assert_eq!(system_name("psx"), Some("PlayStation"));
        assert_eq!(system_name("amiga"), None);
        assert!(needs_threads("psp") && !needs_threads("n64"));
    }
}
