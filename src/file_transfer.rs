use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use tokio::sync::mpsc::{self, UnboundedSender};

use crate::event::Msg;

pub enum Request {
    Copy(PathBuf),
    Paste {
        root: PathBuf,
        dir: PathBuf,
        paths: Option<Vec<PathBuf>>,
    },
}

pub enum Update {
    Notice(String),
    Pasted {
        root: PathBuf,
        dir: PathBuf,
        files: Vec<PathBuf>,
        error: Option<String>,
    },
}

// Serialize clipboard operations so an immediate paste cannot overtake a copy.
pub fn start(out: UnboundedSender<Msg>) -> UnboundedSender<Request> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut local = None;
        while let Some(request) = rx.recv().await {
            let update = match handle(request, &mut local).await {
                Ok(update) => update,
                Err(e) => Update::Notice(format!("{e:#}")),
            };
            if out.send(Msg::FileTransfer(update)).is_err() {
                break;
            }
        }
    });
    tx
}

async fn handle(request: Request, local: &mut Option<PathBuf>) -> Result<Update> {
    match request {
        Request::Copy(path) => {
            ensure!(
                tokio::fs::symlink_metadata(&path).await?.is_file(),
                "Select a regular file to copy"
            );
            if crate::attachment::NATIVE {
                crate::attachment::copy_file(&path).await?;
            } else {
                *local = Some(path.clone());
            }
            Ok(Update::Notice(format!(
                "Copied {} · select a destination and paste",
                name(&path)
            )))
        }
        Request::Paste { root, dir, paths } => {
            let paths = match paths {
                Some(paths) => paths,
                None if crate::attachment::NATIVE => crate::attachment::clipboard_files().await?,
                None => local.iter().cloned().collect(),
            };
            ensure!(!paths.is_empty(), "No files to paste · copy a file first");
            Ok(tokio::task::spawn_blocking(move || {
                let mut files = Vec::new();
                let mut error = None;
                for path in paths {
                    match paste_file(&root, &dir, &path) {
                        Ok(dest) => files.push(dest),
                        Err(e) => {
                            error = Some(format!("Could not paste {}: {e:#}", name(&path)));
                            break;
                        }
                    }
                }
                Update::Pasted {
                    root,
                    dir,
                    files,
                    error,
                }
            })
            .await?)
        }
    }
}

pub fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn paste_file(root: &Path, dir: &Path, source: &Path) -> Result<PathBuf> {
    let dest_dir =
        crate::explorer::contained(root, dir).context("Destination is not a workspace folder")?;
    ensure!(dest_dir.is_dir(), "Destination is not a folder");
    ensure!(
        fs::symlink_metadata(source)?.is_file(),
        "Only regular files can be pasted"
    );
    let mut input = fs::File::open(source)?;
    let meta = input.metadata()?;
    ensure!(meta.is_file(), "Only regular files can be pasted");

    // Stage beside the destination: failures leave no partial file, and a collision
    // (even with a symlink) never opens or truncates an existing entry.
    let mut staged = tempfile::NamedTempFile::new_in(&dest_dir)?;
    io::copy(&mut input, staged.as_file_mut())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staged
            .as_file()
            .set_permissions(fs::Permissions::from_mode(
                meta.permissions().mode() & 0o777,
            ))?;
    }
    let original = source.file_name().context("Missing file name")?;
    for n in 0u64.. {
        let file_name = if n == 0 {
            original.to_owned()
        } else {
            let mut candidate = OsString::from(source.file_stem().unwrap_or(original));
            if n == 1 {
                candidate.push(" copy");
            } else {
                candidate.push(format!(" copy {n}"));
            }
            if let Some(ext) = source.extension() {
                candidate.push(".");
                candidate.push(ext);
            }
            candidate
        };
        match staged.persist_noclobber(dest_dir.join(&file_name)) {
            Ok(_) => return Ok(dir.join(file_name)),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => staged = e.file,
            Err(e) => return Err(e.error.into()),
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_preserves_bytes_and_never_replaces_a_collision() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("folder");
        fs::create_dir(&dir).unwrap();
        let file = root.path().join("diagram.v2.png");
        let bytes = [0, 255, 1, 0];
        fs::write(&file, bytes).unwrap();
        assert_eq!(
            paste_file(root.path(), &dir, &file).unwrap(),
            dir.join("diagram.v2.png")
        );
        fs::write(dir.join("diagram.v2.png"), "existing").unwrap();
        for name in ["diagram.v2 copy.png", "diagram.v2 copy 2.png"] {
            assert_eq!(
                paste_file(root.path(), &dir, &file).unwrap(),
                dir.join(name)
            );
            assert_eq!(fs::read(dir.join(name)).unwrap(), bytes);
        }
        assert_eq!(fs::read(dir.join("diagram.v2.png")).unwrap(), b"existing");
        assert_eq!(fs::read(&file).unwrap(), bytes);
        let dot = root.path().join(".env");
        fs::write(&dot, "").unwrap();
        assert_eq!(
            paste_file(root.path(), root.path(), &dot).unwrap(),
            root.path().join(".env copy")
        );
    }

    #[cfg(unix)]
    #[test]
    fn paste_refuses_links_folders_and_destinations_outside_the_workspace() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let file = other.path().join("source.txt");
        fs::write(&file, "source").unwrap();
        let link = root.path().join("jump");
        symlink(other.path(), &link).unwrap();
        assert!(paste_file(root.path(), &link, &file).is_err());
        assert!(paste_file(root.path(), other.path(), &file).is_err());
        assert!(paste_file(root.path(), root.path(), &link).is_err());
        assert!(paste_file(root.path(), root.path(), other.path()).is_err());
        symlink(&file, root.path().join("source.txt")).unwrap();
        let copied = paste_file(root.path(), root.path(), &file).unwrap();
        assert_eq!(copied, root.path().join("source copy.txt"));
        assert_eq!(fs::read(file).unwrap(), b"source");
    }
}
