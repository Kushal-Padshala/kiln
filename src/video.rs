//! Play a video in the room. ffmpeg writes JPEG frames; the next draw shows the newest one.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, TryRecvError};

enum Msg {
    Jpeg(Vec<u8>),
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
        let mut child = Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(path)
            .args(["-an", "-vf", "fps=8,scale=640:-2", "-f", "image2pipe", "-vcodec", "mjpeg", "-q:v", "8", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("ffmpeg: {e}"))?;
        let stdout = child.stdout.take().ok_or_else(|| "ffmpeg has no output".to_string())?;
        let (tx, rx) = sync_channel(2);
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stdout);
            let mut buf = Vec::new();
            let mut tmp = [0u8; 16_384];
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
                        while let Some(frame) = take_jpeg(&mut buf) {
                            if tx.send(Msg::Jpeg(frame)).is_err() {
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
        Ok(Self { title, frame: None, ended: false, err: None, rx, child })
    }

    /// Take every frame that has arrived. The newest one is what the room draws.
    pub fn poll(&mut self) {
        loop {
            match self.rx.try_recv() {
                Ok(Msg::Jpeg(b)) => {
                    if let Some(pic) = crate::pic::Pic::decode(&b, [15, 16, 17]) {
                        self.frame = Some(pic.for_terminal());
                    }
                }
                Ok(Msg::End) => {
                    self.ended = true;
                    if self.frame.is_none() && self.err.is_none() {
                        self.err = Some("ffmpeg produced no frames".into());
                    }
                }
                Ok(Msg::Err(e)) => self.err = Some(e),
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
    }
}

impl Drop for Play {
    fn drop(&mut self) {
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
}
