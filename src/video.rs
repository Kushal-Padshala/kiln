use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};

pub const PLAY_FPS: u32 = 60;
const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

pub fn is_video_ext(ext: &str) -> bool {
    matches!(ext, "mp4" | "mov" | "m4v" | "webm" | "mkv" | "avi")
}

pub fn discover_videos(root: &Path) -> Vec<(String, u64)> {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut found = Vec::new();
    let mut scanned = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        if depth > 8 || scanned >= 5000 || found.len() >= 500 {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            scanned += 1;
            if scanned >= 5000 || found.len() >= 500 {
                break;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            if ft.is_dir() {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                if matches!(s.as_ref(), ".git" | "node_modules" | "target" | ".next" | ".cache" | "dist") {
                    continue;
                }
                stack.push((path, depth + 1));
            } else if ft.is_file() {
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
                if is_video_ext(&ext) {
                    let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned();
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    found.push((rel, size));
                }
            }
        }
    }
    found.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()).then_with(|| a.0.cmp(&b.0)));
    found
}

fn frame_gap(fps: f64) -> Duration {
    Duration::from_secs_f64(1.0 / fps.clamp(1.0, f64::from(PLAY_FPS)))
}

fn slot_open(next_at: Option<Instant>, now: Instant, fps: f64) -> bool {
    let tol = frame_gap(fps).div_f32(3.0).min(Duration::from_millis(8));
    next_at.is_none_or(|t| now + tol >= t)
}

fn advance_slot(next_at: Option<Instant>, now: Instant, fps: f64) -> Instant {
    let gap = frame_gap(fps);
    match next_at {
        Some(t) if now < t + gap => t + gap,
        _ => now + gap,
    }
}

fn output_vf(fps: f64) -> String {
    format!(
        "fps={fps:.3},scale='min(1440,iw)':'min(1440,ih)':force_original_aspect_ratio=decrease:flags=lanczos"
    )
}

#[derive(Clone, Copy)]
struct Probe {
    fps: f64,
    duration: Option<f64>,
    dims: Option<(u32, u32)>,
}

fn parse_rate(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if let Some((num, den)) = trimmed.split_once('/') {
        let n: f64 = num.parse().ok()?;
        let d: f64 = den.parse().ok()?;
        if d > 0.0 && n > 0.0 {
            return Some((n / d).clamp(1.0, f64::from(PLAY_FPS)));
        }
        return None;
    }
    let val: f64 = trimmed.parse().ok()?;
    (val > 0.0 && val.is_finite()).then(|| val.clamp(1.0, f64::from(PLAY_FPS)))
}

fn probe(path: &Path) -> Probe {
    let mut out = Probe { fps: f64::from(PLAY_FPS), duration: None, dims: None };
    let Ok(output) = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,avg_frame_rate,r_frame_rate,duration:format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
    else {
        return out;
    };
    if !output.status.success() {
        return out;
    }
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return out;
    };
    if let Some(stream) = json.get("streams").and_then(|v| v.as_array()).and_then(|a| a.first()) {
        if let (Some(w), Some(h)) = (
            stream.get("width").and_then(|v| v.as_u64()),
            stream.get("height").and_then(|v| v.as_u64()),
        ) && w > 0 && h > 0
        {
            out.dims = Some((w as u32, h as u32));
        }
        if let Some(fps) = stream
            .get("avg_frame_rate")
            .and_then(|v| v.as_str())
            .and_then(parse_rate)
            .or_else(|| stream.get("r_frame_rate").and_then(|v| v.as_str()).and_then(parse_rate))
        {
            out.fps = fps;
        }
        out.duration = stream
            .get("duration")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|d| *d > 0.0 && d.is_finite());
    }
    if out.duration.is_none() {
        out.duration = json
            .get("format")
            .and_then(|v| v.get("duration"))
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|d| *d > 0.0 && d.is_finite());
    }
    out
}

enum Msg {
    Frame(crate::pic::Pic),
    End,
    Err(String),
}

