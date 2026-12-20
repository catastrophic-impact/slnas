# SLNAS

A home NAS in one file, for people who just want to share folders from a Linux desktop or a spare laptop.

SLNAS is a portable AppImage. Double-click it and a dark admin window opens on the computer that holds your files. From there you pick which folders to mirror to a backup-style drive and which folders to share with the other phones, tablets and computers on your home network. Those devices open a web page, sign in, and browse, download, stream music and video, upload files and even play retro games in the browser. When you close SLNAS, the web page goes away with it. There is no daemon, no installer and nothing in your home folder.

> **Status:** early (version 0.2.0). It works on the developer's machines, but it has had little real-world testing. Read the [limits](#limits-and-things-to-know) before you rely on it, and keep real backups of anything important.

## Contents

- [What it does](#what-it-does)
- [Quick start](#quick-start)
- [The admin window](#the-admin-window)
- [The web portal](#the-web-portal)
- [Folder types and accounts](#folder-types-and-accounts)
- [Games in the browser](#games-in-the-browser)
- [Video conversion](#video-conversion)
- [Network, firewall and certificates](#network-firewall-and-certificates)
- [Where your data lives](#where-your-data-lives)
- [Security model](#security-model)
- [Limits and things to know](#limits-and-things-to-know)
- [Building from source](#building-from-source)
- [Third-party software](#third-party-software)
- [License](#license)

## What it does

- **Mirrors folders to a Mirror Drive.** Choose a drive (ideally an external one you can unplug) and any number of folders. SLNAS copies new and changed files about every five minutes and removes from the mirror what you removed from the source folder. Many safeguards stop it from deleting anything when a drive is unplugged or a folder suddenly looks empty (see [Security model](#security-model)).
- **Shares folders on your network.** Each shared folder has a type that decides what people can do with it.
- **Streams video and music** to a browser, with seeking, a playlist for the folder and "play next".
- **Lets trusted people upload and manage files** in Storage folders, with a trash that only you can empty.
- **Plays retro games in the browser** using the bundled EmulatorJS, with no internet needed.
- **Converts videos on the fly** when a browser cannot play their sound or picture format.
- **Runs only while the window is open.** Quit SLNAS and nothing is listening any more.

SLNAS is built for a trusted home network. It is not meant to be put on the internet.

## Quick start

1. Download `SLNAS-0.2.0-x86_64.AppImage`, make it executable and run it:
   ```sh
   chmod +x SLNAS-0.2.0-x86_64.AppImage
   ./SLNAS-0.2.0-x86_64.AppImage
   ```
   Your desktop needs the usual GUI libraries (X11 or Wayland, GL, `libxkbcommon`) and `libfuse2` to run AppImages. On a system without FUSE, run it with `--appimage-extract-and-run`.
2. **Drives tab:** pick a Mirror Drive if you want mirroring. The drive must be mounted (open it in your file manager once).
3. **Mirror tab:** add the folders to mirror.
4. **Sharing tab:** add the folders to share and choose a type for each.
5. **Accounts tab:** create at least one account and type its password.
6. On another device on the same network, open the address shown at the top of the window, for example `https://192.168.1.20:8443`. Include `https://` and the port. Your browser will warn about the certificate the first time. See [certificates](#network-firewall-and-certificates) for how to avoid that.

If another device cannot connect, check that it is on the same network (not a guest Wi-Fi) and look at the **Network** tab for your firewall.

## The admin window

Everything is configured in the native window on the host computer. There is no remote administration, so someone on the network can never change your settings.

| Tab | What it is for |
| --- | --- |
| **Mirror** | Folders to mirror, sync status, "Sync all now", pause, interval, and approval of large deletions. When a folder is first mirrored into a place that already has files, you see what would stay, be replaced and be deleted before anything happens. |
| **Status** | Live progress of the running sync with a "Stop after this file" button, web portal activity (downloads, streaming, uploads, video conversions), drive space bars and recent history. |
| **Sharing** | Choose shared folders and their type, change a type, stop sharing, empty the trash of Storage folders. |
| **Drives** | Lists drives (marking the operating system drive and internal or external ones), picks the Mirror Drive and the folder on it that holds the copies, mounts known drives that are plugged in but not mounted, and offers Safe unmount for any drive that is not part of the operating system. |
| **Accounts** | Create accounts, show or change passwords, set the role, disable or delete accounts. |
| **Network** | Certificate details and reset, firewall detection with copy-and-paste commands. |
| **Logs** | Failed web logins since the app started. |
| **About** | A short explanation of how mirroring works, how to start SLNAS automatically, and where SLNAS keeps its data. |

Quit SLNAS with the Quit button. A second copy started from the same folder refuses to run, so two copies can never sync at the same time.

## The web portal

Other devices use a normal browser. The portal is dark, works well on phones and has these parts:

- **Home:** the shared folders you may open.
- **Folder pages:** folders first, then files. Files download with seeking support. Only a short list of safe file types (media, images, plain text) is shown inline. Everything else, including HTML, SVG and PDF, is download-only, so a shared file can never run as a web page inside the portal.
- **Player:** video and audio with previous and next, "play next automatically" and a list of the folder's media.
- **Emulator page** for Emulation folders.
- **Set up this device:** an optional page that installs the certificate (see below).

Sessions last 12 hours. Signing out ends them immediately, and so does disabling or deleting an account.

## Folder types and accounts

You choose a type for every shared folder. Folders you do not share stay invisible, and the Mirror Drive is never visible remotely.

| Type | What people can do |
| --- | --- |
| **Data** | Browse and download. |
| **Video** | Browse, download, play in the browser. |
| **Music** | Browse, download, play in the browser. |
| **Emulation** | Browse, download, play games in the browser. |
| **Storage** | Everything above for media, plus upload, create folders, rename and delete (Editors only). |

Storage is the only writable type, and only for **Editor** accounts. **Viewer** accounts can read everything and change nothing.

Storage details:

- Uploads never replace a file. If the name exists, the new file becomes `name (2).ext`.
- An upload is refused if it will not fit on the drive (with a safety margin), and half-finished uploads are cleaned up.
- **Delete moves things to a hidden `.slnas-trash` folder** inside the shared folder. Only the admin window can empty it ("Empty trash" in the Sharing tab).
- Hidden files (names starting with a dot) are never listed or served.

Accounts are created in the admin window. You type each password yourself; there are no complexity rules. Passwords are stored readable in `accounts.json` (readable only by your user) so you can show and edit them later in the window. This is a deliberate trade-off for a family network, not a design for hostile environments. Five wrong passwords in a row disable the account until you re-enable it.

## Games in the browser

Emulation folders play games with [EmulatorJS](https://emulatorjs.org) 4.2.3, bundled inside the AppImage so it works without internet. Saves stay in each browser on each device.

**Systems:** NES, Super Nintendo, Game Boy / Color, Game Boy Advance, Nintendo 64, Nintendo DS, PlayStation, PlayStation Portable, Sega Genesis / Mega Drive, Master System, Game Gear, PC Engine / TurboGrafx-16, Atari 2600, 5200, 7800 and Lynx, Neo Geo Pocket, WonderSwan, Virtual Boy and ColecoVision. Arcade, Sega CD and Saturn are not included.

SLNAS picks the system from the file type. For ambiguous files (`.zip`, `.7z`, `.iso`, `.bin`, `.pbp`) it looks at folder names such as `PSP`, `Game Boy Advance` or `Genesis`, and otherwise asks you. Use "Wrong system? Change" on the game page to override.

**Disc games:** a `.cue` file plays like any other game. Keep its `.bin` files next to it. The browser loads them and packs them for the emulator. Large discs use a lot of memory on a phone, and `.chd` files are lighter.

**BIOS files:** create a folder named `BIOS` inside the shared folder and name each file after the system, for example `psx.bin`, `lynx.rom`, `atari5200.rom`, `atari7800.rom`, `nds.bin` or `gba.bin`. The game page uses it automatically and tells you when a system needs one and none is found. You must supply your own BIOS files and ROMs. SLNAS does not include any.

PSP games need browser threads, which require a fully secure connection. Install the certificate on the device (below) for the best chance. N64, DS and PSP can be slow on phones.

## Video conversion

Many movie files carry sound or picture formats that browsers cannot play (for example E-AC3 or DTS sound, or HEVC video). SLNAS bundles [ffmpeg](https://ffmpeg.org) and converts such videos **while streaming**:

- Unsupported sound is converted to AAC. If the picture is already fine it is copied untouched, which is cheap.
- Unsupported pictures are converted to H.264 (at most 1080p wide), which uses real CPU on the server.
- Nothing is saved to disk. Closing the page or moving to another page stops the conversion immediately.
- At most two conversions run at once.
- Converted videos have their own seek slider.
- Every video page also offers a "Play a converted version" link.

iPhone and iPad Safari may refuse converted streams because they insist on byte-range requests.

## Network, firewall and certificates

**Ports:** the portal listens on **8443** (HTTPS). An optional device-setup page listens on plain HTTP port **8080**. Both accept only connections from the same machine or from private networks. Anything else gets a 403, even if a router forwards the port.

**Firewall:** the Network tab detects `ufw` and `firewalld` and shows copy-and-paste commands that open the two ports to your local network only, turn the firewall on and undo the rule. SLNAS never changes your firewall and never asks for your password.

**Certificates:** on first start SLNAS creates its own small certificate authority and a server certificate signed by it. The authority is restricted to private network addresses, `localhost` and `.local` names, so it cannot vouch for real websites. The server certificate lasts a year and renews itself automatically (it is also re-issued when your address changes). The Network tab shows the dates and has a "Reset certificates" button.

Without installing anything, browsers show a one-time warning that you can click through. To remove the warning, open `http://<server>:8080/` (or the "Set up this device" link on the login page) on the device and follow the steps for iPhone, Android, Windows, Mac or Linux. Installing the certificate is optional.

## Where your data lives

Everything SLNAS keeps sits in a `slnas-data` folder **next to the AppImage**. Nothing is written to `~/.config` or elsewhere in your home folder.

| File | Contents |
| --- | --- |
| `config.json` | Mirrors, shares, Mirror Drive, interval. |
| `accounts.json` | Accounts and passwords (mode 0600). |
| `ca-cert.pem`, `ca-key.pem`, `cert.pem`, `key.pem`, `cert-meta.json` | Certificates (keys are mode 0600). |
| `failed-logins.log` | Failed logins; emptied at every start. |
| `lock` | Prevents a second copy from running. |

Keep the AppImage somewhere that is not itself inside a shared or mirrored folder. SLNAS refuses to share a folder that contains its own data.

Drives are identified by filesystem UUID plus a path on the drive, so a drive keeps working when it is unplugged and replugged under a different name. The Mirror Drive carries a small marker file that SLNAS writes only when you click to choose it, and every sync checks it.

## Security model

SLNAS is meant for a home network and aims to be careful, not hardened.

- **Local network only.** Requests from non-private addresses are refused. Never port-forward the portal to the internet.
- **Admin only on the host.** The portal cannot change settings, accounts or shares.
- **Login required** for every folder and file, with lockout after five failed passwords and a log tab. Cookies are `HttpOnly`, `Secure` and `SameSite=Strict`.
- **No escaping the share.** Paths with `..`, hidden files and symlinks that point outside the shared folder are refused. Files are served with `Content-Security-Policy: sandbox` and `nosniff`.
- **Writes are narrow.** Only Editors, only in Storage folders, only with a deliberate request from the portal's own pages, never overwriting, deletes only to a trash.
- **Mirroring safeguards:** symbolic links and special files are skipped, never followed; unreadable folders block all deletions in that run; copies go through a temporary file and an atomic rename; deletions need approval when a source looks empty or when more than 20% (and more than 10 files) would go; a missing or unmarked drive means nothing is touched.
- **Passwords are stored readable** by design (see above). Anyone who can read the `slnas-data` folder on the host can read them.

## Limits and things to know

- **A mirror is not a backup by itself.** If a file is deleted or damaged in the source, the mirror copy follows within minutes. It becomes a backup when you stop it from following: use **Safe unmount** in the Drives tab, unplug the Mirror Drive and keep it somewhere safe. To keep several dated copies, stop mirroring, choose a new folder on the Mirror Drive in the Drives tab (for example `Backups/2026-12`) and mirror again; the old folder stays as it is. SLNAS never automates this. A Storage folder can also be mirrored, at your own risk.
- **Starting SLNAS automatically.** SLNAS does not set this up (it never writes outside its own folder). Most desktop environments (KDE Plasma, GNOME, Xfce, Cinnamon, MATE and others) can start a program when you log in: open their settings (often called Autostart or Startup Applications) and add the SLNAS AppImage.
- Two folders with the same name cannot both be mirrored (they would share one place on the Mirror Drive); rename one and add it again.
- FAT32 drives cannot hold files over 4 GB. FAT32, exFAT and NTFS drives do not keep Linux permissions; SLNAS warns you when you choose such a drive.
- Only **x86-64 Linux** AppImages are built.
- Drives mounted as bind mounts or Btrfs subvolumes are listed as unsupported. Network drives and RAM disks are refused.
- Mirroring to FAT, exFAT or NTFS skips file names those systems forbid, and reports them.
- The OS drive can be a mirror *source* but never the Mirror Drive, and system folders such as `/` and `/home` cannot be sources.
- Folder zip downloads are not available yet. Files download one at a time.
- Game saves live in the browser, not on the server.
- N64, DS and PSP games, and HEVC-to-H.264 conversion, can be too heavy for weak phones or servers.
- SLNAS never mounts drives for you. Mount them in your file manager first.

## Building from source

The app is Rust (`app/`), built into an AppImage by scripts in `packaging/`. The project builds inside an Ubuntu 22.04 container so the result runs on as many distributions as possible; the scripts assume a `bash` shell, a Rust toolchain (via `rustup`) and these tools: `curl`, `wget`, `tar`, `xz`, `sha256sum`, `pkg-config` and `libssl-dev`.

```sh
# unit and router tests
cd app && cargo test

# full AppImage (downloads pinned EmulatorJS, its cores and ffmpeg, verifies their SHA-256 sums)
packaging/build-appimage.sh      # output: dist/SLNAS-<version>-x86_64.AppImage
```

A few tests convert real video with ffmpeg and are skipped when no `ffmpeg` is on `PATH` (set `SLNAS_TEST_FFMPEG` to point at one).

Command-line flags for the binary: `--no-gui` (run the portal and sync without a window), `--list-drives`, `--which-drive PATH`.

Downloads used by the build are pinned by checksum: the build fails rather than using a file that does not match. If the upstream ffmpeg site publishes a newer "release" file, update the URL and checksum in `packaging/fetch-ffmpeg.sh` on purpose.

## Third-party software

- **[EmulatorJS](https://emulatorjs.org)** 4.2.3 and its libretro cores (GPL-3, individual cores have their own licenses, some with non-commercial terms). A notice file is included in the AppImage.
- **[FFmpeg](https://ffmpeg.org)** 7.0.2, a static GPLv3 build by John Van Sickle, unmodified, run as a separate program. License text and a notice are included in the AppImage.
- **[DejaVu Sans](https://dejavu-fonts.github.io)** is embedded for the interface and the portal (free license).
- Rust crates including `egui`/`eframe`, `axum`, `rustls`, `rcgen` and `tokio`; see `app/Cargo.lock` for the full list.

SLNAS ships no games, ROMs or BIOS files. You are responsible for having the right to use the ones you add.

## License

SLNAS is licensed under the **GNU General Public License v3.0**. See [LICENSE](LICENSE).
