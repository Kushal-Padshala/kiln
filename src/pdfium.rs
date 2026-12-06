//! PDFium, Google's PDF engine (BSD/Apache), loaded at run time. kiln doesn't ship it:
//! the first time a PDF is read, the person agrees to fetch one pinned build from
//! github.com/bblanchon/pdfium-binaries, checked against its SHA-256 before use.
//! `KILN_PDFIUM` points at a library already on disk instead.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use pdfium_render::prelude::Pdfium;
use sha2::{Digest, Sha256};

/// The PDFium build pdfium-render's `pdfium_8179` API matches.
pub const VERSION: &str = "8179";

/// Said when a PDF needs the engine and it isn't installed yet.
pub const MISSING: &str = "PDF reading needs PDFium, Google's PDF engine (about 4 MB, downloaded once from github.com/bblanchon/pdfium-binaries and checksum-verified).";

/// This platform's archive and its SHA-256.
fn asset() -> Option<(&'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some(("pdfium-mac-arm64.tgz", "44b7c6f55dd33454d0909728bd0adf6c86a8e141b36f07a6b6f50e228e1dfb46")),
        ("macos", "x86_64") => Some(("pdfium-mac-x64.tgz", "b29bbfe37efcad5b443fa3556c0485ec96fc1992d5b19d84df49d48fbed1d0d2")),
        ("linux", "x86_64") => Some(("pdfium-linux-x64.tgz", "b4766a6bf2856efbcc6c3cc7d6ae9022bdc6bb36ddc1acdd92d1f1873f773f4b")),
        ("linux", "aarch64") => Some(("pdfium-linux-arm64.tgz", "18bb6d568257b28d14f6c3b8bfb48caf73d4615b319ca4d43b424c2a03431d9f")),
        _ => None,
    }
}

/// Where the library is (or will be).
pub fn lib_path() -> PathBuf {
    if let Some(p) = std::env::var_os("KILN_PDFIUM").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    Pdfium::pdfium_platform_library_name_at_path(&crate::store::data_dir().join(format!("pdfium-{VERSION}")))
}

pub fn installed() -> bool {
    lib_path().is_file()
}

/// Fetch, verify and unpack the pinned build. Blocking; a few seconds.
pub fn install() -> Result<(), String> {
    if installed() {
        return Ok(());
    }
    let (name, sha) = asset().ok_or_else(|| format!("no PDFium build for {} {}; set KILN_PDFIUM to a libpdfium you have", std::env::consts::OS, std::env::consts::ARCH))?;
    let lib = lib_path();
    let dir = lib.parent().ok_or("bad PDFium path")?.to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|e| format!("can't create {} ({e})", dir.display()))?;
    let url = format!("https://github.com/bblanchon/pdfium-binaries/releases/download/chromium/{VERSION}/{name}");
    let tgz = dir.join(format!("{name}.part"));
    let got = std::process::Command::new("curl").args(["-fsSL", "--retry", "2", "-o"]).arg(&tgz).arg(&url).status().map_err(|e| format!("can't run curl ({e})"))?;
    if !got.success() {
        let _ = std::fs::remove_file(&tgz);
        return Err(format!("couldn't download {url}"));
    }
    let bytes = std::fs::read(&tgz).map_err(|e| e.to_string())?;
    let digest: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    if digest != sha {
        let _ = std::fs::remove_file(&tgz);
        return Err(format!("the PDFium download didn't match its checksum (got {digest}); nothing was installed"));
    }
    let unpack = dir.join("unpack");
    let _ = std::fs::remove_dir_all(&unpack);
    std::fs::create_dir_all(&unpack).map_err(|e| e.to_string())?;
    let ok = std::process::Command::new("tar").arg("xzf").arg(&tgz).arg("-C").arg(&unpack).status().map_err(|e| format!("can't run tar ({e})"))?;
    let _ = std::fs::remove_file(&tgz);
    let file = lib.file_name().ok_or("bad PDFium path")?;
    let from = unpack.join("lib").join(file);
    if !ok.success() || !from.is_file() {
        let _ = std::fs::remove_dir_all(&unpack);
        return Err("the PDFium archive didn't hold the library".into());
    }
    std::fs::rename(&from, &lib).map_err(|e| e.to_string())?;
    if let Ok(l) = std::fs::read(unpack.join("LICENSE")) {
        let _ = std::fs::write(dir.join("LICENSE"), l);
    }
    let _ = std::fs::remove_dir_all(&unpack);
    Ok(())
}

static ENGINE: OnceLock<Pdfium> = OnceLock::new();
static BINDING: Mutex<()> = Mutex::new(());

/// The engine, bound on first use. Not installed: `Err(MISSING)`.
pub fn engine() -> Result<&'static Pdfium, String> {
    if let Some(e) = ENGINE.get() {
        return Ok(e);
    }
    let _guard = BINDING.lock().map_err(|_| "PDFium is unavailable".to_string())?;
    if let Some(e) = ENGINE.get() {
        return Ok(e);
    }
    let lib = lib_path();
    if !lib.is_file() {
        return Err(MISSING.into());
    }
    let bindings = Pdfium::bind_to_library(&lib).map_err(|e| format!("can't load PDFium from {} ({e})", lib.display()))?;
    Ok(ENGINE.get_or_init(|| Pdfium::new(bindings)))
}
