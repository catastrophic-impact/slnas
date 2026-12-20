//! The portal's certificates: a private CA created on first start (kept next to the app, usable only
//! for private network addresses) and a short-lived server certificate signed by it. Devices that
//! install the CA stop showing warnings; devices that don't can still click through the warning.

use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType, ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, KeyPair,
    KeyUsagePurpose, NameConstraints, SanType,
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    net::IpAddr,
    path::{Path, PathBuf},
    str::FromStr,
    time::{SystemTime, UNIX_EPOCH},
};
use time::{Duration, OffsetDateTime};

const CA_YEARS_DAYS: i64 = 3650;
const LEAF_DAYS: i64 = 365;
/// Renew the server certificate when it has less than this left.
const RENEW_WITHIN_SECS: u64 = 30 * 86400;
/// The only addresses the CA may ever vouch for.
const PRIVATE_NETS: [&str; 8] = ["127.0.0.0/8", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "169.254.0.0/16", "::1/128", "fc00::/7", "fe80::/10"];

#[derive(Serialize, Deserialize, Default, PartialEq, Debug, Clone)]
pub struct Meta {
    pub ca_not_before: u64,
    pub ca_not_after: u64,
    pub leaf_not_after: u64,
    pub names: Vec<String>,
}

pub struct Info {
    pub ca_expires: u64,
    pub leaf_expires: u64,
    pub names: Vec<String>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn dt(secs: u64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(secs as i64).unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

fn write_private(path: &Path, data: &str) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(data.as_bytes())?;
    f.sync_all()?;
    fs::rename(tmp, path)
}

fn is_private(ip: IpAddr) -> bool {
    crate::web::is_local_network(ip)
}

/// What the server certificate must cover right now.
pub fn wanted_names(hostname: Option<&str>, ip: Option<IpAddr>) -> Vec<String> {
    let mut v = vec!["localhost".to_string(), "127.0.0.1".to_string()];
    if let Some(h) = hostname {
        let h = h.trim().to_lowercase();
        let ok = !h.is_empty() && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
        if ok {
            if h.ends_with(".local") {
                v.push(h);
            } else if !h.contains('.') {
                v.push(format!("{h}.local"));
            }
        }
    }
    if let Some(ip) = ip {
        if is_private(ip) && !v.contains(&ip.to_string()) {
            v.push(ip.to_string());
        }
    }
    v
}

fn ca_params(meta: &Meta) -> Result<CertificateParams, rcgen::Error> {
    let mut p = CertificateParams::new(Vec::<String>::new())?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "SLNAS Local CA");
    dn.push(DnType::OrganizationName, "SLNAS");
    p.distinguished_name = dn;
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    p.not_before = dt(meta.ca_not_before);
    p.not_after = dt(meta.ca_not_after);
    let mut permitted = vec![GeneralSubtree::DnsName("localhost".into()), GeneralSubtree::DnsName("local".into())];
    for n in PRIVATE_NETS {
        permitted.push(GeneralSubtree::IpAddress(CidrSubnet::from_str(n).map_err(|_| rcgen::Error::CouldNotParseCertificate)?));
    }
    p.name_constraints = Some(NameConstraints { permitted_subtrees: permitted, excluded_subtrees: vec![] });
    Ok(p)
}

fn read_meta(dir: &Path) -> Option<Meta> {
    serde_json::from_str(&fs::read_to_string(dir.join("cert-meta.json")).ok()?).ok()
}

fn write_meta(dir: &Path, m: &Meta) -> io::Result<()> {
    write_private(&dir.join("cert-meta.json"), &serde_json::to_string_pretty(m).unwrap_or_default())
}

/// Make sure a CA and a valid server certificate exist; returns the server certificate and key paths.
pub fn ensure(dir: &Path, names: &[String]) -> Result<(PathBuf, PathBuf), String> {
    ensure_at(dir, names, now())
}

