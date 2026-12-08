use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use ratatui::layout::Rect;
use tokio::sync::mpsc::UnboundedSender;

use crate::event::Msg;

const PREVIEW_LIMIT: usize = 256 * 1024;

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

type Folder = Result<Vec<Entry>, String>;

pub enum Update {
    Folder(u64, PathBuf, Folder),
    Preview(u64, Result<Text, String>),
}

#[derive(Default)]
pub struct Explorer {
    pub root: PathBuf,
    pub folders: HashMap<PathBuf, Option<Folder>>,
    pub expanded: HashSet<PathBuf>,
    pub selected: Option<PathBuf>,
    pub top: usize,
    pub preview_path: Option<PathBuf>,
    pub preview: Option<Result<Text, String>>,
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

    pub fn activate(&mut self, path: PathBuf, out: &UnboundedSender<Msg>) {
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
            Kind::File => {
                self.preview_path = Some(path.clone());
                self.preview = None;
                self.preview_top = 0;
                self.preview_id = self.preview_id.wrapping_add(1);
                let (root, id, out) = (self.root.clone(), self.preview_id, out.clone());
                tokio::task::spawn_blocking(move || {
                    let result = read_text(&root, &path).map_err(|e| e.to_string());
                    let _ = out.send(Msg::Explorer(Update::Preview(id, result)));
                });
            }
            Kind::Link | Kind::Other => {
                self.preview_id = self.preview_id.wrapping_add(1);
                self.preview_path = Some(path);
                self.preview_top = 0;
                self.preview = Some(Err("Links and special files are not opened by the explorer.".into()));
            }
        }
    }

    pub fn update(&mut self, update: Update) {
        match update {
            Update::Folder(epoch, path, result) if self.epoch == epoch => {
                self.folders.insert(path, Some(result));
            }
            Update::Preview(id, result) if self.preview_id == id => self.preview = Some(result),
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

fn read_text(root: &Path, path: &Path) -> io::Result<Text> {
    let path = contained(root, path)?;
    if !path.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Not a regular file"));
    }
    let mut bytes = Vec::new();
    File::open(&path)?.take((PREVIEW_LIMIT + 1) as u64).read_to_end(&mut bytes)?;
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
        explorer.activate(root.join("src"), &tx);
        let Some(Msg::Explorer(update)) = rx.recv().await else { panic!("expected children") };
        explorer.update(update);
        assert_eq!(explorer.rows()[1].1, 1);
        explorer.activate(root.join("src/main.rs"), &tx);
        let Some(Msg::Explorer(update)) = rx.recv().await else { panic!("expected preview") };
        explorer.update(update);
        assert_eq!(explorer.preview.as_ref().unwrap().as_ref().unwrap().contents, "fn main() {}");
        explorer.activate(root.join("src"), &tx);
        assert_eq!(explorer.rows().len(), 2);
    }

    #[test]
    fn preview_is_bounded_and_does_not_follow_links() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let path = root.path().join("large");
        fs::write(&path, "a".repeat(PREVIEW_LIMIT + 50)).unwrap();
        let preview = read_text(root.path(), &path).unwrap();
        assert_eq!(preview.contents.len(), PREVIEW_LIMIT);
        assert!(preview.truncated);
        let secret = outside.path().join("outside");
        fs::write(&secret, "outside workspace").unwrap();
        assert!(read_text(root.path(), &secret).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret, root.path().join("link")).unwrap();
            assert!(read_text(root.path(), &root.path().join("link")).is_err());
        }
    }
}
