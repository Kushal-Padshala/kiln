use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use ratatui::layout::Rect;
use ratatui::text::Line;
use tokio::sync::mpsc::UnboundedSender;

use crate::event::Msg;

const PREVIEW_LIMIT: usize = 256 * 1024;
const IMAGE_LIMIT: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Folder,
    File,
    Link,
    Other,
}

pub struct Entry {
    pub path: PathBuf,
    pub kind: Kind,
}

pub struct Text {
    pub contents: String,
    pub truncated: bool,
}

pub struct PreviewRow {
    pub origin: (usize, usize),
    pub line: Line<'static>,
}

pub struct PreviewLayout {
    pub width: u16,
    pub gutter: u16,
    pub rows: Vec<PreviewRow>,
}

pub enum Preview {
    Text(Text),
    Image(Picture),
    Video(crate::video::Play),
    Pdf { index: usize, pages: usize, picture: Picture },
    PdfNeedsEngine { installing: bool },
    Doc(Box<DocPreview>),
}

pub struct DocPreview {
    pub kind: crate::doc::Kind,
    pub index: usize,
    pub doc: crate::docfmt::Pages,
    pub under: [u8; 3],
    pub figs: HashMap<String, crate::pic::Pic>,
    pub raw: Option<Text>,
    pub layout: Option<(u16, usize, Vec<Line<'static>>)>,
}

impl DocPreview {
    pub fn set_page(&mut self, page: usize) {
        let total = self.doc.pages.len().max(1);
        let page = page.min(total - 1);
        if page == self.index {
            return;
        }
        crate::pic::forget(self.figs.values().map(|p| p.id));
        self.index = page;
        self.layout = None;
        self.figs = load_doc_figs(&self.doc, page, self.under);
    }

    pub fn unit_name(&self) -> &'static str {
        match self.kind {
            crate::doc::Kind::Office => {
                if self.doc.pages.first().is_some_and(|p| p.starts_with("## ") && p.contains('|'))
                    && matches!(self.doc.source, crate::docfmt::Source::None)
                {
                    "Sheet"
                } else {
                    "Slide"
                }
            }
            _ => "Part",
        }
    }
}

impl Drop for DocPreview {
    fn drop(&mut self) {
        crate::pic::forget(self.figs.values().map(|p| p.id));
    }
}

fn load_doc_figs(doc: &crate::docfmt::Pages, page: usize, under: [u8; 3]) -> HashMap<String, crate::pic::Pic> {
    doc.figures(page, under).into_iter().map(|(k, p)| (k, p.for_terminal())).collect()
}

pub struct Picture {
    pic: crate::pic::Pic,
    layout: Option<(u16, u16, bool, Vec<Line<'static>>)>,
}

impl Picture {
    fn new(pic: crate::pic::Pic) -> Self {
        Self { pic, layout: None }
    }

    pub fn dims(&self) -> (u32, u32) {
        (self.pic.w, self.pic.h)
    }

    pub fn lines(&mut self, width: u16) -> &[Line<'static>] {
        if self.layout.as_ref().is_none_or(|(w, h, u, _)| *w != width || *h != 0 || *u) {
            self.layout = Some((width, 0, false, self.pic.lines(width as usize)));
        }
        &self.layout.as_ref().unwrap().3
    }

    pub fn fit_view_lines(&mut self, max_w: u16, max_h: u16, upsize: bool) -> &[Line<'static>] {
        if self.layout.as_ref().is_none_or(|(w, h, u, _)| *w != max_w || *h != max_h || *u != upsize) {
            self.layout = Some((max_w, max_h, upsize, self.pic.fit_lines_in(max_w as usize, max_h as usize, upsize)));
        }
        &self.layout.as_ref().unwrap().3
    }

