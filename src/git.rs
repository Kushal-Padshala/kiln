//! Git plumbing: a worktree per thread, diff for review, commit/push/PR.
//! All blocking; callers run these on `spawn_blocking`.

use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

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

fn run_stdin(dir: &Path, prog: &str, args: &[&str], input: &str) -> Result<String, String> {
    let mut child = Command::new(prog)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{prog}: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input.as_bytes()).map_err(|e| format!("{prog}: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("{prog}: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    if out.status.success() {
        Ok(stdout)
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() { stdout } else { err })
    }
}

fn repo_root(dir: &Path) -> Result<PathBuf, String> {
    root(dir).ok_or_else(|| "not a git repository".to_string())
}

fn safe_repo_path(root: &Path, path: &str) -> Result<PathBuf, String> {
    let rel = Path::new(path);
    if path.is_empty() || rel.is_absolute() {
        return Err(format!("invalid repo path: {path}"));
    }
    for c in rel.components() {
        match c {
            Component::Normal(s) if s != ".git" => {}
            _ => return Err(format!("invalid repo path: {path}")),
        }
    }
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        if parent.exists() {
            let canon = parent.canonicalize().map_err(|e| format!("{path}: {e}"))?;
            if !canon.starts_with(root) {
                return Err(format!("path escapes repository: {path}"));
            }
        }
    }
    Ok(full)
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

pub fn stage_file(dir: &Path, path: &str) -> Result<String, String> {
    let root = repo_root(dir)?;
    let _ = safe_repo_path(&root, path)?;
    run(&root, "git", &["add", "--", path])?;
    Ok(format!("staged {path}"))
}

pub fn unstage_file(dir: &Path, path: &str) -> Result<String, String> {
    let root = repo_root(dir)?;
    let _ = safe_repo_path(&root, path)?;
    if run(&root, "git", &["rev-parse", "--verify", "-q", "HEAD"]).is_ok() {
        run(&root, "git", &["reset", "HEAD", "--", path])?;
    } else {
        run(&root, "git", &["rm", "--cached", "--", path])?;
    }
    Ok(format!("unstaged {path}"))
}

pub fn discard_file(dir: &Path, path: &str) -> Result<String, String> {
    let root = repo_root(dir)?;
    let target = safe_repo_path(&root, path)?;
    if run(&root, "git", &["ls-files", "--error-unmatch", "--", path]).is_ok() {
        run(&root, "git", &["checkout", "--", path])?;
    } else {
        let meta = std::fs::symlink_metadata(&target).map_err(|e| format!("{path}: {e}"))?;
        if meta.is_dir() {
            return Err(format!("{path}: is a directory"));
        }
        std::fs::remove_file(&target).map_err(|e| format!("{path}: {e}"))?;
    }
    Ok(format!("discarded {path}"))
}

/// Construct a minimal valid single-hunk unified patch for `git apply`.
pub fn hunk_patch(old_header: &str, new_header: &str, hunk: &str) -> String {
    let hunk = hunk.trim_end_matches('\n');
    format!("{old_header}\n{new_header}\n{hunk}\n")
}

/// Construct a single-hunk patch for a tracked path (`--- a/<path>`, `+++ b/<path>`).
#[cfg(test)]
pub fn file_hunk_patch(path: &str, hunk: &str) -> String {
    hunk_patch(&format!("--- a/{path}"), &format!("+++ b/{path}"), hunk)
}

pub fn stage_hunk(dir: &Path, patch: &str) -> Result<String, String> {
    let root = repo_root(dir)?;
    run_stdin(&root, "git", &["apply", "--cached", "-"], patch)?;
    Ok("staged hunk".into())
}

pub fn discard_hunk(dir: &Path, patch: &str) -> Result<String, String> {
    let root = repo_root(dir)?;
    run_stdin(&root, "git", &["apply", "-R", "-"], patch)?;
    Ok("discarded hunk".into())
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: String,
    pub is_main: bool,
    pub bare: bool,
    pub prunable: bool,
    pub dirty: bool,
    pub ahead: usize,
    pub behind: usize,
}