fn spawn_stream(path: &Path, start_secs: f64, fps: f64, id: u32) -> Result<(Child, Receiver<Msg>), String> {
    let vf = output_vf(fps);
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
    if start_secs > 0.05 {
        cmd.args(["-ss", &format!("{start_secs:.3}")]);
    }
    cmd.arg("-i")
        .arg(path)
        .args(["-an", "-vf", &vf, "-f", "image2pipe", "-vcodec", "png", "-compression_level", "1", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("ffmpeg: {e}"))?;
    let stdout = child.stdout.take().ok_or_else(|| "ffmpeg has no output".to_string())?;
    let mut stderr = child.stderr.take();
    let (tx, rx) = sync_channel(4);
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stdout);
        let mut buf = Vec::new();
        let mut tmp = [0u8; 65_536];
        let mut sent_any = false;
        loop {
            match reader.read(&mut tmp) {
                Ok(0) => {
                    if !sent_any {
                        if let Some(mut err_pipe) = stderr.take() {
                            let mut err_txt = String::new();
                            let _ = err_pipe.by_ref().take(512).read_to_string(&mut err_txt);
                            let line = err_txt.lines().next().unwrap_or_default().trim();
                            if !line.is_empty() {
                                let _ = tx.send(Msg::Err(line.to_string()));
                                break;
                            }
                        }
                    }
                    let _ = tx.send(Msg::End);
                    break;
                }
                Ok(n) => {
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.len() > 32 * 1024 * 1024 {
                        let _ = tx.send(Msg::Err("frame too large".into()));
                        break;
                    }
                    while let Some((w, h, png)) = take_png(&mut buf) {
                        let pic = crate::pic::kitty_frame(id, w, h, png);
                        if tx.send(Msg::Frame(pic)).is_err() {
                            return;
                        }
                        sent_any = true;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Msg::Err(e.to_string()));
                    break;
                }
            }
        }
    });
    Ok((child, rx))
}

pub struct Play {
    pub title: String,
    pub path: PathBuf,
    pub frame: Option<crate::pic::Pic>,
    pub ended: bool,
    pub paused: bool,
    pub looping: bool,
    pub err: Option<String>,
    pub duration: Option<f64>,
    pub fps: f64,
    pub dims: Option<(u32, u32)>,
    seek_base: f64,
    frames_shown: u64,
    awaiting_seek_frame: bool,
    id: u32,
    rx: Receiver<Msg>,
    child: Child,
    next_at: Option<Instant>,
    epoch: u64,
    sent: u64,
    cache: Option<(usize, usize, usize, u64, Vec<ratatui::text::Line<'static>>)>,
}

impl Play {
    pub fn open(path: &Path) -> Result<Self, String> {
        if !path.is_file() {
            return Err(format!("no such video: {}", path.display()));
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if !is_video_ext(&ext) {
            return Err("video files: mp4, mov, webm, mkv, avi".into());
        }
        if !crate::pic::kitty() {
            return Err("High-quality terminal video requires Kitty graphics (Ghostty or kitty; disabled in tmux or KILN_GRAPHICS=blocks)".into());
        }
        match Command::new("ffmpeg").arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status() {
            Ok(s) if s.success() => {}
            _ => return Err("video needs ffmpeg on PATH (brew install ffmpeg)".into()),
        }
        let meta = probe(path);
        let id = crate::pic::allocate_id();
        let (child, rx) = spawn_stream(path, 0.0, meta.fps, id)?;
        let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "video".into());
        Ok(Self {
            title,
            path: path.to_path_buf(),
            frame: None,
            ended: false,
            paused: false,
            looping: false,
            err: None,
            duration: meta.duration,
            fps: meta.fps,
            dims: meta.dims,
            seek_base: 0.0,
            frames_shown: 0,
            awaiting_seek_frame: false,
            id,
            rx,
            child,
            next_at: None,
            epoch: 0,
            sent: 0,
            cache: None,
        })
    }