pub fn ensure_at(dir: &Path, names: &[String], at: u64) -> Result<(PathBuf, PathBuf), String> {
    let (ca_cert_p, ca_key_p) = (dir.join("ca-cert.pem"), dir.join("ca-key.pem"));
    let (cert_p, key_p) = (dir.join("cert.pem"), dir.join("key.pem"));
    let e = |x: &dyn std::fmt::Display| x.to_string();

    let mut meta = read_meta(dir).unwrap_or_default();
    let ca_ok = ca_cert_p.is_file() && ca_key_p.is_file() && meta.ca_not_after > at + RENEW_WITHIN_SECS && meta.ca_not_before > 0;
    let ca_key;
    if ca_ok {
        ca_key = KeyPair::from_pem(&fs::read_to_string(&ca_key_p).map_err(|x| e(&x))?).map_err(|x| e(&x))?;
    } else {
        // New CA (first start, a reset, or a CA close to expiring): everything signed by the old one is replaced.
        ca_key = KeyPair::generate().map_err(|x| e(&x))?;
        meta = Meta { ca_not_before: at.saturating_sub(86400), ca_not_after: at + CA_YEARS_DAYS as u64 * 86400, leaf_not_after: 0, names: vec![] };
        let cert = ca_params(&meta).map_err(|x| e(&x))?.self_signed(&ca_key).map_err(|x| e(&x))?;
        write_private(&ca_key_p, &ca_key.serialize_pem()).map_err(|x| e(&x))?;
        write_private(&ca_cert_p, &cert.pem()).map_err(|x| e(&x))?;
    }
    let leaf_ok = cert_p.is_file() && key_p.is_file() && meta.leaf_not_after > at + RENEW_WITHIN_SECS && meta.names == names;
    if leaf_ok {
        return Ok((cert_p, key_p));
    }
    let ca_cert = ca_params(&meta).map_err(|x| e(&x))?.self_signed(&ca_key).map_err(|x| e(&x))?;
    let mut p = CertificateParams::new(Vec::<String>::new()).map_err(|x| e(&x))?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "SLNAS");
    p.distinguished_name = dn;
    p.subject_alt_names = names
        .iter()
        .map(|n| match IpAddr::from_str(n) {
            Ok(ip) => SanType::IpAddress(ip),
            Err(_) => SanType::DnsName(n.clone().try_into().expect("names are plain ASCII")),
        })
        .collect();
    p.is_ca = IsCa::NoCa;
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    p.not_before = dt(at.saturating_sub(86400));
    let na = at + LEAF_DAYS as u64 * 86400;
    p.not_after = dt(na).min(dt(meta.ca_not_after) - Duration::seconds(1));
    let leaf_key = KeyPair::generate().map_err(|x| e(&x))?;
    let leaf = p.signed_by(&leaf_key, &ca_cert, &ca_key).map_err(|x| e(&x))?;
    write_private(&key_p, &leaf_key.serialize_pem()).map_err(|x| e(&x))?;
    // The chain file carries only the server certificate; devices get the CA separately.
    write_private(&cert_p, &leaf.pem()).map_err(|x| e(&x))?;
    meta.leaf_not_after = na;
    meta.names = names.to_vec();
    write_meta(dir, &meta).map_err(|x| e(&x))?;
    Ok((cert_p, key_p))
}

/// The CA certificate, to hand to devices. Never the key.
pub fn ca_pem(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join("ca-cert.pem")).ok()
}

pub fn info(dir: &Path) -> Option<Info> {
    let m = read_meta(dir)?;
    Some(Info { ca_expires: m.ca_not_after, leaf_expires: m.leaf_not_after, names: m.names })
}

