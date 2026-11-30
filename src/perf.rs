//! Opt-in timing marks for benchmarks: `HOSH_TRACE=<file>`.
//!
//! Marks go into memory and are written once at exit, so tracing adds no I/O
//! to the hot path. With the variable unset every call is one relaxed load.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static ON: AtomicBool = AtomicBool::new(false);
static ORIGIN: OnceLock<Instant> = OnceLock::new();
static MARKS: Mutex<Vec<(u64, &'static str, u64)>> = Mutex::new(Vec::new());

pub fn init() {
    ORIGIN.get_or_init(Instant::now);
    if std::env::var_os("HOSH_TRACE").is_some() {
        ON.store(true, Ordering::Relaxed);
    }
}

#[inline]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Record `name` (with an optional value) at the current time.
#[inline]
pub fn mark(name: &'static str, value: u64) {
    if on() {
        let t = ORIGIN.get().map(|o| o.elapsed().as_micros() as u64).unwrap_or(0);
        if let Ok(mut m) = MARKS.lock() {
            m.push((t, name, value));
        }
    }
}

/// Write every mark as `micros name value`, one per line.
pub fn flush() {
    let Some(path) = std::env::var_os("HOSH_TRACE") else { return };
    let Ok(m) = MARKS.lock() else { return };
    let mut s = String::with_capacity(m.len() * 24);
    for (t, name, v) in m.iter() {
        s.push_str(&format!("{t} {name} {v}\n"));
    }
    let _ = std::fs::write(path, s);
}