    pub fn fit_lines(&mut self, max_w: u16, max_h: u16) -> (u16, &[Line<'static>]) {
        let mut w = (self.pic.cols(max_w as usize) as u16).max(1).min(max_w);
        let target_h = max_h as usize;
        if target_h > 0 {
            let rows = self.lines(w).len();
            if rows > target_h {
                w = ((w as usize * target_h) / rows).max(4) as u16;
                while w > 4 && self.lines(w).len() > target_h {
                    w -= 1;
                }
            }
        }
        let used = (self.pic.cols(w as usize) as u16).max(1).min(max_w);
        (used, self.lines(used))
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        crate::pic::forget([self.pic.id]);
    }
}

type Folder = Result<Vec<Entry>, String>;

pub enum Update {
    Folder(u64, PathBuf, Folder),
    Preview(u64, Result<Preview, String>),
}

#[derive(Default)]
pub struct Explorer {
    pub root: PathBuf,
    pub folders: HashMap<PathBuf, Option<Folder>>,
    pub expanded: HashSet<PathBuf>,
    pub selected: Option<PathBuf>,
    pub top: usize,
    pub preview_path: Option<PathBuf>,
    pub preview: Option<Result<Preview, String>>,
    pub preview_layout: Option<PreviewLayout>,
    pub preview_top: usize,
    pub preview_area: Option<Rect>,
    pub tree_area: Option<Rect>,
    epoch: u64,
    preview_id: u64,
}

impl Explorer {
    pub fn load(&mut self, root: PathBuf, out: &UnboundedSender<Msg>) {
        *self = Self {
            root: root.clone(),
            epoch: self.epoch.wrapping_add(1),
            preview_id: self.preview_id.wrapping_add(1),
            ..Self::default()
        };
        self.read_folder(root, out);
    }

    fn read_folder(&mut self, path: PathBuf, out: &UnboundedSender<Msg>) {
        self.folders.insert(path.clone(), None);
        let (root, epoch, out) = (self.root.clone(), self.epoch, out.clone());
        tokio::task::spawn_blocking(move || {
            let result = read_folder(&root, &path).map_err(|e| e.to_string());
            let _ = out.send(Msg::Explorer(Update::Folder(epoch, path, result)));
        });
    }

    pub fn rows(&self) -> Vec<(&Entry, usize)> {
        let mut rows = Vec::new();
        if let Some(Some(Ok(entries))) = self.folders.get(&self.root) {
            self.add_rows(entries, 0, &mut rows);
        }
        rows
    }

    fn add_rows<'a>(&'a self, entries: &'a [Entry], depth: usize, rows: &mut Vec<(&'a Entry, usize)>) {
        for entry in entries {
            rows.push((entry, depth));
            if self.expanded.contains(&entry.path)
                && let Some(Some(Ok(children))) = self.folders.get(&entry.path)
            {
                self.add_rows(children, depth + 1, rows);
            }
        }
    }

    pub fn activate(&mut self, path: PathBuf, under: [u8; 3], out: &UnboundedSender<Msg>) {
        let kind = self.rows().into_iter().find(|(entry, _)| entry.path == path).map(|(entry, _)| entry.kind);
        let Some(kind) = kind else { return };
        self.selected = Some(path.clone());
        match kind {
            Kind::Folder => {
                if !self.expanded.remove(&path) {
                    self.expanded.insert(path.clone());
                    if !matches!(self.folders.get(&path), Some(None | Some(Ok(_)))) {
                        self.read_folder(path, out);
                    }
                }
            }
            Kind::File => self.open_preview(path, 0, under, out),
            Kind::Link | Kind::Other => {
                self.close_preview();
                self.preview_path = Some(path);
                self.preview = Some(Err("Links and special files are not opened by the explorer.".into()));
            }
        }
    }

    pub fn close_preview(&mut self) {
        self.preview_path = None;
        self.preview = None;
        self.preview_layout = None;
        self.preview_top = 0;
        self.preview_id = self.preview_id.wrapping_add(1);
    }

    pub fn video_playing(&self) -> bool {
        matches!(&self.preview, Some(Ok(Preview::Video(play))) if play.is_active())
    }

    pub fn video_mut(&mut self) -> Option<&mut crate::video::Play> {
        match &mut self.preview {
            Some(Ok(Preview::Video(play))) => Some(play),
            _ => None,
        }
    }

    fn open_preview(&mut self, path: PathBuf, page: usize, under: [u8; 3], out: &UnboundedSender<Msg>) {
        self.close_preview();
        self.preview_path = Some(path.clone());
        let (root, id, out) = (self.root.clone(), self.preview_id, out.clone());
        tokio::task::spawn_blocking(move || {
            let result = read_preview(&root, &path, page, under);
            let _ = out.send(Msg::Explorer(Update::Preview(id, result)));
        });
    }