/// Parse `git worktree list --porcelain` into raw worktree entries without
/// running per-worktree status or rev-list checks.
fn parse_worktrees_porcelain(out: &str) -> Vec<Worktree> {
    let mut list = Vec::new();
    let mut cur: Option<Worktree> = None;
    let finish = |cur: Option<Worktree>, list: &mut Vec<Worktree>| {
        if let Some(mut w) = cur {
            if !w.bare && !w.path.exists() {
                w.prunable = true;
            }
            list.push(w);
        }
    };
    for line in out.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            finish(cur.take(), &mut list);
            continue;
        }
        if let Some(p) = line.strip_prefix("worktree ") {
            finish(cur.take(), &mut list);
            cur = Some(Worktree {
                path: PathBuf::from(p),
                branch: None,
                head: String::new(),
                is_main: list.is_empty(),
                bare: false,
                prunable: false,
                dirty: false,
                ahead: 0,
                behind: 0,
            });
            continue;
        }
        let Some(w) = cur.as_mut() else { continue };
        if let Some(h) = line.strip_prefix("HEAD ") {
            w.head = h.trim().to_string();
        } else if let Some(b) = line.strip_prefix("branch ") {
            let b = b.trim();
            w.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
        } else if line == "detached" {
            w.branch = None;
        } else if line == "bare" {
            w.bare = true;
        } else if line == "prunable" || line.starts_with("prunable ") {
            w.prunable = true;
        }
    }
    finish(cur.take(), &mut list);
    list
}

fn list_worktrees_raw(repo: &Path) -> Result<Vec<Worktree>, String> {
    let out = run(repo, "git", &["worktree", "list", "--porcelain"])?;
    Ok(parse_worktrees_porcelain(&out))
}

fn base_ref(repo: &Path, wts: &[Worktree]) -> Option<String> {
    if let Some(main) = wts.iter().find(|w| w.is_main && !w.bare) {
        if let Some(b) = &main.branch {
            return Some(b.clone());
        }
        if !main.head.is_empty() && !main.head.chars().all(|c| c == '0') {
            return Some(main.head.clone());
        }
    }
    for candidate in ["main", "master"] {
        let r = format!("refs/heads/{candidate}");
        if run(repo, "git", &["rev-parse", "--verify", "--quiet", &r]).is_ok() {
            return Some(candidate.to_string());
        }
    }
    None
}

/// List git worktrees (`git worktree list --porcelain`) with dirty status and
/// ahead/behind counts relative to the main checkout's branch (or main/master).
pub fn list_worktrees(repo: &Path) -> Result<Vec<Worktree>, String> {
    let mut wts = list_worktrees_raw(repo)?;
    let base = base_ref(repo, &wts);
    let anchor = wts.iter().find(|w| w.is_main).map(|w| w.path.clone()).unwrap_or_else(|| repo.to_path_buf());
    let anchor = if anchor.exists() { anchor } else { repo.to_path_buf() };

    for w in &mut wts {
        if !w.bare && !w.prunable && w.path.exists() {
            w.dirty = run(&w.path, "git", &["status", "--porcelain"])
                .is_ok_and(|s| !s.trim().is_empty());
        }
        if let Some(base) = &base {
            let target = w.branch.as_deref()
                .or_else(|| (!w.head.is_empty() && !w.head.chars().all(|c| c == '0')).then_some(w.head.as_str()));
            if let Some(target) = target {
                if target != base {
                    let range = format!("{base}...{target}");
                    if let Ok(counts) = run(&anchor, "git", &["rev-list", "--left-right", "--count", &range]) {
                        let mut parts = counts.split_whitespace();
                        w.behind = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                        w.ahead = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                    }
                }
            }
        }
    }
    Ok(wts)
}