/// Delete the CA and server certificate. The next start creates new ones (and devices must install the new CA).
pub fn reset(dir: &Path) {
    for f in ["ca-cert.pem", "ca-key.pem", "cert.pem", "key.pem", "cert-meta.json"] {
        let _ = fs::remove_file(dir.join(f));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("slnas-cert-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn names() -> Vec<String> {
        wanted_names(Some("Media-PC"), Some("192.168.1.20".parse().unwrap()))
    }

    #[test]
    fn names_are_limited_to_private_addresses() {
        assert_eq!(names(), vec!["localhost", "127.0.0.1", "media-pc.local", "192.168.1.20"]);
        assert_eq!(wanted_names(Some("bad name!"), Some("8.8.8.8".parse().unwrap())), vec!["localhost", "127.0.0.1"]);
        assert_eq!(wanted_names(Some("evil.example.com"), None).len(), 2);
    }

    #[test]
    fn files_private_and_reused_until_something_changes() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmp("reuse");
        let n = names();
        let t0 = 1_800_000_000;
        ensure_at(&d, &n, t0).unwrap();
        for f in ["ca-key.pem", "key.pem", "cert-meta.json"] {
            assert_eq!(fs::metadata(d.join(f)).unwrap().permissions().mode() & 0o777, 0o600, "{f}");
        }
        let (ca1, leaf1) = (fs::read(d.join("ca-cert.pem")).unwrap(), fs::read(d.join("cert.pem")).unwrap());
        ensure_at(&d, &n, t0 + 86400 * 100).unwrap();
        assert_eq!(fs::read(d.join("cert.pem")).unwrap(), leaf1, "unchanged names and plenty of time left");
        // expiring soon: new leaf, same CA
        ensure_at(&d, &n, t0 + 86400 * 340).unwrap();
        assert_ne!(fs::read(d.join("cert.pem")).unwrap(), leaf1);
        assert_eq!(fs::read(d.join("ca-cert.pem")).unwrap(), ca1);
        // address changed: new leaf, same CA
        let leaf2 = fs::read(d.join("cert.pem")).unwrap();
        let n2 = wanted_names(Some("Media-PC"), Some("10.0.0.7".parse().unwrap()));
        ensure_at(&d, &n2, t0 + 86400 * 341).unwrap();
        assert_ne!(fs::read(d.join("cert.pem")).unwrap(), leaf2);
        assert_eq!(fs::read(d.join("ca-cert.pem")).unwrap(), ca1);
        assert_eq!(info(&d).unwrap().names, n2);
        // reset removes everything and the next start makes a new CA
        reset(&d);
        assert!(!d.join("ca-key.pem").exists() && info(&d).is_none());
        ensure_at(&d, &n, t0 + 86400 * 342).unwrap();
        assert_ne!(fs::read(d.join("ca-cert.pem")).unwrap(), ca1);
        // an old plain self-signed pair without our records is replaced
        fs::write(d.join("cert-meta.json"), "").unwrap();
        fs::write(d.join("cert.pem"), "old").unwrap();
        ensure_at(&d, &n, t0 + 86400 * 343).unwrap();
        assert!(fs::read_to_string(d.join("cert.pem")).unwrap().contains("BEGIN CERTIFICATE"));
        let _ = fs::remove_dir_all(&d);
    }

    fn openssl(args: &[&str]) -> Option<(bool, String)> {
        let o = Command::new("openssl").args(args).output().ok()?;
        Some((o.status.success(), String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr)))
    }

    #[test]
    fn chain_verifies_and_the_ca_cannot_vouch_for_the_internet() {
        let d = tmp("chain");
        let (cert, _) = ensure(&d, &names()).unwrap();
        let (ca, cert) = (d.join("ca-cert.pem"), cert);
        let Some((ok, out)) = openssl(&["verify", "-CAfile", ca.to_str().unwrap(), "-verify_ip", "192.168.1.20", cert.to_str().unwrap()]) else {
            eprintln!("openssl not installed; skipping");
            return;
        };
        assert!(ok, "{out}");
        let (ok, out) = openssl(&["verify", "-CAfile", ca.to_str().unwrap(), "-verify_ip", "8.8.8.8", cert.to_str().unwrap()]).unwrap();
        assert!(!ok, "wrong address must fail: {out}");
        // a certificate for a public name signed by our CA must be rejected by name constraints
        let kp = KeyPair::generate().unwrap();
        let meta = read_meta(&d).unwrap();
        let ca_key = KeyPair::from_pem(&fs::read_to_string(d.join("ca-key.pem")).unwrap()).unwrap();
        let ca_cert = ca_params(&meta).unwrap().self_signed(&ca_key).unwrap();
        let mut p = CertificateParams::new(vec!["bank.example.com".to_string()]).unwrap();
        p.not_before = dt(now() - 86400);
        p.not_after = dt(now() + 86400 * 30);
        let evil = p.signed_by(&kp, &ca_cert, &ca_key).unwrap();
        let evil_p = d.join("evil.pem");
        fs::write(&evil_p, evil.pem()).unwrap();
        let (ok, out) = openssl(&["verify", "-CAfile", ca.to_str().unwrap(), evil_p.to_str().unwrap()]).unwrap();
        assert!(!ok && out.contains("permitted subtree"), "{out}");
        let _ = fs::remove_dir_all(&d);
    }
}