    pub fn is_active(&self) -> bool {
        (!self.paused || self.awaiting_seek_frame) && !self.ended && self.err.is_none()
    }

    pub fn elapsed_secs(&self) -> f64 {
        let pos = self.seek_base + (self.frames_shown as f64 / self.fps.max(1.0));
        self.duration.map_or(pos, |d| pos.min(d))
    }

    pub fn toggle_pause(&mut self) {
        if self.ended {
            self.paused = false;
            self.seek_to(0.0);
            return;
        }
        self.paused = !self.paused;
        if !self.paused {
            self.next_at = None;
        }
    }

    pub fn toggle_loop(&mut self) {
        self.looping = !self.looping;
        if self.looping && self.ended {
            self.paused = false;
            self.seek_to(0.0);
        }
    }

    pub fn seek_by(&mut self, delta_secs: f64) {
        let target = (self.elapsed_secs() + delta_secs).max(0.0);
        let target = self.duration.map_or(target, |d| target.min((d - 0.1).max(0.0)));
        self.seek_to(target);
    }

    pub fn seek_to(&mut self, secs: f64) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let target = secs.max(0.0);
        match spawn_stream(&self.path, target, self.fps, self.id) {
            Ok((child, rx)) => {
                self.child = child;
                self.rx = rx;
                self.ended = false;
                self.err = None;
                self.seek_base = target;
                self.frames_shown = 0;
                self.next_at = None;
                self.awaiting_seek_frame = true;
            }
            Err(e) => self.err = Some(e),
        }
    }

    pub fn poll(&mut self) {
        if self.paused && !self.awaiting_seek_frame {
            return;
        }
        let now = Instant::now();
        if !self.awaiting_seek_frame && !slot_open(self.next_at, now, self.fps) {
            return;
        }
        match self.rx.try_recv() {
            Ok(Msg::Frame(pic)) => {
                self.dims = Some((pic.w, pic.h));
                self.epoch = self.epoch.wrapping_add(1);
                self.frame = Some(pic);
                self.awaiting_seek_frame = false;
                if !self.paused {
                    self.frames_shown += 1;
                    self.next_at = Some(advance_slot(self.next_at, now, self.fps));
                }
            }
            Ok(Msg::End) => {
                self.awaiting_seek_frame = false;
                if self.looping && self.err.is_none() && self.frame.is_some() {
                    self.seek_to(0.0);
                } else {
                    self.ended = true;
                    if self.frame.is_none() && self.err.is_none() {
                        self.err = Some("ffmpeg produced no frames".into());
                    }
                }
            }
            Ok(Msg::Err(e)) => {
                self.awaiting_seek_frame = false;
                self.err = Some(e);
            }
            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => {}
        }
    }

    pub fn frame_lines_fit(&mut self, max_w: u16, max_h: u16) -> Option<&Vec<ratatui::text::Line<'static>>> {
        let pic = self.frame.as_ref()?;
        let width = usize::from(max_w.max(1));
        let (cols, rows) = pic.fit_placement(width, usize::from(max_h.max(1)));
        let same_box = self.cache.as_ref().is_some_and(|(c, r, w, _, _)| (*c, *r, *w) == (cols, rows, width));
        if self.sent != self.epoch || !same_box {
            pic.push_pixels_fit(cols, rows);
            self.sent = self.epoch;
        }
        if !same_box {
            let lines = pic.live_lines_fit(cols, rows, width);
            self.cache = Some((cols, rows, width, self.epoch, lines));
        }
        self.cache.as_ref().map(|(_, _, _, _, lines)| lines)
    }
}