/// Merge `branch` into the repository's main checkout (`git merge --no-edit <branch>`).
/// On conflict, aborts the merge so the main checkout stays clean and returns a clear error.
pub fn merge_worktree(repo: &Path, branch: &str) -> Result<String, String> {
    let wts = list_worktrees_raw(repo)?;
    let main = wts.iter().find(|w| w.is_main && !w.bare)
        .ok_or_else(|| "cannot merge: main checkout is missing or bare".to_string())?;
    if !main.path.exists() {
        return Err("cannot merge: main checkout directory does not exist".into());
    }
    let main_branch = main.branch.as_deref().unwrap_or("HEAD");
    if main_branch == branch {
        return Err(format!("{branch} is already the main checkout branch"));
    }
    match run(&main.path, "git", &["merge", "--no-edit", branch]) {
        Ok(out) => {
            let first = out.lines().next().unwrap_or("").trim();
            if first.is_empty() {
                Ok(format!("merged {branch} into {main_branch}"))
            } else {
                Ok(format!("merged {branch} into {main_branch}: {first}"))
            }
        }
        Err(err) => {
            if run(&main.path, "git", &["rev-parse", "--verify", "-q", "MERGE_HEAD"]).is_ok() {
                let files = run(&main.path, "git", &["diff", "--name-only", "--diff-filter=U"])
                    .unwrap_or_default();
                let _ = run(&main.path, "git", &["merge", "--abort"]);
                let list: Vec<&str> = files.lines().map(str::trim).filter(|s| !s.is_empty()).collect();
                if list.is_empty() {
                    return Err(format!("merge conflict merging {branch} into {main_branch}; merge aborted"));
                }
                return Err(format!(
                    "merge conflict in {} merging {branch} into {main_branch}; merge aborted",
                    list.join(", ")
                ));
            }
            Err(format!("merge {branch} into {main_branch} failed: {err}"))
        }
    }
}

/// Remove a worktree (`git worktree remove [--force] <path>`), prune stale
/// worktree metadata (`git worktree prune`), and optionally delete its branch
/// (`git branch -d/-D <branch>`).
pub fn remove_worktree(
    repo: &Path,
    path: &Path,
    branch: Option<&str>,
    force: bool,
    delete_branch: bool,
) -> Result<String, String> {
    let wts = list_worktrees_raw(repo)?;
    let main = wts.iter().find(|w| w.is_main);
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let target_canon = canon(path);
    if let Some(m) = main {
        if canon(&m.path) == target_canon {
            return Err("cannot remove the main worktree".into());
        }
    }
    let anchor = main.filter(|m| m.path.exists()).map(|m| m.path.as_path()).unwrap_or(repo);

    if path.exists() {
        let p_str = path.to_string_lossy().to_string();
        let args: Vec<&str> = if force {
            vec!["worktree", "remove", "--force", &p_str]
        } else {
            vec!["worktree", "remove", &p_str]
        };
        run(anchor, "git", &args)?;
    }
    run(anchor, "git", &["worktree", "prune"])?;

    let mut note = String::from("removed worktree");
    if delete_branch {
        if let Some(b) = branch.filter(|b| !b.is_empty()) {
            let is_main_branch = main.and_then(|m| m.branch.as_deref()) == Some(b);
            if !is_main_branch {
                let ref_name = format!("refs/heads/{b}");
                if run(anchor, "git", &["rev-parse", "--verify", "--quiet", &ref_name]).is_ok() {
                    let flag = if force { "-D" } else { "-d" };
                    run(anchor, "git", &["branch", flag, b])?;
                    note = format!("removed worktree and branch {b}");
                }
            }
        }
    }
    Ok(note)
}

