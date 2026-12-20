//! Playing videos a browser cannot play on its own: ffmpeg (bundled in the AppImage) converts the
//! sound to AAC, and the picture to H.264 when needed, while the video streams. Nothing is stored.
//! Closing the page drops the stream, which stops ffmpeg.

use std::{
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    process::{Child, ChildStdout, Command},
    sync::OwnedSemaphorePermit,
};
use tokio_util::io::ReaderStream;

/// At most this many conversions run at once.
pub const MAX_CONVERSIONS: usize = 2;

const VIDEO_OK: &[&str] = &["h264", "vp8", "vp9", "av1"];
const AUDIO_OK: &[&str] = &["aac", "mp3", "opus", "vorbis", "flac"];

#[derive(Debug, PartialEq, Default)]
pub struct Probe {
    pub video: Option<String>,
    pub audio: Option<String>,
    pub duration: Option<u64>,
}

impl Probe {
    /// Would a typical browser fail to show or hear this file?
    pub fn needs_conversion(&self) -> bool {
        self.video.as_deref().is_some_and(|v| !VIDEO_OK.contains(&v)) || self.audio.as_deref().is_some_and(|a| !AUDIO_OK.contains(&a))
    }
    pub fn video_ok(&self) -> bool {
        self.video.as_deref().is_some_and(|v| VIDEO_OK.contains(&v))
    }
}

/// The bundled ffmpeg: <AppDir>/usr/share/slnas/ffmpeg/ffmpeg next to usr/bin/slnas.
pub fn find() -> Option<PathBuf> {
    let p = std::env::current_exe().ok()?.parent()?.parent()?.join("share/slnas/ffmpeg/ffmpeg");
    p.is_file().then_some(p)
}

/// Read the codecs and length from the text `ffmpeg -i` prints.
pub fn parse_probe(text: &str) -> Probe {
    let mut p = Probe::default();
    for line in text.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("Duration:") {
            let t = rest.trim().split(',').next().unwrap_or("");
            let parts: Vec<f64> = t.split(':').filter_map(|x| x.parse().ok()).collect();
            if parts.len() == 3 {
                p.duration = Some((parts[0] * 3600.0 + parts[1] * 60.0 + parts[2]) as u64);
            }
        } else if l.starts_with("Stream #") {
            // "Stream #0:1(eng): Audio: eac3, 48000 Hz, ..." ; attached pictures are not the video
            if l.contains("Video:") && p.video.is_none() && !l.contains("attached pic") {
                p.video = l.split("Video:").nth(1).and_then(|r| r.split(|c: char| c == ',' || c == ' ' || c == '(').find(|w| !w.is_empty())).map(str::to_string);
            } else if l.contains("Audio:") && p.audio.is_none() {
                p.audio = l.split("Audio:").nth(1).and_then(|r| r.split(|c: char| c == ',' || c == ' ' || c == '(').find(|w| !w.is_empty())).map(str::to_string);
            }
        }
    }
    p
}

fn command(ffmpeg: &Path) -> Command {
    let mut c = Command::new(ffmpeg);
    c.kill_on_drop(true).stdin(Stdio::null());
    // If SLNAS itself dies, ffmpeg must not be left running; and it should not slow the server down.
    unsafe {
        c.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            libc::nice(10);
            Ok(())
        });
    }
    c
}

pub async fn probe(ffmpeg: &Path, file: &Path) -> Option<Probe> {
    let mut c = command(ffmpeg);
    c.args(["-hide_banner", "-nostdin", "-i"]).arg(file).stdout(Stdio::null()).stderr(Stdio::piped());
    let out = tokio::time::timeout(Duration::from_secs(15), c.output()).await.ok()?.ok()?;
    let p = parse_probe(&String::from_utf8_lossy(&out.stderr));
    (p.video.is_some() || p.audio.is_some()).then_some(p)
}