    pub fn pdf_page(&mut self, delta: isize, out: &UnboundedSender<Msg>) {
        let Some(Ok(Preview::Pdf { index, pages, .. })) = &self.preview else { return };
        let page = index.saturating_add_signed(delta).min(pages - 1);
        if page != *index && let Some(path) = self.preview_path.clone() {
            self.open_preview(path, page, [255; 3], out);
        }
    }

    pub fn doc_page(&mut self, delta: isize) {
        let Some(Ok(Preview::Doc(doc))) = &mut self.preview else { return };
        let total = doc.doc.pages.len();
        if total <= 1 {
            return;
        }
        let next = doc.index.saturating_add_signed(delta).min(total - 1);
        if next != doc.index {
            doc.set_page(next);
            self.preview_top = 0;
        }
    }

    pub fn install_pdf_engine(&mut self, out: &UnboundedSender<Msg>) {
        let Some(Ok(Preview::PdfNeedsEngine { installing: false })) = self.preview else { return };
        let Some(path) = self.preview_path.clone() else { return };
        self.preview = Some(Ok(Preview::PdfNeedsEngine { installing: true }));
        let (root, id, out) = (self.root.clone(), self.preview_id, out.clone());
        tokio::task::spawn_blocking(move || {
            let result = crate::pdfium::install().and_then(|_| read_preview(&root, &path, 0, [255; 3]));
            let _ = out.send(Msg::Explorer(Update::Preview(id, result)));
        });
    }

    pub fn update(&mut self, update: Update) {
        match update {
            Update::Folder(epoch, path, result) if self.epoch == epoch => {
                self.folders.insert(path, Some(result));
            }
            Update::Preview(id, result) if self.preview_id == id => {
                self.preview = Some(result);
                self.preview_layout = None;
            }
            _ => {}
        }
    }
}

fn contained(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let canonical_root = root.canonicalize()?;
    if path != root && fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Explorer does not follow links"));
    }
    let canonical = path.canonicalize()?;
    if !canonical.starts_with(canonical_root) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Path is outside the workspace"));
    }
    Ok(canonical)
}

fn read_folder(root: &Path, path: &Path) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(contained(root, path)?)? {
        let entry = entry?;
        if entry.file_name() == ".git" {
            continue;
        }
        let ty = entry.file_type()?;
        let kind = if ty.is_dir() { Kind::Folder } else if ty.is_file() { Kind::File }
            else if ty.is_symlink() { Kind::Link } else { Kind::Other };
        entries.push(Entry { path: path.join(entry.file_name()), kind });
    }
    entries.sort_by(|a, b|
        (a.kind != Kind::Folder, a.path.file_name()).cmp(&(b.kind != Kind::Folder, b.path.file_name())));
    Ok(entries)
}

fn read_preview(root: &Path, path: &Path, page: usize, under: [u8; 3]) -> Result<Preview, String> {
    let path = contained(root, path).map_err(|e| e.to_string())?;
    read_file_preview(&path, page, under)
}

pub fn read_file_preview(path: &Path, page: usize, under: [u8; 3]) -> Result<Preview, String> {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase();
    if !path.is_file() {
        return Err("Not a regular file".into());
    }
    match ext.as_str() {
        "pdf" => match crate::docpdf::preview_page(path, page) {
            Ok((index, pages, pic)) => Ok(Preview::Pdf { index, pages, picture: Picture::new(pic) }),
            Err(e) if e == crate::pdfium::MISSING => Ok(Preview::PdfNeedsEngine { installing: false }),
            Err(e) => Err(e),
        },
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => load_picture(path, under).map(Preview::Image),
        "docx" | "pptx" | "xlsx" | "xlsm" | "xls" | "ods" | "epub" | "html" | "htm" | "xhtml" => {
            let doc = crate::docfmt::open(path)?;
            let kind = crate::doc::kind_of(path).unwrap_or(crate::doc::Kind::Office);
            let index = page.min(doc.pages.len().saturating_sub(1));
            let figs = load_doc_figs(&doc, index, under);
            let raw = matches!(ext.as_str(), "html" | "htm" | "xhtml").then(|| read_text(path).ok()).flatten();
            Ok(Preview::Doc(Box::new(DocPreview { kind, index, doc, under, figs, raw, layout: None })))
        }
        e if crate::video::is_video_ext(e) => crate::video::Play::open(path).map(Preview::Video),
        _ => read_text(path).map(Preview::Text).map_err(|e| e.to_string()),
    }
}