impl Drop for Play {
    fn drop(&mut self) {
        self.frame.take();
        crate::pic::forget([self.id]);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn take_png(buf: &mut Vec<u8>) -> Option<(u32, u32, Vec<u8>)> {
    let start = buf.windows(PNG_SIG.len()).position(|w| w == PNG_SIG)?;
    if start > 0 {
        buf.drain(..start);
    }
    let mut offset = PNG_SIG.len();
    let mut dims = None;
    loop {
        let head = buf.get(offset..offset + 8)?;
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if len > 32 * 1024 * 1024 {
            buf.drain(..PNG_SIG.len());
            return None;
        }
        let tag = &head[4..8];
        let end = offset.checked_add(12)?.checked_add(len)?;
        if buf.len() < end {
            return None;
        }
        if tag == b"IHDR" && len >= 8 {
            let w = u32::from_be_bytes([buf[offset + 8], buf[offset + 9], buf[offset + 10], buf[offset + 11]]);
            let h = u32::from_be_bytes([buf[offset + 12], buf[offset + 13], buf[offset + 14], buf[offset + 15]]);
            dims = Some((w, h));
        }
        offset = end;
        if tag == b"IEND" {
            let (w, h) = dims.unwrap_or((1, 1));
            let frame = buf[..offset].to_vec();
            buf.drain(..offset);
            return Some((w, h, frame));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0u8; 4]);
        out
    }

    #[test]
    fn png_frames_split_on_chunk_boundaries_and_read_ihdr() {
        let mut ihdr = vec![0u8; 13];
        ihdr[0..4].copy_from_slice(&1280u32.to_be_bytes());
        ihdr[4..8].copy_from_slice(&720u32.to_be_bytes());
        let mut png1 = PNG_SIG.to_vec();
        png1.extend_from_slice(&chunk(b"IHDR", &ihdr));
        png1.extend_from_slice(&chunk(b"IDAT", b"IEND"));
        png1.extend_from_slice(&chunk(b"IEND", &[]));

        let mut buf = vec![0xAA, 0xBB];
        buf.extend_from_slice(&png1);
        buf.extend_from_slice(PNG_SIG);

        let (w, h, got) = take_png(&mut buf).unwrap();
        assert_eq!((w, h), (1280, 720));
        assert_eq!(got, png1);
        assert!(take_png(&mut buf).is_none());
        assert_eq!(buf, PNG_SIG);
    }

    #[test]
    fn playback_uses_high_res_lanczos_and_frame_grid() {
        assert_eq!(
            output_vf(24.0),
            "fps=24.000,scale='min(1440,iw)':'min(1440,ih)':force_original_aspect_ratio=decrease:flags=lanczos"
        );
        assert_eq!(parse_rate("30000/1001").map(|f| (f * 100.0).round() / 100.0), Some(29.97));
        assert_eq!(parse_rate("60/1"), Some(60.0));
        assert!(is_video_ext("mp4"));
        assert!(!is_video_ext("txt"));
        let t0 = Instant::now();
        assert!(slot_open(None, t0, 30.0));
        let next = advance_slot(None, t0, 30.0);
        assert!(!slot_open(Some(next), t0, 30.0));
        assert!(!slot_open(Some(next), t0 + Duration::from_millis(20), 30.0));
        let early = t0 + Duration::from_millis(26);
        assert!(slot_open(Some(next), early, 30.0));
        let following = advance_slot(Some(next), early, 30.0);
        assert!(following.saturating_duration_since(early) >= Duration::from_millis(30));
        assert!(!slot_open(Some(following), early + Duration::from_millis(20), 30.0));
        let next60 = advance_slot(None, t0, 60.0);
        assert!(!slot_open(Some(next60), t0 + Duration::from_millis(8), 60.0));
        assert!(slot_open(Some(next60), t0 + Duration::from_millis(13), 60.0));

        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("assets")).unwrap();
        std::fs::create_dir_all(root.path().join(".git")).unwrap();
        std::fs::write(root.path().join("assets/demo.mp4"), b"1234").unwrap();
        std::fs::write(root.path().join(".git/ignored.mp4"), b"1").unwrap();
        std::fs::write(root.path().join("README.md"), b"hi").unwrap();
        let found = discover_videos(root.path());
        assert_eq!(found, vec![("assets/demo.mp4".to_string(), 4)]);
    }
}