/// Prune stale worktree administrative files (`git worktree prune`).
pub fn prune_worktrees(repo: &Path) -> Result<String, String> {
    run(repo, "git", &["worktree", "prune"])?;
    Ok("pruned stale worktree metadata".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let g = |a: &[&str]| run(dir.path(), "git", a).unwrap();
        g(&["init", "-q"]);
        g(&["-c", "user.email=k@k", "-c", "user.name=k", "commit", "-q", "--allow-empty", "-m", "init"]);
        dir
    }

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

    #[test]
    fn stage_and_unstage_single_file() {
        let dir = init_repo();
        let p = dir.path();
        std::fs::write(p.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(p.join("b.txt"), "beta\n").unwrap();

        assert!(stage_file(p, "a.txt").is_ok());
        assert_eq!(run(p, "git", &["diff", "--cached", "--name-only"]).unwrap(), "a.txt");

        assert!(unstage_file(p, "a.txt").is_ok());
        assert_eq!(run(p, "git", &["diff", "--cached", "--name-only"]).unwrap(), "");
    }

    #[test]
    fn discard_tracked_and_untracked_files() {
        let dir = init_repo();
        let p = dir.path();
        std::fs::write(p.join("tracked.txt"), "v1\n").unwrap();
        run(p, "git", &["add", "tracked.txt"]).unwrap();
        run(p, "git", &["-c", "user.email=k@k", "-c", "user.name=k", "commit", "-q", "-m", "add tracked"]).unwrap();

        std::fs::write(p.join("tracked.txt"), "v2-dirty\n").unwrap();
        std::fs::create_dir_all(p.join("sub")).unwrap();
        std::fs::write(p.join("sub/untracked.txt"), "temp\n").unwrap();

        // Works even when called from a subdirectory of the repo.
        assert!(discard_file(&p.join("sub"), "tracked.txt").is_ok());
        assert_eq!(std::fs::read_to_string(p.join("tracked.txt")).unwrap(), "v1\n");

        assert!(discard_file(p, "sub/untracked.txt").is_ok());
        assert!(!p.join("sub/untracked.txt").exists());

        // Rejects path traversal outside the repository.
        assert!(discard_file(p, "../outside.txt").is_err());
        assert!(discard_file(p, ".git/HEAD").is_err());
    }

    #[test]
    fn single_hunk_stage_and_discard() {
        let dir = init_repo();
        let p = dir.path();
        let initial: Vec<String> = (1..=20).map(|i| format!("line {i}")).collect();
        std::fs::write(p.join("multi.txt"), format!("{}\n", initial.join("\n"))).unwrap();
        run(p, "git", &["add", "multi.txt"]).unwrap();
        run(p, "git", &["-c", "user.email=k@k", "-c", "user.name=k", "commit", "-q", "-m", "multi"]).unwrap();

        // Edit line 2 and line 19 to produce two distinct hunks.
        let mut modified = initial.clone();
        modified[1] = "line 2 edited".into();
        modified[18] = "line 19 edited".into();
        std::fs::write(p.join("multi.txt"), format!("{}\n", modified.join("\n"))).unwrap();

        let diff = diff_from(p, None);
        let hunks: Vec<String> = {
            let lines: Vec<&str> = diff.lines().collect();
            let starts: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| l.starts_with("@@")).map(|(i, _)| i).collect();
            starts.iter().enumerate().map(|(idx, &s)| {
                let e = starts.get(idx + 1).copied().unwrap_or(lines.len());
                lines[s..e].join("\n")
            }).collect()
        };
        assert_eq!(hunks.len(), 2, "expected 2 hunks in:\n{diff}");

        // Stage only hunk 1.
        let patch1 = file_hunk_patch("multi.txt", &hunks[0]);
        assert!(patch1.starts_with("--- a/multi.txt\n+++ b/multi.txt\n@@ "));
        stage_hunk(p, &patch1).unwrap();

        let cached_diff = run(p, "git", &["diff", "--cached"]).unwrap();
        assert!(cached_diff.contains("line 2 edited"), "{cached_diff}");
        assert!(!cached_diff.contains("line 19 edited"), "{cached_diff}");

        // Discard only hunk 2 from working tree.
        let patch2 = file_hunk_patch("multi.txt", &hunks[1]);
        discard_hunk(p, &patch2).unwrap();

        let wt = std::fs::read_to_string(p.join("multi.txt")).unwrap();
        assert!(wt.contains("line 2 edited"), "{wt}");
        assert!(wt.contains("line 19\n"), "{wt}");
        assert!(!wt.contains("line 19 edited"), "{wt}");
    }

    #[test]
    fn new_file_hunk_patch_stages_and_discards() {
        let dir = init_repo();
        let p = dir.path();
        std::fs::write(p.join("fresh.txt"), "hello\nworld\n").unwrap();

        let patch = hunk_patch("--- /dev/null", "+++ b/fresh.txt", "@@ -0,0 +1,2 @@\n+hello\n+world");
        stage_hunk(p, &patch).unwrap();
        assert_eq!(run(p, "git", &["diff", "--cached", "--name-only"]).unwrap(), "fresh.txt");

        discard_hunk(p, &patch).unwrap();
        assert!(!p.join("fresh.txt").exists());
    }

    fn init_wt_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let g = |a: &[&str]| run(&repo, "git", a).unwrap();
        g(&["init", "-q", "-b", "main"]);
        g(&["config", "user.email", "test@kiln.local"]);
        g(&["config", "user.name", "Kiln Test"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        g(&["add", "README.md"]);
        g(&["commit", "-q", "-m", "initial"]);
        (dir, repo)
    }

    fn canon(p: &Path) -> PathBuf {
        std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
    }

    #[test]
    fn list_worktrees_detects_dirty_and_ahead_behind() {
        let (dir, repo) = init_wt_repo();
        let wt1 = dir.path().join("wt-1");
        let wt2 = dir.path().join("wt-2");
        run(&repo, "git", &["worktree", "add", "-b", "kiln/t1", wt1.to_str().unwrap(), "HEAD"]).unwrap();
        run(&repo, "git", &["worktree", "add", "-b", "kiln/t2", wt2.to_str().unwrap(), "HEAD"]).unwrap();

        // Advance wt1 by 2 commits and make it dirty.
        std::fs::write(wt1.join("a.txt"), "one\n").unwrap();
        run(&wt1, "git", &["add", "a.txt"]).unwrap();
        run(&wt1, "git", &["commit", "-q", "-m", "c1"]).unwrap();
        std::fs::write(wt1.join("b.txt"), "two\n").unwrap();
        run(&wt1, "git", &["add", "b.txt"]).unwrap();
        run(&wt1, "git", &["commit", "-q", "-m", "c2"]).unwrap();
        std::fs::write(wt1.join("dirty.txt"), "uncommitted\n").unwrap();

        // Advance main by 1 commit so wt1 and wt2 are 1 behind.
        std::fs::write(repo.join("main_only.txt"), "m\n").unwrap();
        run(&repo, "git", &["add", "main_only.txt"]).unwrap();
        run(&repo, "git", &["commit", "-q", "-m", "main commit"]).unwrap();

        let wts = list_worktrees(&repo).unwrap();
        assert_eq!(wts.len(), 3);

        let main_wt = wts.iter().find(|w| w.is_main).unwrap();
        assert_eq!(canon(&main_wt.path), canon(&repo));
        assert_eq!(main_wt.branch.as_deref(), Some("main"));
        assert!(!main_wt.dirty);
        assert_eq!((main_wt.ahead, main_wt.behind), (0, 0));

        let w1 = wts.iter().find(|w| w.branch.as_deref() == Some("kiln/t1")).unwrap();
        assert_eq!(canon(&w1.path), canon(&wt1));
        assert!(!w1.head.is_empty());
        assert!(w1.dirty);
        assert_eq!(w1.ahead, 2);
        assert_eq!(w1.behind, 1);

        let w2 = wts.iter().find(|w| w.branch.as_deref() == Some("kiln/t2")).unwrap();
        assert!(!w2.dirty);
        assert_eq!(w2.ahead, 0);
        assert_eq!(w2.behind, 1);
    }

    #[test]
    fn merge_worktree_merges_and_aborts_cleanly_on_conflict() {
        let (dir, repo) = init_wt_repo();
        let wt = dir.path().join("wt-merge");
        run(&repo, "git", &["worktree", "add", "-b", "kiln/t1", wt.to_str().unwrap(), "HEAD"]).unwrap();

        std::fs::write(wt.join("feature.txt"), "feature work\n").unwrap();
        run(&wt, "git", &["add", "feature.txt"]).unwrap();
        run(&wt, "git", &["commit", "-q", "-m", "add feature"]).unwrap();

        let msg = merge_worktree(&repo, "kiln/t1").unwrap();
        assert!(msg.contains("kiln/t1"), "{msg}");
        assert!(repo.join("feature.txt").exists());

        // Now create a conflict on README.md.
        let wt_conflict = dir.path().join("wt-conflict");
        run(&repo, "git", &["worktree", "add", "-b", "kiln/t2", wt_conflict.to_str().unwrap(), "HEAD"]).unwrap();

        std::fs::write(repo.join("README.md"), "main edit\n").unwrap();
        run(&repo, "git", &["add", "README.md"]).unwrap();
        run(&repo, "git", &["commit", "-q", "-m", "main edit"]).unwrap();

        std::fs::write(wt_conflict.join("README.md"), "wt edit\n").unwrap();
        run(&wt_conflict, "git", &["add", "README.md"]).unwrap();
        run(&wt_conflict, "git", &["commit", "-q", "-m", "wt edit"]).unwrap();

        let err = merge_worktree(&repo, "kiln/t2").unwrap_err();
        assert!(err.contains("conflict") && err.contains("README.md"), "{err}");
        // Main checkout must be left clean (merge aborted, no MERGE_HEAD).
        assert!(run(&repo, "git", &["rev-parse", "--verify", "-q", "MERGE_HEAD"]).is_err());
        assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap(), "main edit\n");
    }

    #[test]
    fn remove_worktree_handles_clean_dirty_and_stale() {
        let (dir, repo) = init_wt_repo();
        let wt = dir.path().join("wt-rem");
        run(&repo, "git", &["worktree", "add", "-b", "kiln/t1", wt.to_str().unwrap(), "HEAD"]).unwrap();

        // Dirty worktree refuses non-forced removal.
        std::fs::write(wt.join("dirty.txt"), "wip\n").unwrap();
        let err = remove_worktree(&repo, &wt, Some("kiln/t1"), false, true).unwrap_err();
        assert!(!err.is_empty());
        assert!(wt.exists());

        // Forced removal deletes both the dirty worktree and its branch.
        let msg = remove_worktree(&repo, &wt, Some("kiln/t1"), true, true).unwrap();
        assert!(msg.contains("kiln/t1"), "{msg}");
        assert!(!wt.exists());
        assert!(run(&repo, "git", &["rev-parse", "--verify", "--quiet", "refs/heads/kiln/t1"]).is_err());

        // Clean merged worktree removes without force.
        let wt2 = dir.path().join("wt-clean");
        run(&repo, "git", &["worktree", "add", "-b", "kiln/t2", wt2.to_str().unwrap(), "HEAD"]).unwrap();
        remove_worktree(&repo, &wt2, Some("kiln/t2"), false, true).unwrap();
        assert!(!wt2.exists());
        assert!(run(&repo, "git", &["rev-parse", "--verify", "--quiet", "refs/heads/kiln/t2"]).is_err());

        // Manually deleted directory is pruned cleanly.
        let wt3 = dir.path().join("wt-stale");
        run(&repo, "git", &["worktree", "add", "-b", "kiln/t3", wt3.to_str().unwrap(), "HEAD"]).unwrap();
        std::fs::remove_dir_all(&wt3).unwrap();
        let listed = list_worktrees(&repo).unwrap();
        assert!(listed.iter().any(|w| w.branch.as_deref() == Some("kiln/t3") && w.prunable));
        remove_worktree(&repo, &wt3, Some("kiln/t3"), false, true).unwrap();
        let listed_after = list_worktrees(&repo).unwrap();
        assert!(!listed_after.iter().any(|w| w.branch.as_deref() == Some("kiln/t3")));

        // Main worktree cannot be removed.
        assert!(remove_worktree(&repo, &repo, Some("main"), true, true).is_err());
    }
}
