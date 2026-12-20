//! Firewall help: detect ufw / firewalld and build copy-paste commands. SLNAS never changes the
//! firewall itself and never asks for a password; the user runs the commands in a terminal.

use std::{
    net::IpAddr,
    path::Path,
    process::{Command, Stdio},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tool {
    Ufw,
    Firewalld,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Tool::Ufw => "ufw",
            Tool::Firewalld => "firewalld",
        }
    }
}

/// A detected firewall tool and whether its service is running (None when that cannot be told).
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub tool: Tool,
    pub running: Option<bool>,
}

fn installed(bin: &str) -> bool {
    let mut dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    for d in ["/usr/sbin", "/sbin", "/usr/bin", "/bin"] {
        dirs.push(d.into());
    }
    dirs.iter().any(|d| Path::new(d).join(bin).is_file())
}

fn service_running(unit: &str) -> Option<bool> {
    Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()
        .map(|s| s.success())
}

/// Read-only checks (file lookups and `systemctl is-active`); needs no special rights.
pub fn detect() -> Vec<Found> {
    let mut v = vec![];
    if installed("ufw") {
        v.push(Found { tool: Tool::Ufw, running: service_running("ufw") });
    }
    if installed("firewall-cmd") {
        v.push(Found { tool: Tool::Firewalld, running: service_running("firewalld") });
    }
    v
}

/// "192.168.1.0/24" for a home-style address. Assumes a /24 network, which is what home routers use.
pub fn subnet_of(ip: IpAddr) -> Option<String> {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            Some(format!("{}.{}.{}.0/24", o[0], o[1], o[2]))
        }
        IpAddr::V6(_) => None,
    }
}

pub struct Cmds {
    pub allow: String,
    pub remove: String,
    pub turn_on: String,
    pub warning: &'static str,
}

pub fn commands(tool: Tool, subnet: &str, ports: &[u16]) -> Cmds {
    let list = ports.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(",");
    let rich = |verb: &str| {
        let mut parts: Vec<String> = ports
            .iter()
            .map(|port| format!("sudo firewall-cmd --permanent --{verb}-rich-rule='rule family=\"ipv4\" source address=\"{subnet}\" port port=\"{port}\" protocol=\"tcp\" accept'"))
            .collect();
        parts.push("sudo firewall-cmd --reload".into());
        parts.join(" && ")
    };
    match tool {
        Tool::Ufw => Cmds {
            allow: format!("sudo ufw allow from {subnet} to any port {list} proto tcp comment 'SLNAS'"),
            remove: format!("sudo ufw delete allow from {subnet} to any port {list} proto tcp"),
            turn_on: "sudo ufw enable".into(),
            warning: "Turning the firewall on blocks everything that is not allowed. If you also reach this computer in other ways (for example SSH on port 22), allow those first, then turn the firewall on.",
        },
        Tool::Firewalld => Cmds {
            allow: rich("add"),
            remove: rich("remove"),
            turn_on: "sudo systemctl enable --now firewalld".into(),
            warning: "Turning the firewall on blocks services that are not allowed. If you also reach this computer in other ways (for example SSH), allow those first, then turn the firewall on.",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnet_from_address() {
        assert_eq!(subnet_of("192.168.1.20".parse().unwrap()).as_deref(), Some("192.168.1.0/24"));
        assert_eq!(subnet_of("10.0.3.7".parse().unwrap()).as_deref(), Some("10.0.3.0/24"));
        assert_eq!(subnet_of("fd00::1".parse().unwrap()), None);
    }

    #[test]
    fn commands_limit_the_rule_to_the_local_network() {
        let u = commands(Tool::Ufw, "192.168.1.0/24", &[8443, 8080]);
        assert_eq!(u.allow, "sudo ufw allow from 192.168.1.0/24 to any port 8443,8080 proto tcp comment 'SLNAS'");
        assert_eq!(u.remove, "sudo ufw delete allow from 192.168.1.0/24 to any port 8443,8080 proto tcp");
        let f = commands(Tool::Firewalld, "192.168.1.0/24", &[8443, 8080]);
        assert!(f.allow.contains("source address=\"192.168.1.0/24\"") && f.allow.contains("port=\"8443\"") && f.allow.contains("port=\"8080\"") && f.allow.ends_with("--reload"));
        assert!(f.remove.contains("--remove-rich-rule"));
        for c in [&u.allow, &u.remove, &f.allow, &f.remove] {
            assert!(!c.contains("0.0.0.0") && !c.contains("anywhere"), "rule must never be open to everyone: {c}");
        }
    }
}
