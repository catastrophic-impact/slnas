mod accounts;
mod browse;
mod certs;
mod config;
mod drives;
mod emu;
mod fsops;
mod firewall;
mod gui;
mod mirror;
mod sync;
mod transcode;
mod web;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

static STOP: AtomicBool = AtomicBool::new(false);

/// Folder holding the AppImage (or the binary when run directly). All state lives under it.
fn base_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("APPIMAGE") {
        if let Some(d) = Path::new(&p).parent() {
            if !d.as_os_str().is_empty() {
                return d.to_path_buf();
            }
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

/// Only one copy may run per folder: two would sync at the same time.
fn lock_instance(dir: &Path) -> Result<fs::File, String> {
    use std::os::fd::AsRawFd;
    let f = fs::OpenOptions::new().write(true).create(true).truncate(false).open(dir.join("lock")).map_err(|e| format!("cannot create lock file: {e}"))?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("SLNAS is already running from this folder. Look for its window, or quit the other copy first.".into());
    }
    Ok(f)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--list-drives") {
        for d in drives::list_drives() {
            println!("{} label={:?} dev={} fs={} mount={} plain_root={}", d.uuid, d.label, d.dev.display(), d.fstype, d.mount_point.display(), d.plain_root);
        }
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--which-drive") {
        let p = args.get(i + 1).map(String::as_str).unwrap_or(".");
        match drives::owner_of(Path::new(p)) {
            Ok((d, rel)) => println!("{} mount={} rel={:?} fs={}", d.uuid, d.mount_point.display(), rel, d.fstype),
            Err(e) => println!("refused: {e}"),
        }
        return;
    }
    let headless = args.iter().any(|a| a == "--no-gui");
    let data = base_dir().join("slnas-data");
    if let Err(e) = fs::create_dir_all(&data) {
        eprintln!("slnas: cannot create {}: {e}", data.display());
        std::process::exit(1);
    }

    let lock = lock_instance(&data);
    let (cfg, warn) = config::load(&data);
    let sh = mirror::Shared::new(data.clone(), cfg);
    if let Some(w) = warn {
        sh.notice.lock().unwrap().push(w);
    }

    let (mut web_handle, mut worker, fatal) = (None, None, lock.as_ref().err().cloned());
    let web_state: Result<String, String> = if fatal.is_some() {
        Err("not started".into())
    } else {
        let w = mirror::worker;
        let s2 = sh.clone();
        worker = Some(std::thread::spawn(move || w(s2)));
        match web::start(sh.clone(), &data, web::PORT) {
            Ok(w) => {
                let url = w.url.clone();
                web_handle = Some(w);
                Ok(url)
            }
            Err(e) => Err(e),
        }
    };

    if headless {
        if let Some(f) = &fatal {
            eprintln!("slnas: {f}");
            std::process::exit(1);
        }
        unsafe {
            libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
            libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        }
        match &web_state {
            Ok(u) => println!("slnas running (no window). Portal: {u}"),
            Err(e) => println!("slnas running (no window). Web portal off: {e}"),
        }
        while !STOP.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(200));
        }
    } else if let Err(e) = gui::run(sh.clone(), web_state, fatal) {
        eprintln!("slnas: could not open the window: {e}");
    }

    sh.stop();
    if let Some(w) = web_handle.take() {
        w.stop();
    }
    if let Some(t) = worker.take() {
        let _ = t.join();
    }
    drop(lock);
}