pub fn args(file: &Path, start: u32, copy_video: bool) -> Vec<std::ffi::OsString> {
    let mut a: Vec<std::ffi::OsString> = ["-hide_banner", "-loglevel", "error", "-nostdin"].iter().map(Into::into).collect();
    if start > 0 {
        a.extend(["-ss".into(), start.to_string().into()]);
    }
    a.extend(["-i".into(), file.into()]);
    a.extend(["-map", "0:v:0", "-map", "0:a:0?", "-sn", "-dn"].iter().map(Into::into));
    if copy_video {
        a.extend(["-c:v", "copy"].iter().map(Into::into));
    } else {
        a.extend(["-c:v", "libx264", "-preset", "veryfast", "-crf", "23", "-pix_fmt", "yuv420p", "-vf", "scale=min(1920\\,iw):-2"].iter().map(Into::into));
    }
    a.extend(["-c:a", "aac", "-ac", "2", "-b:a", "160k", "-movflags", "frag_keyframe+empty_moov+default_base_moof", "-f", "mp4", "pipe:1"].iter().map(Into::into));
    a
}

/// The converted bytes. Dropping it (the browser went away) kills ffmpeg and frees the slot.
pub struct Converted {
    out: ReaderStream<ChildStdout>,
    _child: Child,
    _slot: OwnedSemaphorePermit,
}

impl futures_util::Stream for Converted {
    type Item = std::io::Result<bytes::Bytes>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.out).poll_next(cx)
    }
}

pub fn start(ffmpeg: &Path, file: &Path, start: u32, copy_video: bool, slot: OwnedSemaphorePermit) -> std::io::Result<Converted> {
    let mut c = command(ffmpeg);
    c.args(args(file, start, copy_video)).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = c.spawn()?;
    let out = child.stdout.take().ok_or_else(|| std::io::Error::other("no output"))?;
    Ok(Converted { out: ReaderStream::new(out), _child: child, _slot: slot })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ffmpeg_output() {
        let t = "Input #0, matroska,webm, from 'x.mkv':\n  Duration: 00:22:05.52, start: 0.000000, bitrate: 2000 kb/s\n  Stream #0:0: Video: hevc (Main 10), yuv420p10le(tv), 1920x1080, 23.98 fps\n  Stream #0:1(eng): Audio: eac3, 48000 Hz, stereo, fltp\n  Stream #0:2: Video: mjpeg, yuvj420p, 600x600 (attached pic)\n";
        let p = parse_probe(t);
        assert_eq!(p, Probe { video: Some("hevc".into()), audio: Some("eac3".into()), duration: Some(1325) });
        assert!(p.needs_conversion() && !p.video_ok());
        let ok = parse_probe("Duration: 00:00:10.00, x\n Stream #0:0: Video: h264 (High), yuv420p\n Stream #0:1: Audio: aac (LC), 44100 Hz\n");
        assert!(!ok.needs_conversion() && ok.video_ok());
        let silent_wrong = parse_probe("Stream #0:0: Video: h264 (High)\n Stream #0:1: Audio: ac3, 48000 Hz\n");
        assert!(silent_wrong.needs_conversion() && silent_wrong.video_ok(), "only the sound is converted");
        assert_eq!(parse_probe("garbage"), Probe::default());
    }

    #[test]
    fn command_line_is_safe_and_seeks() {
        let a: Vec<String> = args(Path::new("/m/a b.mkv"), 90, true).iter().map(|s| s.to_string_lossy().into_owned()).collect();
        let i = a.iter().position(|x| x == "-i").unwrap();
        assert_eq!(a[i + 1], "/m/a b.mkv");
        assert!(a[..i].windows(2).any(|w| w == ["-ss", "90"]), "seek goes before the input");
        assert!(a.windows(2).any(|w| w == ["-c:v", "copy"]) && a.contains(&"pipe:1".to_string()));
        let b: Vec<String> = args(Path::new("/m/a.mkv"), 0, false).iter().map(|s| s.to_string_lossy().into_owned()).collect();
        assert!(!b.contains(&"-ss".to_string()) && b.contains(&"libx264".to_string()));
    }
}
