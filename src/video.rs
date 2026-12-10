//! Play a video in the room. ffmpeg writes 30 JPEG frames a second of the film.
//! The room shows one when its slot arrives, so the file plays in real time
//! instead of as fast as the terminal can decode.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// Frames of film per second. The draw loop already runs at 60 while a video is
/// up; 30 is every other draw. A full picture on every draw is more than the
/// terminal can take, and the motion starts to hitch.
pub const PLAY_FPS: u32 = 30;

fn frame_gap() -> Duration {
    Duration::from_nanos(1_000_000_000 / u64::from(PLAY_FPS))
}

/// A 60 fps draw can land a millisecond early. Count the slot open then, or the
/// next draw is 16 ms later and the film drops to about 20 fps.
fn slot_open(next_at: Option<Instant>, now: Instant) -> bool {
    next_at.is_none_or(|t| now + Duration::from_millis(8) >= t)
}

/// Stay on the grid when a frame is a little early. If the decoder fell behind,
/// start the next gap from now so the rest doesn't play in a burst.
fn advance_slot(next_at: Option<Instant>, now: Instant) -> Instant {
    let gap = frame_gap();
    match next_at {
        Some(t) if now < t + gap => t + gap,
        _ => now + gap,
    }
}

fn output_vf() -> String {
    format!("fps={PLAY_FPS},scale=640:-2")
}

enum Msg {
    Frame(crate::pic::Pic),
    End,
    Err(String),
}

pub struct Play {
    pub title: String,
    pub frame: Option<crate::pic::Pic>,
    pub ended: bool,
    pub err: Option<String>,
    rx: Receiver<Msg>,
    child: std::process::Child,
    /// When the next frame may appear.
    next_at: Option<Instant>,
    epoch: u64,
    sent: u64,
    cache: Option<(u16, u64, Vec<ratatui::text::Line<'static>>)>,
}

impl Play {
    pub fn open(path: &Path) -> Result<Self, String> {
        if !path.is_file() {
            return Err(format!("no such video: {}", path.display()));
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if !matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "webm" | "mkv" | "avi") {
            return Err("video files: mp4, mov, webm, mkv, avi".into());
        }
        match Command::new("ffmpeg").arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status() {
            Ok(s) if s.success() => {}
            _ => return Err("video needs ffmpeg on PATH (brew install ffmpeg)".into()),
        }
        let vf = output_vf();
        let mut child = Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(path)
            .args(["-an", "-vf", &vf, "-f", "image2pipe", "-vcodec", "mjpeg", "-q:v", "8", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("ffmpeg: {e}"))?;
        let stdout = child.stdout.take().ok_or_else(|| "ffmpeg has no output".to_string())?;
        // Two frames ahead, then ffmpeg waits. The room takes one per slot, so a
        // fast decode can't race through the file and a slow one can't pile up.
        let (tx, rx) = sync_channel(2);
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stdout);
            let mut buf = Vec::new();
            let mut tmp = [0u8; 16_384];
            let mut id = None;
            loop {
                match reader.read(&mut tmp) {
                    Ok(0) => {
                        let _ = tx.send(Msg::End);
                        break;
                    }
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.len() > 8 * 1024 * 1024 {
                            let _ = tx.send(Msg::Err("frame too large".into()));
                            break;
                        }
                        while let Some(jpeg) = take_jpeg(&mut buf) {
                            let Some(mut pic) = crate::pic::Pic::decode(&jpeg, [15, 16, 17]) else { continue };
                            pic = pic.for_playback();
                            // One image id for the whole film. The terminal replaces
                            // its pixels in place; a new id every frame would leak.
                            pic.id = *id.get_or_insert(pic.id);
                            if tx.send(Msg::Frame(pic)).is_err() {
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Msg::Err(e.to_string()));
                        break;
                    }
                }
            }
        });
        let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "video".into());
        Ok(Self { title, frame: None, ended: false, err: None, rx, child, next_at: None, epoch: 0, sent: 0, cache: None })
    }

    /// Take the next frame when its slot is open. One frame per slot: the channel
    /// holds the rest, and ffmpeg waits behind it.
    pub fn poll(&mut self) {
        let now = Instant::now();
        if !slot_open(self.next_at, now) {
            return;
        }
        match self.rx.try_recv() {
            Ok(Msg::Frame(pic)) => {
                self.epoch = self.epoch.wrapping_add(1);
                self.frame = Some(pic);
                self.next_at = Some(advance_slot(self.next_at, now));
            }
            Ok(Msg::End) => {
                self.ended = true;
                if self.frame.is_none() && self.err.is_none() {
                    self.err = Some("ffmpeg produced no frames".into());
                }
            }
            Ok(Msg::Err(e)) => self.err = Some(e),
            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => {}
        }
    }

    /// Lines for the panel. A new film frame reuses the same cells when the
    /// terminal is drawing real pixels; half-blocks are rebuilt only when the
    /// frame or the width changes.
    pub fn frame_lines(&mut self, width: u16) -> Option<&Vec<ratatui::text::Line<'static>>> {
        if self.frame.is_none() {
            return None;
        }
        let pixels = self.frame.as_ref().is_some_and(|p| p.png.is_some());
        let same_width = self.cache.as_ref().is_some_and(|(w, _, _)| *w == width);
        // A new frame, or the same frame at a new width: the terminal needs the
        // pixels again. Width alone still matters after the film has ended.
        if pixels && (self.sent != self.epoch || !same_width) {
            if let Some(pic) = self.frame.as_ref() {
                pic.push_pixels(width as usize);
            }
            self.sent = self.epoch;
        }
        let stale = if pixels { !same_width } else { !same_width || self.cache.as_ref().is_some_and(|(_, g, _)| *g != self.epoch) };
        if stale {
            let lines = if pixels {
                self.frame.as_ref().map(|p| p.live_lines(width as usize)).unwrap_or_default()
            } else {
                self.frame.as_ref().map(|p| p.lines(width as usize)).unwrap_or_default()
            };
            self.cache = Some((width, self.epoch, lines));
        }
        self.cache.as_ref().map(|(_, _, lines)| lines)
    }
}