pub fn load_picture(path: &Path, under: [u8; 3]) -> Result<Picture, String> {
    let mut bytes = Vec::new();
    File::open(path).and_then(|file| file.take((IMAGE_LIMIT + 1) as u64).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() > IMAGE_LIMIT {
        return Err("Image is too large for the inline preview (limit: 32 MiB)".into());
    }
    let pic = crate::pic::Pic::decode(&bytes, under).ok_or("Can't decode this image")?;
    Ok(Picture::new(pic.for_terminal()))
}

fn read_text(path: &Path) -> io::Result<Text> {
    let mut bytes = Vec::new();
    File::open(path)?.take((PREVIEW_LIMIT + 1) as u64).read_to_end(&mut bytes)?;
    let truncated = bytes.len() > PREVIEW_LIMIT;
    bytes.truncate(PREVIEW_LIMIT);
    if bytes.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Binary file · no text preview"));
    }
    let contents = match std::str::from_utf8(&bytes) {
        Ok(s) => s,
        Err(e) if truncated && e.error_len().is_none() => std::str::from_utf8(&bytes[..e.valid_up_to()]).map_err(io::Error::other)?,
        Err(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "Not UTF-8 text · no preview")),
    };
    Ok(Text { contents: contents.to_string(), truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn expands_folders_lazily_and_previews_the_selected_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir(root.join(".git")).unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("read me.txt"), "project").unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        let mut explorer = Explorer::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        explorer.load(root.into(), &tx);
        let Some(Msg::Explorer(update)) = rx.recv().await else { panic!("expected directory") };
        explorer.update(update);
        assert_eq!(explorer.rows().iter().map(|(e, _)| e.path.strip_prefix(root).unwrap())
            .collect::<Vec<_>>(), [Path::new("src"), Path::new("read me.txt")]);
        explorer.activate(root.join("src"), [0; 3], &tx);
        let Some(Msg::Explorer(update)) = rx.recv().await else { panic!("expected children") };
        explorer.update(update);
        assert_eq!(explorer.rows()[1].1, 1);
        explorer.activate(root.join("src/main.rs"), [0; 3], &tx);
        let Some(Msg::Explorer(update)) = rx.recv().await else { panic!("expected preview") };
        explorer.update(update);
        let Some(Ok(Preview::Text(text))) = &explorer.preview else { panic!("expected code preview") };
        assert_eq!(text.contents, "fn main() {}");
        explorer.activate(root.join("src"), [0; 3], &tx);
        assert_eq!(explorer.rows().len(), 2);
    }

    #[test]
    fn pdf_preview_renders_the_requested_page_or_offers_setup() {
        use std::fmt::Write;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("sample.PDF");
        let stream = "0 0 1 rg 20 15 60 40 re f\n";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 80] /Resources << >> /Contents 5 0 R >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << >> /Contents 5 0 R >>".to_string(),
            format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
        ];
        let mut pdf = "%PDF-1.4\n".to_string();
        let mut offsets = Vec::new();
        for (i, obj) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            writeln!(pdf, "{} 0 obj\n{obj}\nendobj", i + 1).unwrap();
        }
        let xref = pdf.len();
        writeln!(pdf, "xref\n0 {}\n0000000000 65535 f ", offsets.len() + 1).unwrap();
        for byte in offsets {
            writeln!(pdf, "{byte:010} 00000 n ").unwrap();
        }
        writeln!(pdf, "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF", objects.len() + 1).unwrap();
        fs::write(&path, pdf).unwrap();

        let preview = read_preview(temp.path(), &path, 1, [0; 3]).unwrap();
        if crate::pdfium::installed() {
            let Preview::Pdf { index, pages, picture } = preview else { panic!("expected rendered PDF") };
            assert_eq!((index, pages), (1, 2));
            assert_eq!(picture.pic.w, 2 * picture.pic.h);
        } else {
            assert!(matches!(preview, Preview::PdfNeedsEngine { installing: false }));
            eprintln!("PDFium is not installed; verified the inline setup state.");
        }
    }

    #[test]
    fn preview_is_bounded_and_does_not_follow_links() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let path = root.path().join("large");
        fs::write(&path, "a".repeat(PREVIEW_LIMIT + 50)).unwrap();
        let Preview::Text(preview) = read_preview(root.path(), &path, 0, [0; 3]).unwrap() else { panic!("expected text") };
        assert_eq!(preview.contents.len(), PREVIEW_LIMIT);
        assert!(preview.truncated);
        let secret = outside.path().join("outside");
        fs::write(&secret, "outside workspace").unwrap();
        assert!(read_preview(root.path(), &secret, 0, [0; 3]).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret, root.path().join("link")).unwrap();
            assert!(read_preview(root.path(), &root.path().join("link"), 0, [0; 3]).is_err());
        }
    }

    #[test]
    fn mp4_preview_dispatches_to_video_without_character_fallback() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let video = root.path().join("clip.mp4");
        let outside_video = outside.path().join("secret.mp4");
        fs::write(&outside_video, b"not-opened").unwrap();
        assert!(read_preview(root.path(), &outside_video, 0, [0; 3]).is_err());

        let created = std::process::Command::new("ffmpeg")
            .args(["-y", "-f", "lavfi", "-i", "color=c=blue:s=320x180:r=24:d=0.4", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&video)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !created {
            return;
        }
        match read_preview(root.path(), &video, 0, [0; 3]) {
            Ok(Preview::Video(play)) => {
                assert!(crate::pic::kitty());
                assert_eq!(play.dims, Some((320, 180)));
            }
            Ok(_) => panic!("expected Preview::Video for mp4"),
            Err(err) => {
                assert!(!crate::pic::kitty(), "{err}");
                assert!(err.contains("Kitty graphics"), "{err}");
            }
        }
    }

    #[test]
    fn office_and_html_files_preview_as_docs_and_images_fit_bounds() {
        use std::io::Write;

        let root = tempfile::tempdir().unwrap();
        let pptx_path = root.path().join("deck.pptx");
        let s1 = r#"<p:sld xmlns:p="p" xmlns:a="a"><a:p><a:r><a:t>Intro</a:t></a:r></a:p></p:sld>"#;
        let s2 = r#"<p:sld xmlns:p="p" xmlns:a="a"><a:p><a:r><a:t>Details</a:t></a:r></a:p></p:sld>"#;
        let mut z = zip::ZipWriter::new(File::create(&pptx_path).unwrap());
        for (name, body) in [("ppt/slides/slide1.xml", s1), ("ppt/slides/slide2.xml", s2)] {
            z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap();

        let Preview::Doc(mut doc) = read_preview(root.path(), &pptx_path, 0, [0; 3]).unwrap() else {
            panic!("expected Preview::Doc for pptx");
        };
        assert_eq!(doc.index, 0);
        assert_eq!(doc.doc.pages.len(), 2);
        assert_eq!(doc.unit_name(), "Slide");
        doc.set_page(1);
        assert_eq!(doc.index, 1);
        assert!(doc.doc.pages[1].contains("Details"));

        let html_path = root.path().join("page.html");
        fs::write(&html_path, "<html><body><h1>Hello</h1><p>World</p></body></html>").unwrap();
        let Preview::Doc(html_doc) = read_preview(root.path(), &html_path, 0, [0; 3]).unwrap() else {
            panic!("expected Preview::Doc for html");
        };
        assert!(html_doc.doc.pages[0].contains("Hello"));
        assert!(html_doc.raw.as_ref().is_some_and(|r| r.contents.contains("<h1>Hello</h1>")));

        let img_path = root.path().join("tall.png");
        let img = image::RgbaImage::from_pixel(100, 400, image::Rgba([10, 20, 30, 255]));
        img.save(&img_path).unwrap();
        let Preview::Image(mut pic) = read_preview(root.path(), &img_path, 0, [0; 3]).unwrap() else {
            panic!("expected Preview::Image");
        };
        let fitted = pic.fit_view_lines(40, 20, true);
        assert!(!fitted.is_empty() && fitted.len() <= 20, "fitted height={}", fitted.len());
    }
}
