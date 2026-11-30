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

pub fn root(dir: &Path) -> Option<PathBuf> {
    run(dir, "git", &["rev-parse", "--show-toplevel"]).ok().map(PathBuf::from)
}

pub fn branch(dir: &Path) -> Option<String> {
    run(dir, "git", &["rev-parse", "--abbrev-ref", "HEAD"]).ok()
}

/// New worktree on branch `tama/<slug>` under the data dir.
pub fn add_worktree(repo: &Path, slug: &str) -> Result<(PathBuf, String), String> {
    let name = repo.file_name().and_then(|s| s.to_str()).unwrap_or("repo");
    let base = dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("tama").join("worktrees");
    std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    let mut n = 0;
    loop {
        let suffix = if n == 0 { String::new() } else { format!("-{n}") };
        let branch = format!("tama/{slug}{suffix}");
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
pub fn diff(dir: &Path) -> String {
    let mut out = match run(dir, "git", &["diff", "HEAD", "--no-color", "--no-ext-diff"]) {
        Ok(d) => d,
        Err(e) => return format!("not a git repository here\n{e}"),
    };
    if let Ok(untracked) = run(dir, "git", &["ls-files", "--others", "--exclude-standard"]) {
        for f in untracked.lines().take(50) {
            let body = std::fs::read_to_string(dir.join(f)).unwrap_or_else(|_| "(binary)".into());
            out.push_str(&format!("\ndiff --git a/{f} b/{f}\nnew file\n+++ b/{f}\n"));
            for l in body.lines().take(400) {
                out.push('+');
                out.push_str(l);
                out.push('\n');
            }
        }
    }
    if out.trim().is_empty() {
        "no changes".into()
    } else {
        out
    }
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
