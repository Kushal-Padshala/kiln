//! Git plumbing: a worktree per thread, diff for review, commit/push/PR.
//! All blocking; callers run these on `spawn_blocking`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn run(dir: &Path, prog: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(prog)
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("{prog}: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    if out.status.success() {
        Ok(stdout)
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() { stdout } else { err })
    }
}

/// Top of the work tree containing `dir`, found by walking up to `.git`
/// (a directory, or a file in worktrees). No subprocess: this runs on the UI thread.
pub fn root(dir: &Path) -> Option<PathBuf> {
    let mut d = dir.canonicalize().ok()?;
    loop {
        if d.join(".git").exists() {
            return Some(d);
        }
        if !d.pop() {
            return None;
        }
    }
}

/// Current branch, read from HEAD (following a worktree's `gitdir:` pointer).
pub fn branch(dir: &Path) -> Option<String> {
    let dot = root(dir)?.join(".git");
    let gitdir = if dot.is_file() {
        let s = std::fs::read_to_string(&dot).ok()?;
        let p = PathBuf::from(s.strip_prefix("gitdir:")?.trim());
        if p.is_absolute() { p } else { dot.parent()?.join(p) }
    } else {
        dot
    };
    let head = std::fs::read_to_string(gitdir.join("HEAD")).ok()?;
    match head.trim().strip_prefix("ref: refs/heads/") {
        Some(b) => Some(b.to_string()),
        None => Some("HEAD".into()),
    }
}

/// New worktree on branch `kiln/<slug>` under the data dir.
pub fn add_worktree(repo: &Path, slug: &str) -> Result<(PathBuf, String), String> {
    let name = repo.file_name().and_then(|s| s.to_str()).unwrap_or("repo");
    let base = crate::store::data_dir().join("worktrees");
    std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    let mut n = 0;
    loop {
        let suffix = if n == 0 { String::new() } else { format!("-{n}") };
        let branch = format!("kiln/{slug}{suffix}");
        let path = base.join(format!("{name}-{slug}{suffix}"));
        let exists = run(repo, "git", &["rev-parse", "--verify", "--quiet", &branch]).is_ok();
        if !path.exists() && !exists {
            let p = path.to_string_lossy().to_string();
            run(repo, "git", &["worktree", "add", "-b", &branch, &p, "HEAD"])?;
            return Ok((path, branch));
        }
        n += 1;
    }
}

/// Tracked changes against HEAD plus untracked files shown as new.
/// The working tree as it stands, tracked and untracked files (minus ignored), written
/// as a tree object. It goes through a copy of the index, so the user's staging is untouched.
pub fn snapshot(dir: &Path) -> Result<String, String> {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let real = dir.join(run(dir, "git", &["rev-parse", "--git-path", "index"])?);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("kiln-index-{}-{n}", std::process::id()));
    // Starting from the real index keeps git's stat cache: only changed files get hashed.
    let _ = std::fs::copy(&real, &tmp);
    let with = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_INDEX_FILE", &tmp)
            .output()
            .map_err(|e| format!("git: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    };
    let tree = with(&["add", "-A"]).and_then(|_| with(&["write-tree"]));
    let _ = std::fs::remove_file(&tmp);
    tree
}

/// What changed from `base` (a tree from `snapshot`; `None` = HEAD) to the working tree now.
pub fn diff_from(dir: &Path, base: Option<&str>) -> String {
    const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    let now = match snapshot(dir) {
        Ok(t) => t,
        Err(e) => return format!("not a git repository here\n{e}"),
    };
    let base = match base {
        Some(b) => b.to_string(),
        None => run(dir, "git", &["rev-parse", "--verify", "-q", "HEAD^{tree}"]).unwrap_or_else(|_| EMPTY_TREE.into()),
    };
    let out = run(
        dir,
        "git",
        &["diff", "--no-color", "--no-ext-diff", "-M", &base, &now, "--",
          ".", ":(exclude)*.lock", ":(exclude)package-lock.json", ":(exclude)pnpm-lock.yaml"],
    )
    .unwrap_or_else(|e| e);
    if out.trim().is_empty() {
        return "no changes".into();
    }
    // A huge diff is not reviewable in a terminal; keep the first part.
    const CAP: usize = 20_000;
    if out.lines().nth(CAP).is_some() {
        let mut s: String = out.lines().take(CAP).collect::<Vec<_>>().join("\n");
        s.push_str("\n… diff truncated; see git diff for the rest");
        return s;
    }
    out
}

pub fn commit(dir: &Path, msg: &str) -> Result<String, String> {
    run(dir, "git", &["add", "-A"])?;
    run(dir, "git", &["commit", "-m", msg]).map(|o| o.lines().next().unwrap_or("committed").to_string())
}

pub fn push(dir: &Path) -> Result<String, String> {
    run(dir, "git", &["push", "-u", "origin", "HEAD"]).map(|_| "pushed".into())
}

pub fn pr(dir: &Path) -> Result<String, String> {
    run(dir, "gh", &["pr", "create", "--fill"]).map(|o| o.lines().last().unwrap_or("").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_diff_excludes_earlier_changes_and_keeps_index() {
        let d = std::env::temp_dir().join(format!("kiln-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let g = |a: &[&str]| run(&d, "git", a).unwrap();
        g(&["init", "-q"]);
        g(&["-c", "user.email=k@k", "-c", "user.name=k", "commit", "-q", "--allow-empty", "-m", "i"]);
        std::fs::write(d.join("mine.txt"), "user's own work\n").unwrap();
        g(&["add", "mine.txt"]);
        let base = snapshot(&d).unwrap();
        std::fs::write(d.join("agent.txt"), "agent wrote this\n").unwrap();
        let turn = diff_from(&d, Some(&base));
        assert!(turn.contains("agent.txt") && !turn.contains("mine.txt"), "{turn}");
        let all = diff_from(&d, None);
        assert!(all.contains("agent.txt") && all.contains("mine.txt"), "{all}");
        // The user's staging is untouched: agent.txt was never added to the real index.
        assert_eq!(g(&["diff", "--cached", "--name-only"]), "mine.txt");
        let _ = std::fs::remove_dir_all(&d);
    }
}
