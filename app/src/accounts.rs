//! Portal accounts (own logins, not system users), stored in slnas-data/accounts.json (private file, mode 0600).
//! The admin chooses every password and can read or change it in the GUI, so passwords are kept readable
//! in that file (decided by the user: casual home use). No password rules.
//! Five failed logins in a row disable the account until the admin re-enables it in the GUI.

use serde::{Deserialize, Serialize};
use std::{fs, io, path::{Path, PathBuf}};

pub const MAX_FAILS: u32 = 5;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub enum Role {
    /// Read-only everywhere.
    Viewer,
    /// Read-only everywhere, plus upload/create/rename/delete in Storage folders.
    Editor,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Viewer => "Viewer",
            Role::Editor => "Editor",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Account {
    pub name: String,
    pub role: Role,
    /// None for accounts made by an older version (they only had a hash): nobody can sign in until the admin sets one.
    #[serde(default)]
    pub password: Option<String>,
    pub disabled: bool,
    pub fails: u32,
}

#[derive(Debug, PartialEq)]
pub enum Login {
    Ok(Role),
    BadPassword { disabled_now: bool },
    Disabled,
    Unknown,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Accounts {
    pub list: Vec<Account>,
    #[serde(skip)]
    path: PathBuf,
}

/// Compare without stopping at the first difference (length is not secret here).
fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 32 {
        return Err("The name must be 1 to 32 characters.".into());
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
        return Err("Use only letters, numbers, dash, underscore or dot in the name.".into());
    }
    Ok(())
}

impl Accounts {
    pub fn load(dir: &Path) -> (Accounts, Option<String>) {
        let path = dir.join("accounts.json");
        match fs::read_to_string(&path) {
            Ok(t) => match serde_json::from_str::<Accounts>(&t) {
                Ok(mut a) => {
                    a.path = path;
                    (a, None)
                }
                Err(e) => {
                    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                    let bad = dir.join(format!("accounts.json.bad-{stamp}"));
                    let _ = fs::rename(&path, &bad);
                    (Accounts { list: vec![], path }, Some(format!("The accounts file was unreadable ({e}). It was kept as {} and no accounts exist now.", bad.file_name().unwrap_or_default().to_string_lossy())))
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => (Accounts { list: vec![], path }, None),
            Err(e) => (Accounts { list: vec![], path }, Some(format!("Could not read the accounts file: {e}"))),
        }
    }

    fn save(&self) {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let Ok(json) = serde_json::to_string_pretty(self) else { return };
        let tmp = self.path.with_extension("tmp");
        let ok = (|| -> io::Result<()> {
            let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
            f.write_all(json.as_bytes())?;
            f.sync_all()?;
            fs::rename(&tmp, &self.path)
        })();
        if let Err(e) = ok {
            eprintln!("slnas: could not save accounts: {e}");
        }
    }

    fn find(&self, name: &str) -> Option<usize> {
        self.list.iter().position(|a| a.name.eq_ignore_ascii_case(name))
    }

    pub fn add(&mut self, name: &str, role: Role, password: &str) -> Result<(), String> {
        let name = name.trim();
        check_name(name)?;
        if password.is_empty() {
            return Err("Type a password for the account.".into());
        }
        if self.find(name).is_some() {
            return Err("An account with this name already exists.".into());
        }
        self.list.push(Account { name: name.into(), role, password: Some(password.into()), disabled: false, fails: 0 });
        self.save();
        Ok(())
    }

    /// Any non-empty password is accepted. Clears the wrong-password count; it does not change enabled/disabled.
    pub fn set_password(&mut self, name: &str, password: &str) -> Result<(), String> {
        if password.is_empty() {
            return Err("The password cannot be empty.".into());
        }
        let i = self.find(name).ok_or("No such account.")?;
        self.list[i].password = Some(password.into());
        self.list[i].fails = 0;
        self.save();
        Ok(())
    }

    pub fn set_role(&mut self, name: &str, role: Role) {
        if let Some(i) = self.find(name) {
            self.list[i].role = role;
            self.save();
        }
    }

    pub fn set_disabled(&mut self, name: &str, disabled: bool) {
        if let Some(i) = self.find(name) {
            self.list[i].disabled = disabled;
            self.list[i].fails = 0;
            self.save();
        }
    }

    pub fn delete(&mut self, name: &str) {
        self.list.retain(|a| !a.name.eq_ignore_ascii_case(name));
        self.save();
    }

    pub fn lookup(&self, name: &str) -> Option<Account> {
        self.find(name).map(|i| self.list[i].clone())
    }

    pub fn matches(a: &Account, password: &str) -> bool {
        match &a.password {
            Some(p) => same_bytes(p.as_bytes(), password.as_bytes()),
            None => false,
        }
    }

    /// Record the outcome of a check. Counts failures; the fifth in a row disables the account.
    pub fn record(&mut self, name: &str, good: bool) -> Login {
        let Some(i) = self.find(name) else { return Login::Unknown };
        let a = &mut self.list[i];
        if a.disabled {
            return Login::Disabled;
        }
        if good {
            if a.fails != 0 {
                a.fails = 0;
                self.save();
            }
            return Login::Ok(self.list[i].role);
        }
        a.fails += 1;
        let disabled_now = a.fails >= MAX_FAILS;
        if disabled_now {
            a.disabled = true;
        }
        self.save();
        Login::BadPassword { disabled_now }
    }

    #[cfg(test)]
    pub fn verify(&mut self, name: &str, password: &str) -> Login {
        match self.lookup(name) {
            None => Login::Unknown,
            Some(a) if a.disabled => Login::Disabled,
            Some(a) => {
                let good = Self::matches(&a, password);
                self.record(name, good)
            }
        }
    }
}

/// One failed portal login, for the admin Logs tab.
#[derive(Clone, Debug)]
pub struct FailEntry {
    pub ts: u64,
    pub name: String,
    pub ip: String,
    pub reason: String,
}

/// Failed logins only. Kept in memory (newest last, at most MAX_LOG) and mirrored to a file that is
/// emptied each time the app starts, so it never grows without bound.
pub struct FailLog {
    pub entries: Vec<FailEntry>,
    path: PathBuf,
}

pub const MAX_LOG: usize = 1000;

fn clean(s: &str) -> String {
    s.chars().take(40).map(|c| if c.is_control() { '?' } else { c }).collect()
}

impl FailLog {
    pub fn new(dir: &Path) -> FailLog {
        let path = dir.join("failed-logins.log");
        let _ = fs::write(&path, "");
        FailLog { entries: vec![], path }
    }

    pub fn push(&mut self, ts: u64, name: &str, ip: &str, reason: &str) {
        self.entries.push(FailEntry { ts, name: clean(name), ip: ip.to_string(), reason: reason.to_string() });
        if self.entries.len() > MAX_LOG {
            let extra = self.entries.len() - MAX_LOG;
            self.entries.drain(..extra);
        }
        self.save();
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.save();
    }

    fn save(&self) {
        let text: String = self.entries.iter().map(|e| format!("{}\t{}\t{}\t{}\n", e.ts, e.name, e.ip, e.reason)).collect();
        let _ = fs::write(&self.path, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh(tag: &str) -> Accounts {
        let d = std::env::temp_dir().join(format!("slnas-acc-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        Accounts::load(&d).0
    }

    #[test]
    fn create_login_and_persist() {
        let mut a = fresh("a");
        a.add("Anna", Role::Editor, "x").unwrap(); // any password, even a one-letter one
        assert_eq!(a.verify("anna", "x"), Login::Ok(Role::Editor));
        assert_eq!(a.verify("Anna", "wrong"), Login::BadPassword { disabled_now: false });
        assert_eq!(a.verify("Anna", "X"), Login::BadPassword { disabled_now: false });
        assert_eq!(a.verify("nobody", "x"), Login::Unknown);
        let dir = a.path.parent().unwrap().to_path_buf();
        let (mut b, w) = Accounts::load(&dir);
        assert!(w.is_none());
        assert_eq!(b.verify("anna", "x"), Login::Ok(Role::Editor));
        assert_eq!(b.lookup("anna").unwrap().password.as_deref(), Some("x"));
        assert!(a.add("anna2", Role::Viewer, "").is_err(), "empty password is refused");
    }

    #[test]
    fn five_failures_disable_and_success_resets() {
        let mut a = fresh("b");
        a.add("bob", Role::Viewer, "pw").unwrap();
        for _ in 0..4 {
            assert_eq!(a.verify("bob", "x"), Login::BadPassword { disabled_now: false });
        }
        assert_eq!(a.verify("bob", "pw"), Login::Ok(Role::Viewer)); // resets the count
        for _ in 0..4 {
            a.verify("bob", "x");
        }
        assert_eq!(a.verify("bob", "x"), Login::BadPassword { disabled_now: true });
        assert_eq!(a.verify("bob", "pw"), Login::Disabled);
        a.set_disabled("bob", false);
        assert_eq!(a.verify("bob", "pw"), Login::Ok(Role::Viewer));
    }

    #[test]
    fn change_password_and_names() {
        let mut a = fresh("c");
        a.add("cy", Role::Viewer, "old").unwrap();
        assert!(a.set_password("cy", "").is_err());
        a.set_password("cy", "a new one with spaces!").unwrap();
        assert_eq!(a.verify("cy", "old"), Login::BadPassword { disabled_now: false });
        assert_eq!(a.verify("cy", "a new one with spaces!"), Login::Ok(Role::Viewer));
        assert!(a.add("CY", Role::Editor, "p").is_err());
        assert!(a.add("bad name!", Role::Editor, "p").is_err());
        assert!(a.add("", Role::Editor, "p").is_err());
    }

    #[test]
    fn old_hash_only_accounts_cannot_log_in_until_a_password_is_set() {
        let mut a = fresh("d");
        let old = r#"{"list":[{"name":"legacy","role":"Viewer","salt":"00","hash":"11","disabled":false,"fails":0}]}"#;
        fs::write(&a.path, old).unwrap();
        let dir = a.path.parent().unwrap().to_path_buf();
        let (mut b, w) = Accounts::load(&dir);
        assert!(w.is_none());
        assert_eq!(b.lookup("legacy").unwrap().password, None);
        assert_eq!(b.verify("legacy", ""), Login::BadPassword { disabled_now: false });
        assert_eq!(b.verify("legacy", "11"), Login::BadPassword { disabled_now: false });
        b.set_password("legacy", "fresh").unwrap();
        assert_eq!(b.verify("legacy", "fresh"), Login::Ok(Role::Viewer));
        let _ = &mut a;
    }

    #[test]
    fn fail_log_is_capped_and_cleaned() {
        let d = std::env::temp_dir().join(format!("slnas-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let mut l = FailLog::new(&d);
        for i in 0..(MAX_LOG + 5) {
            l.push(i as u64, "a\nb", "1.2.3.4", "wrong password");
        }
        assert_eq!(l.entries.len(), MAX_LOG);
        assert_eq!(l.entries[0].ts, 5);
        assert_eq!(l.entries[0].name, "a?b");
        assert_eq!(fs::read_to_string(d.join("failed-logins.log")).unwrap().lines().count(), MAX_LOG);
        let _ = FailLog::new(&d); // a new start empties the file
        assert_eq!(fs::read_to_string(d.join("failed-logins.log")).unwrap(), "");
    }

}