impl Drop for Play {
    fn drop(&mut self) {
        if let Some(pic) = self.frame.take() {
            crate::pic::forget([pic.id]);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Pull one JPEG (SOI through EOI) out of `buf`. An unfinished frame stays put.
pub fn take_jpeg(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let start = buf.windows(2).position(|w| w == [0xFF, 0xD8])?;
    if start > 0 {
        buf.drain(..start);
    }
    let rel = buf.get(2..)?.windows(2).position(|w| w == [0xFF, 0xD9])?;
    let end = 2 + rel + 2;
    let frame = buf[..end].to_vec();
    buf.drain(..end);
    Some(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_frames_split_on_markers() {
        let mut buf = vec![0x00, 0xFF, 0xD8, 0x11, 0xFF, 0xD9, 0xFF, 0xD8, 0x22];
        let first = take_jpeg(&mut buf).unwrap();
        assert_eq!(first, vec![0xFF, 0xD8, 0x11, 0xFF, 0xD9]);
        assert!(take_jpeg(&mut buf).is_none());
        assert_eq!(buf, vec![0xFF, 0xD8, 0x22]);
        buf.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(take_jpeg(&mut buf).unwrap(), vec![0xFF, 0xD8, 0x22, 0xFF, 0xD9]);
        assert!(buf.is_empty());
    }

    #[test]
    fn playback_is_thirty_frames_on_a_grid() {
        assert_eq!(output_vf(), "fps=30,scale=640:-2");
        let t0 = Instant::now();
        assert!(slot_open(None, t0));
        let next = advance_slot(None, t0);
        assert!(!slot_open(Some(next), t0));
        assert!(!slot_open(Some(next), t0 + Duration::from_millis(20)));
        let early = t0 + Duration::from_millis(26);
        assert!(slot_open(Some(next), early));
        let following = advance_slot(Some(next), early);
        assert!(following.saturating_duration_since(early) >= Duration::from_millis(30));
        assert!(!slot_open(Some(following), early + Duration::from_millis(20)));
    }
}
