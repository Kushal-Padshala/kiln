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
    if path.is_empty() || path.contains('\0') || rel.is_absolute() {
        return Err(format!("invalid repo path: {path}"));
    }
    let has_git_component = |p: &Path| {
        p.components().any(|c| {
            matches!(
                c,
                Component::Normal(s) if s.to_str().is_some_and(|n| n.eq_ignore_ascii_case(".git"))
            )
        })
    };
    for c in rel.components() {
        match c {
            Component::Normal(s) if !s.to_str().is_some_and(|n| n.eq_ignore_ascii_case(".git")) => {}
            _ => return Err(format!("invalid repo path: {path}")),
        }
    }
    let canon_root = root.canonicalize().map_err(|e| format!("repo root: {e}"))?;
    let full = canon_root.join(rel);
    if let Ok(meta) = std::fs::symlink_metadata(&full) {
        if meta.file_type().is_symlink() {
            let canon = full
                .canonicalize()
                .map_err(|e| format!("path escapes repository: {path}: {e}"))?;
            if !canon.starts_with(&canon_root) {
                return Err(format!("path escapes repository: {path}"));
            }
            if let Ok(rel_canon) = canon.strip_prefix(&canon_root) {
                if has_git_component(rel_canon) {
                    return Err(format!("invalid repo path: {path}"));
                }
            }
        }
    }
    let mut ancestor = full.parent();
    while let Some(p) = ancestor {
        if std::fs::symlink_metadata(p).is_ok() {
            let canon = p.canonicalize().map_err(|e| format!("{path}: {e}"))?;
            if !canon.starts_with(&canon_root) {
                return Err(format!("path escapes repository: {path}"));
            }
            if let Ok(rel_canon) = canon.strip_prefix(&canon_root) {
                if has_git_component(rel_canon) {
                    return Err(format!("invalid repo path: {path}"));
                }
            }
            break;
        }
        ancestor = p.parent();
    }
    Ok(full)
}

/// Decode a git C-quoted path (e.g. `"a/foo \"bar\".txt"` or `"caf\303\251.txt"`),
/// or return the input unchanged if it is not quoted.
pub fn unquote_git_path(s: &str) -> String {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return s.to_string();
    }
    let inner = &bytes[1..bytes.len() - 1];
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        if inner[i] != b'\\' {
            out.push(inner[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i >= inner.len() {
            out.push(b'\\');
            break;
        }
        match inner[i] {
            b'a' => { out.push(0x07); i += 1; }
            b'b' => { out.push(0x08); i += 1; }
            b't' => { out.push(b'\t'); i += 1; }
            b'n' => { out.push(b'\n'); i += 1; }
            b'v' => { out.push(0x0b); i += 1; }
            b'f' => { out.push(0x0c); i += 1; }
            b'r' => { out.push(b'\r'); i += 1; }
            b'"' => { out.push(b'"'); i += 1; }
            b'\\' => { out.push(b'\\'); i += 1; }
            b'0'..=b'7' => {
                let mut val: u8 = 0;
                let mut count = 0;
                while i < inner.len() && count < 3 && (b'0'..=b'7').contains(&inner[i]) {
                    val = val.wrapping_mul(8).wrapping_add(inner[i] - b'0');
                    i += 1;
                    count += 1;
                }
                out.push(val);
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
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

const DIFF_CAP: usize = 20_000;
const DIFF_EXCLUDES: &[&str] = &[".", ":(exclude)*.lock", ":(exclude)package-lock.json", ":(exclude)pnpm-lock.yaml"];

fn format_diff_output(out: Result<String, String>, empty_msg: &str) -> String {
    let out = out.unwrap_or_else(|e| e);
    if out.trim().is_empty() {
        return empty_msg.into();
    }
    // A huge diff is not reviewable in a terminal; keep the first part.
    if out.lines().nth(DIFF_CAP).is_some() {
        let mut s: String = out.lines().take(DIFF_CAP).collect::<Vec<_>>().join("\n");
        s.push_str("\n… diff truncated; see git diff for the rest");
        return s;
    }
    out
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
    let mut args = vec!["diff", "--no-color", "--no-ext-diff", "-M", &base, &now, "--"];
    args.extend_from_slice(DIFF_EXCLUDES);
    format_diff_output(run(dir, "git", &args), "no changes")
}

/// Unstaged changes: index vs working tree (including untracked files).
pub fn diff_unstaged(dir: &Path) -> String {
    let root = match repo_root(dir) {
        Ok(r) => r,
        Err(e) => return format!("not a git repository here\n{e}"),
    };
    if let Ok(index_tree) = run(&root, "git", &["write-tree"]) {
        let out = diff_from(&root, Some(&index_tree));
        return if out == "no changes" { "no unstaged changes".into() } else { out };
    }
    let mut args = vec!["diff", "--no-color", "--no-ext-diff", "-M", "--"];
    args.extend_from_slice(DIFF_EXCLUDES);
    format_diff_output(run(&root, "git", &args), "no unstaged changes")
}

/// Staged changes: HEAD vs index.
pub fn diff_staged(dir: &Path) -> String {
    let root = match repo_root(dir) {
        Ok(r) => r,
        Err(e) => return format!("not a git repository here\n{e}"),
    };
    let mut args = vec!["diff", "--cached", "--no-color", "--no-ext-diff", "-M", "--"];
    args.extend_from_slice(DIFF_EXCLUDES);
    format_diff_output(run(&root, "git", &args), "no staged changes")
}

fn validate_patch_paths(root: &Path, patch: &str) -> Result<(), String> {
    for l in patch.lines() {
        if let Some(rest) = l.strip_prefix("--- ").or_else(|| l.strip_prefix("+++ ")) {
            let raw = rest.trim();
            if raw == "/dev/null" {
                continue;
            }
            let unquoted = unquote_git_path(raw);
            let rel = unquoted
                .strip_prefix("a/")
                .or_else(|| unquoted.strip_prefix("b/"))
                .unwrap_or(&unquoted);
            let _ = safe_repo_path(root, rel)?;
        } else if let Some(rest) = l.strip_prefix("rename from ").or_else(|| l.strip_prefix("rename to ")) {
            let unquoted = unquote_git_path(rest.trim());
            let _ = safe_repo_path(root, &unquoted)?;
        }
    }
    Ok(())
}

fn path_differs_between_tree_and_index(root: &Path, tree: &str, path: &str, rename_from: Option<&str>) -> bool {
    let mut args = vec!["diff", "--cached", "--quiet", tree, "--"];
    if let Some(old) = rename_from {
        args.push(old);
    }
    args.push(path);
    match Command::new("git").args(&args).current_dir(root).status() {
        Ok(status) => !status.success(),
        Err(_) => true,
    }
}

fn diff_tree_paths(root: &Path, from_tree: &str, to_tree: &str, path: &str, rename_from: Option<&str>) -> Result<String, String> {
    let mut args = vec!["diff", "--no-color", "--no-ext-diff", "--binary", "-M", from_tree, to_tree, "--"];
    if let Some(old) = rename_from {
        args.push(old);
    }
    args.push(path);
    run(root, "git", &args)
}

fn find_staged_rename_source(root: &Path, path: &str) -> Option<String> {
    let out = run(root, "git", &["diff", "--cached", "--name-status", "-M", "-z"]).ok()?;
    let mut parts = out.split('\0').filter(|s| !s.is_empty());
    while let Some(status) = parts.next() {
        if status.starts_with('R') {
            let old = parts.next()?;
            let new = parts.next()?;
            if new == path {
                return Some(old.to_string());
            }
        } else if status.starts_with('C') {
            let _ = parts.next()?;
            let _ = parts.next()?;
        } else {
            let _ = parts.next()?;
        }
    }
    None
}

fn remove_worktree_file(target: &Path, path: &str) -> Result<(), String> {
    match std::fs::symlink_metadata(target) {
        Ok(meta) => {
            if meta.is_dir() {
                return Err(format!("{path}: is a directory"));
            }
            std::fs::remove_file(target).map_err(|e| format!("{path}: {e}"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

fn discard_path_to_head(root: &Path, path: &str, has_head: bool) -> Result<(), String> {
    let target = safe_repo_path(root, path)?;
    let in_head = has_head && !run(root, "git", &["ls-tree", "-z", "--name-only", "HEAD", "--", path])?.is_empty();
    if in_head {
        run(root, "git", &["reset", "-q", "HEAD", "--", path])?;
        run(root, "git", &["checkout", "-q", "--", path])?;
    } else {
        if run(root, "git", &["ls-files", "--error-unmatch", "--", path]).is_ok() {
            if has_head {
                run(root, "git", &["reset", "-q", "HEAD", "--", path])?;
            } else {
                run(root, "git", &["rm", "--cached", "-q", "-f", "--", path])?;
            }
        }
        remove_worktree_file(&target, path)?;
    }
    Ok(())
}

fn discard_path_to_index(root: &Path, path: &str) -> Result<(), String> {
    let target = safe_repo_path(root, path)?;
    if run(root, "git", &["ls-files", "--error-unmatch", "--", path]).is_ok() {
        run(root, "git", &["checkout", "-q", "--", path])?;
    } else {
        remove_worktree_file(&target, path)?;
    }
    Ok(())
}

#[cfg(test)]
pub fn stage_file(dir: &Path, path: &str) -> Result<String, String> {
    stage_file_with_rename(dir, path, None)
}

pub fn stage_file_with_rename(dir: &Path, path: &str, rename_from: Option<&str>) -> Result<String, String> {
    let root = repo_root(dir)?;
    let _ = safe_repo_path(&root, path)?;
    let mut args = vec!["add", "--"];
    if let Some(old) = rename_from {
        let _ = safe_repo_path(&root, old)?;
        args.push(old);
    }
    args.push(path);
    run(&root, "git", &args)?;
    Ok(format!("staged {path}"))
}

pub fn stage_turn_file(
    dir: &Path,
    base: Option<&str>,
    patch: &str,
    path: &str,
    rename_from: Option<&str>,
) -> Result<String, String> {
    let root = repo_root(dir)?;
    let _ = safe_repo_path(&root, path)?;
    if let Some(old) = rename_from {
        let _ = safe_repo_path(&root, old)?;
    }
    let Some(base_tree) = base else {
        return stage_file_with_rename(&root, path, rename_from);
    };
    if !path_differs_between_tree_and_index(&root, base_tree, path, rename_from) {
        return stage_file_with_rename(&root, path, rename_from);
    }
    let now = snapshot(&root)?;
    let computed = diff_tree_paths(&root, base_tree, &now, path, rename_from)?;
    let use_patch = if computed.trim().is_empty() { patch.to_string() } else { format!("{computed}\n") };
    if use_patch.trim().is_empty() {
        return Err(format!("no turn changes to stage for {path}"));
    }
    validate_patch_paths(&root, &use_patch)?;
    if run_stdin(&root, "git", &["apply", "--cached", "--check", "-"], &use_patch).is_err() {
        return Err(format!(
            "cannot stage turn changes for {path}: file has pre-turn unstaged/staged differences from index; switch to unstaged view"
        ));
    }
    run_stdin(&root, "git", &["apply", "--cached", "-"], &use_patch)?;
    Ok(format!("staged turn changes for {path}"))
}

#[cfg(test)]
pub fn unstage_file(dir: &Path, path: &str) -> Result<String, String> {
    unstage_file_with_rename(dir, path, None)
}

pub fn unstage_file_with_rename(dir: &Path, path: &str, rename_from: Option<&str>) -> Result<String, String> {
    let root = repo_root(dir)?;
    let _ = safe_repo_path(&root, path)?;
    let detected = if rename_from.is_none() { find_staged_rename_source(&root, path) } else { None };
    let old = rename_from.or(detected.as_deref());
    if let Some(old_path) = old {
        let _ = safe_repo_path(&root, old_path)?;
    }
    let has_head = run(&root, "git", &["rev-parse", "--verify", "-q", "HEAD"]).is_ok();
    let mut paths = Vec::new();
    if let Some(old_path) = old {
        paths.push(old_path);
    }
    paths.push(path);
    if has_head {
        let mut args = vec!["reset", "-q", "HEAD", "--"];
        args.extend(paths);
        run(&root, "git", &args)?;
    } else {
        let mut args = vec!["rm", "--cached", "-q", "-f", "--ignore-unmatch", "--"];
        args.extend(paths);
        run(&root, "git", &args)?;
    }
    Ok(format!("unstaged {path}"))
}

#[cfg(test)]
pub fn discard_file(dir: &Path, path: &str) -> Result<String, String> {
    discard_uncommitted_file(dir, path, None)
}

pub fn discard_uncommitted_file(dir: &Path, path: &str, rename_from: Option<&str>) -> Result<String, String> {
    let root = repo_root(dir)?;
    let _ = safe_repo_path(&root, path)?;
    let detected = if rename_from.is_none() { find_staged_rename_source(&root, path) } else { None };
    let old = rename_from.or(detected.as_deref());
    if let Some(old_path) = old {
        let _ = safe_repo_path(&root, old_path)?;
    }
    let has_head = run(&root, "git", &["rev-parse", "--verify", "-q", "HEAD"]).is_ok();
    if let Some(old_path) = old {
        discard_path_to_head(&root, old_path, has_head)?;
    }
    discard_path_to_head(&root, path, has_head)?;
    Ok(format!("discarded {path}"))
}

pub fn discard_unstaged_file(dir: &Path, path: &str, rename_from: Option<&str>) -> Result<String, String> {
    let root = repo_root(dir)?;
    let _ = safe_repo_path(&root, path)?;
    if let Some(old_path) = rename_from {
        let _ = safe_repo_path(&root, old_path)?;
        discard_path_to_index(&root, old_path)?;
    }
    discard_path_to_index(&root, path)?;
    Ok(format!("discarded unstaged changes for {path}"))
}

pub fn discard_turn_file(
    dir: &Path,
    base: Option<&str>,
    patch: &str,
    path: &str,
    rename_from: Option<&str>,
) -> Result<String, String> {
    let root = repo_root(dir)?;
    let _ = safe_repo_path(&root, path)?;
    if let Some(old) = rename_from {
        let _ = safe_repo_path(&root, old)?;
    }
    let mut use_patch = if !patch.trim().is_empty()
        && !patch.contains("Binary files ")
        && !patch.contains("… diff truncated")
    {
        patch.to_string()
    } else if let Some(b) = base {
        let now = snapshot(&root)?;
        diff_tree_paths(&root, b, &now, path, rename_from)?
    } else {
        return Err(format!("cannot safely isolate turn changes for {path}"));
    };
    if use_patch.trim().is_empty() {
        return Err(format!("no turn changes to discard for {path}"));
    }
    if !use_patch.ends_with('\n') {
        use_patch.push('\n');
    }
    validate_patch_paths(&root, &use_patch)?;
    if let Err(e) = run_stdin(&root, "git", &["apply", "--check", "-R", "-"], &use_patch) {
        return Err(format!("cannot safely isolate turn changes for {path}: {e}"));
    }
    run_stdin(&root, "git", &["apply", "-R", "-"], &use_patch)?;
    Ok(format!("discarded turn changes for {path}"))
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
    validate_patch_paths(&root, patch)?;
    if let Err(e) = run_stdin(&root, "git", &["apply", "--cached", "--check", "-"], patch) {
        if run_stdin(&root, "git", &["apply", "--cached", "--reverse", "--check", "-"], patch).is_ok() {
            return Err("hunk is already staged in the index".into());
        }
        return Err(format!("cannot stage hunk against index (file may be partially staged; switch to unstaged view): {e}"));
    }
    run_stdin(&root, "git", &["apply", "--cached", "-"], patch)?;
    Ok("staged hunk".into())
}

pub fn stage_turn_hunk(dir: &Path, base: Option<&str>, path: &str, patch: &str) -> Result<String, String> {
    let root = repo_root(dir)?;
    let _ = safe_repo_path(&root, path)?;
    validate_patch_paths(&root, patch)?;
    if let Some(b) = base {
        if path_differs_between_tree_and_index(&root, b, path, None) {
            if let Err(e) = run_stdin(&root, "git", &["apply", "--cached", "--check", "-"], patch) {
                if run_stdin(&root, "git", &["apply", "--cached", "--reverse", "--check", "-"], patch).is_ok() {
                    return Err("hunk is already staged in the index".into());
                }
                return Err(format!(
                    "cannot stage turn hunk for {path}: pre-turn unstaged/staged changes conflict with index; switch to unstaged view ({e})"
                ));
            }
            run_stdin(&root, "git", &["apply", "--cached", "-"], patch)?;
            return Ok("staged hunk".into());
        }
    }
    stage_hunk(&root, patch)
}

pub fn unstage_hunk(dir: &Path, patch: &str) -> Result<String, String> {
    let root = repo_root(dir)?;
    validate_patch_paths(&root, patch)?;
    if let Err(e) = run_stdin(&root, "git", &["apply", "--cached", "--reverse", "--check", "-"], patch) {
        return Err(format!("cannot unstage hunk from index: {e}"));
    }
    run_stdin(&root, "git", &["apply", "--cached", "-R", "-"], patch)?;
    Ok("unstaged hunk".into())
}

pub fn discard_hunk(dir: &Path, patch: &str) -> Result<String, String> {
    let root = repo_root(dir)?;
    validate_patch_paths(&root, patch)?;
    if let Err(e) = run_stdin(&root, "git", &["apply", "--check", "-R", "-"], patch) {
        return Err(format!("cannot discard hunk: {e}"));
    }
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
    let main_status = run(&main.path, "git", &["status", "--porcelain"])?;
    if !main_status.trim().is_empty() {
        return Err(format!(
            "cannot merge {branch}: main checkout ({main_branch}) has uncommitted changes; commit or stash them first"
        ));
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
    if let Some(b) = branch.filter(|b| !b.is_empty()) {
        let is_main_branch = main.and_then(|m| m.branch.as_deref()) == Some(b);
        if !is_main_branch {
            let ref_name = format!("refs/heads/{b}");
            if run(anchor, "git", &["rev-parse", "--verify", "--quiet", &ref_name]).is_ok() {
                if delete_branch {
                    match run(anchor, "git", &["branch", "-d", b]) {
                        Ok(_) => note = format!("removed worktree and branch {b}"),
                        Err(e) if e.contains("not fully merged") => {
                            note = format!("removed worktree (kept unmerged branch {b})");
                        }
                        Err(e) => return Err(e),
                    }
                } else {
                    note = format!("removed worktree (kept branch {b})");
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    Head,
    Branch,
    Remote,
    Tag,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphRef {
    pub kind: RefKind,
    pub name: String,
    pub is_head: bool,
}

#[derive(Clone, Debug)]
pub struct GraphCommit {
    pub hash: String,
    pub short: String,
    pub parents: Vec<String>,
    pub refs: Vec<GraphRef>,
    pub author: String,
    pub email: String,
    pub time: i64,
    pub subject: String,
    pub uncommitted: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphSpan {
    pub ch: char,
    pub color: usize,
}

#[derive(Clone, Debug)]
pub struct GraphRow {
    pub color: usize,
    pub node: Vec<GraphSpan>,
    pub connector: Option<Vec<GraphSpan>>,
}

#[derive(Clone, Debug)]
pub struct CommitFile {
    pub status: char,
    pub path: String,
    pub old_path: Option<String>,
    pub adds: usize,
    pub dels: usize,
    pub diff_line: usize,
}

#[derive(Clone, Debug)]
pub struct CommitDetail {
    pub hash: String,
    pub parents: Vec<String>,
    pub refs: Vec<GraphRef>,
    pub author: String,
    pub email: String,
    pub time: i64,
    pub subject: String,
    pub body: String,
    pub files: Vec<CommitFile>,
    pub diff: String,
}

fn collect_refs(dir: &Path) -> Vec<(GraphRef, String)> {
    let Ok(raw) = run(dir, "git", &["for-each-ref", "--format=%(refname:short)\t%(refname)\t%(symref)\t%(HEAD)"]) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        let mut cols = line.split('\t');
        let Some(short) = cols.next() else { continue };
        let Some(full) = cols.next() else { continue };
        let sym = cols.next().unwrap_or("");
        let head = cols.next().unwrap_or("");
        if !sym.is_empty() {
            continue;
        }
        let is_head = head.trim() == "*";
        let kind = if is_head {
            RefKind::Head
        } else if full.starts_with("refs/heads/") {
            RefKind::Branch
        } else if full.starts_with("refs/remotes/") {
            RefKind::Remote
        } else if full.starts_with("refs/tags/") {
            RefKind::Tag
        } else {
            continue;
        };
        out.push((
            GraphRef { kind, name: short.to_string(), is_head },
            full.to_string(),
        ));
    }
    out.sort_by(|a, b| {
        let rank = |k: RefKind| match k {
            RefKind::Head => 0u8,
            RefKind::Branch => 1,
            RefKind::Remote => 2,
            RefKind::Tag => 3,
        };
        rank(a.0.kind).cmp(&rank(b.0.kind)).then_with(|| a.0.name.cmp(&b.0.name))
    });
    out
}

fn parse_refs(raw: &str, kinds: &std::collections::HashMap<String, RefKind>) -> Vec<GraphRef> {
    let mut out = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(name) = part.strip_prefix("HEAD -> ") {
            out.push(GraphRef { kind: RefKind::Head, name: name.trim().to_string(), is_head: true });
        } else if part == "HEAD" {
            out.push(GraphRef { kind: RefKind::Head, name: "HEAD".to_string(), is_head: true });
        } else if let Some(name) = part.strip_prefix("tag: ") {
            out.push(GraphRef { kind: RefKind::Tag, name: name.trim().to_string(), is_head: false });
        } else {
            let kind = kinds.get(part).copied().unwrap_or_else(|| {
                if part.starts_with("origin/") || part.starts_with("upstream/") {
                    RefKind::Remote
                } else {
                    RefKind::Branch
                }
            });
            out.push(GraphRef { kind, name: part.to_string(), is_head: false });
        }
    }
    out
}

fn count_uncommitted(dir: &Path) -> usize {
    let Ok(out) = Command::new("git")
        .args(["status", "--porcelain=v1", "-z"])
        .current_dir(dir)
        .output()
    else {
        return 0;
    };
    if !out.status.success() {
        return 0;
    }
    let bytes = &out.stdout;
    let mut count = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(end) = bytes[i..].iter().position(|&b| b == 0) else { break };
        let rec = &bytes[i..i + end];
        i += end + 1;
        if rec.len() >= 2 {
            count += 1;
            if matches!(rec[0], b'R' | b'C') || matches!(rec[1], b'R' | b'C') {
                if let Some(next_end) = bytes[i..].iter().position(|&b| b == 0) {
                    i += next_end + 1;
                }
            }
        }
    }
    count
}

#[cfg(test)]
pub fn graph_log(dir: &Path, all_branches: bool, limit: usize) -> Result<(PathBuf, Vec<GraphCommit>), String> {
    let hidden = std::collections::BTreeSet::new();
    let (root, commits, _) = graph_log_filtered(dir, all_branches, &hidden, limit)?;
    Ok((root, commits))
}

fn ref_kinds(dir: &Path) -> std::collections::HashMap<String, RefKind> {
    collect_refs(dir).into_iter().map(|(r, _)| (r.name, r.kind)).collect()
}

pub fn graph_log_filtered(
    dir: &Path,
    all_branches: bool,
    hidden: &std::collections::BTreeSet<String>,
    limit: usize,
) -> Result<(PathBuf, Vec<GraphCommit>, Vec<GraphRef>), String> {
    let root = repo_root(dir)?;
    let all_refs = collect_refs(&root);
    let kinds: std::collections::HashMap<String, RefKind> = all_refs.iter().map(|(r, _)| (r.name.clone(), r.kind)).collect();
    let available_refs: Vec<GraphRef> = all_refs.iter().map(|(r, _)| r.clone()).collect();
    let uncommitted = count_uncommitted(&root);
    let head_hash = run(&root, "git", &["rev-parse", "--verify", "-q", "HEAD"]).ok().filter(|s| !s.is_empty());
    let mut commits = Vec::new();
    if uncommitted > 0 {
        commits.push(GraphCommit {
            hash: String::new(),
            short: "working".to_string(),
            parents: head_hash.clone().into_iter().collect(),
            refs: Vec::new(),
            author: "Working Tree".to_string(),
            email: String::new(),
            time: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64),
            subject: format!("Uncommitted changes ({uncommitted})"),
            uncommitted,
        });
    }
    let lim = limit.max(1).to_string();
    let mut included: Vec<String> = Vec::new();
    if all_branches && !hidden.is_empty() {
        for (r, full) in &all_refs {
            if !hidden.contains(&r.name) {
                included.push(full.clone());
            }
        }
        if head_hash.is_some()
            && run(&root, "git", &["symbolic-ref", "-q", "HEAD"]).is_err()
            && !hidden.contains("HEAD")
        {
            included.push("HEAD".to_string());
        }
        if included.is_empty() {
            return Ok((root, commits, available_refs));
        }
    }
    let mut args = vec!["log"];
    if all_branches && hidden.is_empty() {
        args.push("--all");
    }
    args.extend(["--topo-order", "--date-order", "-n", &lim, "--format=%x1e%H%x1f%P%x1f%D%x1f%an%x1f%ae%x1f%at%x1f%s"]);
    for rev in &included {
        args.push(rev.as_str());
    }
    let raw = match run(&root, "git", &args) {
        Ok(s) => s,
        Err(e) if e.contains("does not have any commits yet") || e.contains("your current branch") => String::new(),
        Err(e) => return Err(e),
    };
    for rec in raw.split('\x1e').filter(|s| !s.trim().is_empty()) {
        let fields: Vec<&str> = rec.trim_matches('\n').split('\x1f').collect();
        if fields.len() < 7 {
            continue;
        }
        let hash = fields[0].trim().to_string();
        let short = hash.chars().take(7).collect();
        let parents = fields[1].split_whitespace().map(str::to_string).collect();
        let refs = parse_refs(fields[2], &kinds);
        let author = fields[3].to_string();
        let email = fields[4].to_string();
        let time = fields[5].trim().parse::<i64>().unwrap_or(0);
        let subject = fields[6].to_string();
        commits.push(GraphCommit {
            hash,
            short,
            parents,
            refs,
            author,
            email,
            time,
            subject,
            uncommitted: 0,
        });
    }
    Ok((root, commits, available_refs))
}

pub fn list_remotes_for_branch(dir: &Path, branch: &str) -> (Vec<String>, usize) {
    let Ok(root) = repo_root(dir) else {
        return (Vec::new(), 0);
    };
    let remotes: Vec<String> = run(&root, "git", &["remote"])
        .map(|s| s.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect())
        .unwrap_or_default();
    if remotes.is_empty() {
        return (remotes, 0);
    }
    let cfg_key = format!("branch.{branch}.remote");
    let upstream = run(&root, "git", &["config", "--get", &cfg_key]).ok();
    let idx = upstream
        .as_deref()
        .and_then(|u| remotes.iter().position(|r| r == u))
        .or_else(|| remotes.iter().position(|r| r == "origin"))
        .unwrap_or(0);
    (remotes, idx)
}

pub fn rename_branch(dir: &Path, old: &str, new: &str) -> Result<String, String> {
    let root = repo_root(dir)?;
    let old = old.trim();
    let new = new.trim();
    if old.is_empty() || new.is_empty() {
        return Err("branch name cannot be empty".into());
    }
    if old == new {
        return Err("branch name unchanged".into());
    }
    if old.contains('\0') || new.contains('\0') {
        return Err("invalid branch name".into());
    }
    if run(&root, "git", &["check-ref-format", "--branch", new]).is_err() {
        return Err(format!("invalid branch name: {new}"));
    }
    run(&root, "git", &["branch", "-m", "--", old, new])?;
    Ok(format!("renamed {old} → {new}"))
}

pub fn push_branch(dir: &Path, remote: &str, branch: &str, force_with_lease: bool) -> Result<String, String> {
    let root = repo_root(dir)?;
    let remote = remote.trim();
    let branch = branch.trim();
    if remote.is_empty() || branch.is_empty() || remote.starts_with('-') || branch.contains('\0') || remote.contains('\0') {
        return Err("invalid remote or branch name".into());
    }
    let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
    let mut args = vec!["push", "-u"];
    if force_with_lease {
        args.push("--force-with-lease");
    }
    args.extend(["--", remote, refspec.as_str()]);
    run(&root, "git", &args)?;
    Ok(format!("pushed {branch} → {remote}"))
}

pub fn default_archive_path(repo: &Path, git_ref: &str, ext: &str) -> PathBuf {
    let repo_name = repo
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("repo");
    let safe_ref: String = git_ref
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | ' ' | '\t' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .collect();
    let safe_ref = safe_ref.trim_matches('-');
    let safe_ref = if safe_ref.is_empty() { "archive" } else { safe_ref };
    let base = repo.parent().unwrap_or(repo);
    let ext = ext.trim_start_matches('.');
    let candidate = base.join(format!("{repo_name}-{safe_ref}.{ext}"));
    if !candidate.exists() {
        return candidate;
    }
    for n in 2..1000 {
        let numbered = base.join(format!("{repo_name}-{safe_ref}-{n}.{ext}"));
        if !numbered.exists() {
            return numbered;
        }
    }
    candidate
}

pub fn create_archive(dir: &Path, gref: &GraphRef, out_path: &Path) -> Result<String, String> {
    let root = repo_root(dir)?;
    if gref.name.is_empty() || gref.name.contains('\0') || gref.name.starts_with('-') {
        return Err("invalid git ref".into());
    }
    let full_ref = match gref.kind {
        RefKind::Head if gref.name == "HEAD" => "HEAD".to_string(),
        RefKind::Head | RefKind::Branch => format!("refs/heads/{}", gref.name),
        RefKind::Remote => format!("refs/remotes/{}", gref.name),
        RefKind::Tag => format!("refs/tags/{}", gref.name),
    };
    let resolved = if out_path.is_absolute() {
        out_path.to_path_buf()
    } else {
        root.join(out_path)
    };
    if let Some(parent) = resolved.parent() && !parent.as_os_str().is_empty() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create archive folder: {e}"))?;
    }
    let name_lower = resolved
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let format = if name_lower.ends_with(".tar.gz") || name_lower.ends_with(".tgz") {
        "tar.gz"
    } else if name_lower.ends_with(".tar") {
        "tar"
    } else {
        "zip"
    };
    let repo_name = root.file_name().and_then(|s| s.to_str()).unwrap_or("repo");
    let safe_ref: String = gref
        .name
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | ' ') { '-' } else { c })
        .collect();
    let prefix = format!("{repo_name}-{}/", safe_ref.trim_matches('-'));
    let out_str = resolved.to_str().ok_or_else(|| "archive path is not valid utf-8".to_string())?;
    let format_arg = format!("--format={format}");
    let prefix_arg = format!("--prefix={prefix}");
    let output_arg = format!("--output={out_str}");
    run(&root, "git", &["archive", &format_arg, &prefix_arg, &output_arg, &full_ref])?;
    Ok(format!("created {}", resolved.display()))
}

fn pick_branch_slot(active: &[Option<(String, usize)>], col: usize) -> usize {
    let mut best = (usize::MAX, usize::MAX, 1usize, active.len());
    for s in 0..=active.len() {
        if s < active.len() && active[s].is_some() {
            continue;
        }
        let lo = col.min(s) + 1;
        let hi = col.max(s);
        let crossings = if lo < hi {
            active[lo..hi].iter().filter(|x| x.is_some()).count()
        } else {
            0
        };
        let key = (crossings, col.abs_diff(s), usize::from(s == active.len()), s);
        if key < best {
            best = key;
        }
    }
    best.3
}

pub fn build_graph_rows(commits: &[GraphCommit]) -> Vec<GraphRow> {
    let mut active: Vec<Option<(String, usize)>> = Vec::new();
    let mut next_color = 0usize;
    let alloc = |nc: &mut usize| -> usize {
        let c = *nc;
        *nc = nc.wrapping_add(1);
        c
    };
    let mut rows = Vec::with_capacity(commits.len());
    for c in commits {
        let key = if c.uncommitted > 0 { "__UNCOMMITTED__" } else { c.hash.as_str() };
        let matching: Vec<usize> = active
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| slot.as_ref().is_some_and(|(h, _)| h == key).then_some(idx))
            .collect();
        let col = if let Some(&first) = matching.first() {
            first
        } else {
            let color = alloc(&mut next_color);
            let slot = active.iter().position(Option::is_none).unwrap_or_else(|| {
                active.push(None);
                active.len() - 1
            });
            active[slot] = Some((key.to_string(), color));
            slot
        };
        let color = active[col].as_ref().map_or(0, |x| x.1);
        let pre: Vec<Option<usize>> = active.iter().map(|s| s.as_ref().map(|x| x.1)).collect();
        let mut node = Vec::with_capacity(pre.len().saturating_mul(2));
        let glyph = if c.uncommitted > 0 {
            '○'
        } else if c.refs.iter().any(|r| r.is_head) {
            '◉'
        } else if c.parents.len() > 1 {
            '◆'
        } else {
            '●'
        };
        let max_match = matching.iter().copied().max().unwrap_or(col);
        let min_match = matching.iter().copied().min().unwrap_or(col);
        for l in 0..pre.len() {
            if l == col {
                node.push(GraphSpan { ch: glyph, color });
            } else if matching.contains(&l) {
                node.push(GraphSpan { ch: if l > col { '╯' } else { '╰' }, color });
            } else if let Some(lc) = pre[l] {
                let ch = if l > min_match && l < max_match { '┼' } else { '│' };
                node.push(GraphSpan { ch, color: lc });
            } else if l > min_match && l < max_match {
                node.push(GraphSpan { ch: '─', color });
            } else {
                node.push(GraphSpan { ch: ' ', color: 0 });
            }
            if l + 1 < pre.len() {
                if l >= min_match && l < max_match {
                    node.push(GraphSpan { ch: '─', color });
                } else {
                    node.push(GraphSpan { ch: ' ', color: 0 });
                }
            }
        }
        active[col] = None;
        for &m in &matching {
            active[m] = None;
        }
        let mut edges: Vec<(usize, usize, usize)> = Vec::new();
        for (pi, p) in c.parents.iter().enumerate() {
            if let Some(existing) = active.iter().position(|s| s.as_ref().is_some_and(|(h, _)| h == p)) {
                let ec = active[existing].as_ref().unwrap().1;
                let edge_color = if pi == 0 || existing < col { color } else { ec };
                edges.push((col, existing, edge_color));
            } else if pi == 0 {
                active[col] = Some((p.clone(), color));
                edges.push((col, col, color));
            } else {
                let mc = alloc(&mut next_color);
                let slot = pick_branch_slot(&active, col);
                if slot == active.len() {
                    active.push(None);
                }
                active[slot] = Some((p.clone(), mc));
                edges.push((col, slot, mc));
            }
        }
        while active.last().is_some_and(Option::is_none) {
            active.pop();
        }
        let has_connector = !edges.is_empty();
        let connector = if has_connector {
            let post_len = pre.len().max(active.len());
            let mut row = Vec::with_capacity(post_len.saturating_mul(2));
            for l in 0..post_len {
                let has_up = (l == col) || (pre.get(l).is_some_and(Option::is_some) && !matching.contains(&l));
                let has_down = active.get(l).is_some_and(Option::is_some);
                let go_left = edges.iter().any(|&(f, t, _)| (f < l && t >= l) || (t < l && f >= l));
                let go_right = edges.iter().any(|&(f, t, _)| (f <= l && t > l) || (t <= l && f > l));
                let lane_color = active
                    .get(l)
                    .and_then(|s| s.as_ref().map(|x| x.1))
                    .or_else(|| pre.get(l).and_then(|s| *s))
                    .or_else(|| edges.iter().find(|&&(f, t, _)| f.min(t) <= l && f.max(t) >= l).map(|x| x.2))
                    .unwrap_or(color);
                let ch = match (has_up, has_down, go_left, go_right) {
                    (true, true, false, false) => '│',
                    (false, true, false, true) => '╭',
                    (false, true, true, false) => '╮',
                    (true, false, false, true) => '╰',
                    (true, false, true, false) => '╯',
                    (true, true, false, true) => '├',
                    (true, true, true, false) => '┤',
                    (true, true, true, true) => '┼',
                    (false, false, true, true) => '─',
                    (true, false, true, true) => '┴',
                    (false, true, true, true) => '┬',
                    _ => ' ',
                };
                row.push(GraphSpan { ch, color: lane_color });
                if l + 1 < post_len {
                    if let Some(&(_, _, ec)) = edges.iter().find(|&&(f, t, _)| f.min(t) <= l && f.max(t) > l) {
                        row.push(GraphSpan { ch: '─', color: ec });
                    } else {
                        row.push(GraphSpan { ch: ' ', color: 0 });
                    }
                }
            }
            Some(row)
        } else {
            None
        };
        rows.push(GraphRow {
            color,
            node,
            connector,
        });
    }
    rows
}

fn parse_diff_header_paths(rest: &str) -> (Option<String>, String) {
    if let Some(q) = rest.strip_prefix('"') {
        let mut esc = false;
        for (idx, ch) in q.char_indices() {
            if esc {
                esc = false;
                continue;
            }
            if ch == '\\' {
                esc = true;
                continue;
            }
            if ch == '"' {
                let a_tok = &rest[..idx + 2];
                let after = rest[idx + 2..].trim_start();
                let old_raw = unquote_git_path(a_tok);
                let old_path = old_raw.strip_prefix("a/").unwrap_or(&old_raw).to_string();
                let new_raw = unquote_git_path(after);
                let new_path = new_raw.strip_prefix("b/").unwrap_or(&new_raw).to_string();
                return (Some(old_path), new_path);
            }
        }
    }
    if let Some((left, right)) = rest.rsplit_once(" b/") {
        let a_raw = unquote_git_path(left);
        let a_path = a_raw.strip_prefix("a/").unwrap_or(&a_raw).to_string();
        let b_raw = unquote_git_path(right);
        return (Some(a_path), b_raw);
    }
    let clean = unquote_git_path(rest);
    (None, clean)
}

fn parse_commit_files(diff: &str) -> Vec<CommitFile> {
    let mut files = Vec::new();
    let mut cur: Option<CommitFile> = None;
    let mut in_hunk = false;
    for (idx, line) in diff.lines().enumerate() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(f) = cur.take() {
                files.push(f);
            }
            let (old_p, new_p) = parse_diff_header_paths(rest);
            let old_path = old_p.filter(|p| p != &new_p);
            cur = Some(CommitFile {
                status: 'M',
                path: new_p,
                old_path,
                adds: 0,
                dels: 0,
                diff_line: idx,
            });
            in_hunk = false;
            continue;
        }
        let Some(f) = cur.as_mut() else { continue };
        if !in_hunk {
            if line.starts_with("new file mode ") || line == "--- /dev/null" {
                f.status = 'A';
            } else if line.starts_with("deleted file mode ") || line == "+++ /dev/null" {
                f.status = 'D';
            } else if let Some(from) = line.strip_prefix("rename from ") {
                f.status = 'R';
                f.old_path = Some(unquote_git_path(from.trim()));
            } else if let Some(to) = line.strip_prefix("rename to ") {
                f.status = 'R';
                f.path = unquote_git_path(to.trim());
            } else if line.starts_with("@@ ") {
                in_hunk = true;
            }
        } else if line.starts_with("@@ ") {
            in_hunk = true;
        } else if line.starts_with('+') && !line.starts_with("+++") {
            f.adds += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            f.dels += 1;
        }
    }
    if let Some(f) = cur.take() {
        files.push(f);
    }
    files
}

pub fn commit_detail(dir: &Path, hash: &str) -> Result<CommitDetail, String> {
    let root = repo_root(dir)?;
    if hash.is_empty() {
        let diff = diff_from(&root, None);
        let files = parse_commit_files(&diff);
        let n = files.len();
        return Ok(CommitDetail {
            hash: String::new(),
            parents: Vec::new(),
            refs: Vec::new(),
            author: "Working Tree".to_string(),
            email: String::new(),
            time: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64),
            subject: format!("Uncommitted changes ({n})"),
            body: String::new(),
            files,
            diff,
        });
    }
    if hash.len() > 40 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid commit hash".into());
    }
    let kinds = ref_kinds(&root);
    let raw = run(
        &root,
        "git",
        &[
            "show",
            "--no-color",
            "--no-ext-diff",
            "-M",
            "-m",
            "--first-parent",
            "-p",
            "--format=%H%x1f%P%x1f%D%x1f%an%x1f%ae%x1f%at%x1f%s%x1f%b%x1e",
            hash,
            "--",
        ],
    )?;
    let (meta_part, diff_part) = raw.split_once('\x1e').ok_or_else(|| "unexpected git show output".to_string())?;
    let fields: Vec<&str> = meta_part.split('\x1f').collect();
    if fields.len() < 8 {
        return Err("unexpected commit metadata".into());
    }
    let diff = format_diff_output(Ok(diff_part.trim_start_matches('\n').to_string()), "");
    let files = parse_commit_files(&diff);
    Ok(CommitDetail {
        hash: fields[0].trim().to_string(),
        parents: fields[1].split_whitespace().map(str::to_string).collect(),
        refs: parse_refs(fields[2], &kinds),
        author: fields[3].to_string(),
        email: fields[4].to_string(),
        time: fields[5].trim().parse::<i64>().unwrap_or(0),
        subject: fields[6].to_string(),
        body: fields[7].trim().to_string(),
        files,
        diff,
    })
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

    #[test]
    fn merge_worktree_refuses_dirty_main_checkout() {
        let (dir, repo) = init_wt_repo();
        let wt = dir.path().join("wt-merge-dirty-main");
        run(&repo, "git", &["worktree", "add", "-b", "kiln/t1", wt.to_str().unwrap(), "HEAD"]).unwrap();

        std::fs::write(wt.join("feature.txt"), "feature work\n").unwrap();
        run(&wt, "git", &["add", "feature.txt"]).unwrap();
        run(&wt, "git", &["commit", "-q", "-m", "add feature"]).unwrap();

        // Untracked change in main checkout blocks merge.
        std::fs::write(repo.join("untracked.txt"), "local wip\n").unwrap();
        let err = merge_worktree(&repo, "kiln/t1").unwrap_err();
        assert!(err.contains("uncommitted changes"), "{err}");
        assert!(!repo.join("feature.txt").exists());
        assert_eq!(std::fs::read_to_string(repo.join("untracked.txt")).unwrap(), "local wip\n");

        // Modified tracked file in main checkout also blocks merge.
        std::fs::remove_file(repo.join("untracked.txt")).unwrap();
        std::fs::write(repo.join("README.md"), "uncommitted main edit\n").unwrap();
        let err2 = merge_worktree(&repo, "kiln/t1").unwrap_err();
        assert!(err2.contains("uncommitted changes"), "{err2}");
        assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap(), "uncommitted main edit\n");
    }

    #[test]
    fn remove_worktree_preserves_unmerged_ahead_branch() {
        let (dir, repo) = init_wt_repo();
        let wt = dir.path().join("wt-ahead");
        run(&repo, "git", &["worktree", "add", "-b", "kiln/ahead", wt.to_str().unwrap(), "HEAD"]).unwrap();

        std::fs::write(wt.join("ahead.txt"), "committed work\n").unwrap();
        run(&wt, "git", &["add", "ahead.txt"]).unwrap();
        run(&wt, "git", &["commit", "-q", "-m", "unmerged commit"]).unwrap();
        std::fs::write(wt.join("dirty.txt"), "wip\n").unwrap();

        // Removing dirty worktree with delete_branch=false keeps the unmerged branch intact.
        let msg = remove_worktree(&repo, &wt, Some("kiln/ahead"), true, false).unwrap();
        assert!(msg.contains("kept branch kiln/ahead"), "{msg}");
        assert!(!wt.exists());
        assert!(run(&repo, "git", &["rev-parse", "--verify", "--quiet", "refs/heads/kiln/ahead"]).is_ok());

        // Even if delete_branch=true is passed on an unmerged branch, git branch -d protects commits.
        let wt2 = dir.path().join("wt-ahead-2");
        run(&repo, "git", &["worktree", "add", "-b", "kiln/ahead2", wt2.to_str().unwrap(), "HEAD"]).unwrap();
        std::fs::write(wt2.join("ahead2.txt"), "more work\n").unwrap();
        run(&wt2, "git", &["add", "ahead2.txt"]).unwrap();
        run(&wt2, "git", &["commit", "-q", "-m", "unmerged commit 2"]).unwrap();

        let msg2 = remove_worktree(&repo, &wt2, Some("kiln/ahead2"), true, true).unwrap();
        assert!(msg2.contains("kept unmerged branch kiln/ahead2"), "{msg2}");
        assert!(!wt2.exists());
        assert!(run(&repo, "git", &["rev-parse", "--verify", "--quiet", "refs/heads/kiln/ahead2"]).is_ok());
    }

    #[test]
    fn safe_repo_path_rejects_case_insensitive_git_and_canonical_escapes() {
        let dir = init_repo();
        let p = dir.path();
        assert!(safe_repo_path(p, ".git/HEAD").is_err());
        assert!(safe_repo_path(p, ".GIT/HEAD").is_err());
        assert!(safe_repo_path(p, "sub/.GiT/config").is_err());
        assert!(safe_repo_path(p, "../outside.txt").is_err());
        assert!(safe_repo_path(p, "/etc/passwd").is_err());
        assert!(safe_repo_path(p, "").is_err());

        // Symlinked directory or file pointing outside the repo (or into .git / dangling) is rejected.
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let secret = outside.path().join("secret.txt");
            std::fs::write(&secret, "secret").unwrap();
            std::os::unix::fs::symlink(outside.path(), p.join("escape_link")).unwrap();
            std::os::unix::fs::symlink(&secret, p.join("escape_file_link")).unwrap();
            std::os::unix::fs::symlink(outside.path().join("missing.txt"), p.join("dangling_link")).unwrap();
            std::os::unix::fs::symlink(p.join(".git/HEAD"), p.join("git_link")).unwrap();
            assert!(safe_repo_path(p, "escape_link/secret.txt").is_err());
            assert!(safe_repo_path(p, "escape_link/nested/secret.txt").is_err());
            assert!(safe_repo_path(p, "escape_file_link").is_err());
            assert!(safe_repo_path(p, "dangling_link").is_err());
            assert!(safe_repo_path(p, "git_link").is_err());
        }

        // Valid paths succeed and resolve under canonicalized root.
        let ok = safe_repo_path(p, "dir/file.txt").unwrap();
        assert!(ok.starts_with(canon(p)));
    }

    #[test]
    fn discard_turn_file_preserves_pre_turn_edits_and_handles_renames() {
        let dir = init_repo();
        let p = dir.path();
        let initial: Vec<String> = (1..=12).map(|i| format!("line {i}")).collect();
        std::fs::write(p.join("shared.txt"), format!("{}\n", initial.join("\n"))).unwrap();
        std::fs::write(p.join("keep_rename.txt"), "old content\n").unwrap();
        run(p, "git", &["add", "shared.txt", "keep_rename.txt"]).unwrap();
        run(p, "git", &["-c", "user.email=k@k", "-c", "user.name=k", "commit", "-q", "-m", "base"]).unwrap();

        // Pre-turn uncommitted edit (line 2) AND pre-turn staged file.
        let mut pre_turn = initial.clone();
        pre_turn[1] = "line 2 pre-turn".into();
        std::fs::write(p.join("shared.txt"), format!("{}\n", pre_turn.join("\n"))).unwrap();
        std::fs::write(p.join("staged_pre.txt"), "staged pre\n").unwrap();
        run(p, "git", &["add", "staged_pre.txt"]).unwrap();

        let base = snapshot(p).unwrap();

        // Agent edits line 11 in shared.txt, creates agent_new.txt, and renames keep_rename.txt -> moved.txt.
        let mut after_turn = pre_turn.clone();
        after_turn[10] = "line 11 agent".into();
        std::fs::write(p.join("shared.txt"), format!("{}\n", after_turn.join("\n"))).unwrap();
        std::fs::write(p.join("agent_new.txt"), "brand new\n").unwrap();
        std::fs::rename(p.join("keep_rename.txt"), p.join("moved.txt")).unwrap();

        let turn_diff = diff_from(p, Some(&base));
        assert!(turn_diff.contains("line 11 agent"), "{turn_diff}");
        assert!(!turn_diff.contains("staged_pre.txt"), "{turn_diff}");

        // Discard turn changes on shared.txt: pre-turn line 2 edit MUST be preserved!
        discard_turn_file(p, Some(&base), "", "shared.txt", None).unwrap();
        let shared = std::fs::read_to_string(p.join("shared.txt")).unwrap();
        assert!(shared.contains("line 2 pre-turn"), "{shared}");
        assert!(shared.contains("line 11\n"), "{shared}");
        assert!(!shared.contains("line 11 agent"), "{shared}");
        assert_eq!(run(p, "git", &["diff", "--cached", "--name-only"]).unwrap(), "staged_pre.txt");

        // Discard turn-created file deletes it.
        discard_turn_file(p, Some(&base), "", "agent_new.txt", None).unwrap();
        assert!(!p.join("agent_new.txt").exists());

        // Discard turn rename restores keep_rename.txt and removes moved.txt.
        discard_turn_file(p, Some(&base), "", "moved.txt", Some("keep_rename.txt")).unwrap();
        assert!(p.join("keep_rename.txt").exists());
        assert!(!p.join("moved.txt").exists());

        // Conflicting extracted patch (when working tree was edited afterward) refuses cleanly.
        let stale_patch = file_hunk_patch(
            "shared.txt",
            "@@ -10,3 +10,3 @@\n line 10\n-line 11\n+line 11 agent\n line 12",
        );
        assert!(discard_turn_file(p, None, &stale_patch, "shared.txt", None).is_err());
        assert!(std::fs::read_to_string(p.join("shared.txt")).unwrap().contains("line 2 pre-turn"));
    }

    #[test]
    fn discard_uncommitted_file_handles_staged_files_and_renames() {
        let dir = init_repo();
        let p = dir.path();
        std::fs::write(p.join("mod.txt"), "v1\n").unwrap();
        std::fs::write(p.join("del.txt"), "keep\n").unwrap();
        std::fs::write(p.join("old.txt"), "rename me\n").unwrap();
        run(p, "git", &["add", "mod.txt", "del.txt", "old.txt"]).unwrap();
        run(p, "git", &["-c", "user.email=k@k", "-c", "user.name=k", "commit", "-q", "-m", "c1"]).unwrap();

        // 1. Staged modification (should revert to HEAD v1, NOT silently restore staged v2).
        std::fs::write(p.join("mod.txt"), "v2-staged\n").unwrap();
        run(p, "git", &["add", "mod.txt"]).unwrap();
        std::fs::write(p.join("mod.txt"), "v3-worktree\n").unwrap();
        discard_file(p, "mod.txt").unwrap();
        assert_eq!(std::fs::read_to_string(p.join("mod.txt")).unwrap(), "v1\n");
        assert_eq!(run(p, "git", &["diff", "--cached", "--name-only"]).unwrap(), "");

        // 2. Staged new file (should unstage AND delete from disk).
        std::fs::write(p.join("staged_new.txt"), "new\n").unwrap();
        run(p, "git", &["add", "staged_new.txt"]).unwrap();
        discard_file(p, "staged_new.txt").unwrap();
        assert!(!p.join("staged_new.txt").exists());
        assert_eq!(run(p, "git", &["diff", "--cached", "--name-only"]).unwrap(), "");

        // 3. Staged deletion (`git rm`) restores file from HEAD.
        run(p, "git", &["rm", "-q", "del.txt"]).unwrap();
        discard_file(p, "del.txt").unwrap();
        assert_eq!(std::fs::read_to_string(p.join("del.txt")).unwrap(), "keep\n");

        // 4. Staged rename (`git mv`) restores old.txt and removes new.txt.
        run(p, "git", &["mv", "old.txt", "new.txt"]).unwrap();
        discard_file(p, "new.txt").unwrap();
        assert_eq!(std::fs::read_to_string(p.join("old.txt")).unwrap(), "rename me\n");
        assert!(!p.join("new.txt").exists());
        assert_eq!(run(p, "git", &["status", "--porcelain"]).unwrap(), "");
    }

    #[test]
    fn partially_staged_file_diff_unstaged_and_hunk_staging() {
        let dir = init_repo();
        let p = dir.path();
        let initial: Vec<String> = (1..=20).map(|i| format!("line {i}")).collect();
        std::fs::write(p.join("multi.txt"), format!("{}\n", initial.join("\n"))).unwrap();
        run(p, "git", &["add", "multi.txt"]).unwrap();
        run(p, "git", &["-c", "user.email=k@k", "-c", "user.name=k", "commit", "-q", "-m", "multi"]).unwrap();

        let mut modified = initial.clone();
        modified[1] = "line 2 staged".into();
        modified[18] = "line 19 unstaged".into();
        std::fs::write(p.join("multi.txt"), format!("{}\n", modified.join("\n"))).unwrap();

        let split_hunks = |diff: &str| -> Vec<String> {
            let lines: Vec<&str> = diff.lines().collect();
            let starts: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| l.starts_with("@@")).map(|(i, _)| i).collect();
            starts.iter().enumerate().map(|(idx, &s)| {
                let e = starts.get(idx + 1).copied().unwrap_or(lines.len());
                lines[s..e].join("\n")
            }).collect()
        };

        // Stage hunk 1 from unstaged diff.
        let unstaged1 = diff_unstaged(p);
        let hunks1 = split_hunks(&unstaged1);
        assert_eq!(hunks1.len(), 2, "{unstaged1}");
        let patch1 = file_hunk_patch("multi.txt", &hunks1[0]);
        stage_hunk(p, &patch1).unwrap();

        // Double-staging hunk 1 refuses cleanly.
        let err = stage_hunk(p, &patch1).unwrap_err();
        assert!(err.contains("already staged"), "{err}");

        // Now diff_unstaged shows ONLY hunk 2, and diff_staged shows ONLY hunk 1!
        let unstaged2 = diff_unstaged(p);
        assert!(!unstaged2.contains("line 2 staged"), "{unstaged2}");
        assert!(unstaged2.contains("line 19 unstaged"), "{unstaged2}");

        let staged = diff_staged(p);
        assert!(staged.contains("line 2 staged"), "{staged}");
        assert!(!staged.contains("line 19 unstaged"), "{staged}");

        // Now edit line 2 again in working tree (v2 -> v3) so HEAD->worktree overlaps staged line 2.
        modified[1] = "line 2 worktree-v3".into();
        std::fs::write(p.join("multi.txt"), format!("{}\n", modified.join("\n"))).unwrap();

        // Unstaged diff shows v2 -> v3 and stages cleanly!
        let unstaged3 = diff_unstaged(p);
        let hunks3 = split_hunks(&unstaged3);
        assert_eq!(hunks3.len(), 2, "{unstaged3}");
        let patch_v2_v3 = file_hunk_patch("multi.txt", &hunks3[0]);
        stage_hunk(p, &patch_v2_v3).unwrap();

        // Unstaging a hunk from diff_staged works too.
        let staged_now = diff_staged(p);
        let staged_hunks = split_hunks(&staged_now);
        assert_eq!(staged_hunks.len(), 1, "{staged_now}");
        unstage_hunk(p, &file_hunk_patch("multi.txt", &staged_hunks[0])).unwrap();
        assert_eq!(run(p, "git", &["diff", "--cached", "--name-only"]).unwrap(), "");
    }

    #[test]
    fn graph_log_builds_branch_merge_lanes_uncommitted_node_and_commit_detail() {
        let dir = init_repo();
        let p = dir.path();
        let g = |a: &[&str]| run(p, "git", a).unwrap();
        g(&["config", "user.email", "dev@kiln.local"]);
        g(&["config", "user.name", "Kiln Dev"]);
        std::fs::write(p.join("a.rs"), "fn main() {}\n").unwrap();
        g(&["add", "a.rs"]);
        g(&["commit", "-q", "-m", "add main"]);

        g(&["checkout", "-q", "-b", "feat/ui"]);
        std::fs::write(p.join("b.rs"), "pub fn ui() {}\n").unwrap();
        g(&["add", "b.rs"]);
        g(&["commit", "-q", "-m", "add ui\n\ndetailed body"]);

        let head_branch = branch(p).unwrap();
        g(&["checkout", "-q", "-"]);
        std::fs::write(p.join("c.rs"), "pub fn core() {}\n").unwrap();
        g(&["add", "c.rs"]);
        g(&["commit", "-q", "-m", "add core"]);

        g(&["merge", "-q", "--no-ff", &head_branch, "-m", "merge feat/ui"]);
        std::fs::write(p.join("dirty.txt"), "wip\n").unwrap();

        let (root, commits) = graph_log(p, true, 50).unwrap();
        assert_eq!(root, p.canonicalize().unwrap());
        assert_eq!(commits[0].uncommitted, 1);
        assert!(commits.iter().any(|c| c.subject == "merge feat/ui" && c.parents.len() == 2));
        assert!(commits.iter().any(|c| c.refs.iter().any(|r| r.name == "feat/ui" && r.kind == RefKind::Branch)));

        let rows = build_graph_rows(&commits);
        assert_eq!(rows.len(), commits.len());
        let merge_idx = commits.iter().position(|c| c.subject == "merge feat/ui").unwrap();
        assert!(rows[merge_idx].connector.is_some());

        let feat_hash = commits.iter().find(|c| c.subject == "add ui").unwrap().hash.clone();
        let detail = commit_detail(p, &feat_hash).unwrap();
        assert_eq!(detail.subject, "add ui");
        assert_eq!(detail.body, "detailed body");
        assert_eq!(detail.files.len(), 1);
        assert_eq!(detail.files[0].status, 'A');
        assert_eq!(detail.files[0].path, "b.rs");
        assert_eq!(detail.files[0].adds, 1);

        let wt_detail = commit_detail(p, "").unwrap();
        assert_eq!(wt_detail.files.len(), 1);
        assert_eq!(wt_detail.files[0].path, "dirty.txt");

        assert!(commit_detail(p, "--exec=bad").is_err());
    }

    #[test]
    fn build_graph_rows_keeps_branch_connector_colors_consistent_and_avoids_crossings() {
        let mk = |hash: &str, parents: &[&str]| GraphCommit {
            hash: hash.to_string(),
            short: hash.to_string(),
            parents: parents.iter().map(|s| (*s).to_string()).collect(),
            refs: Vec::new(),
            author: "Dev".to_string(),
            email: String::new(),
            time: 0,
            subject: hash.to_string(),
            uncommitted: 0,
        };

        let commits = vec![
            mk("m1", &["b1", "f1"]),
            mk("f1", &["b1"]),
            mk("b1", &[]),
        ];
        let rows = build_graph_rows(&commits);
        let fork_conn = rows[0].connector.as_deref().unwrap();
        assert_eq!(fork_conn.iter().map(|s| s.ch).collect::<String>(), "├─╮");
        assert_eq!(fork_conn[1].color, fork_conn[2].color);
        assert_ne!(fork_conn[0].color, fork_conn[1].color);

        let join_conn = rows[1].connector.as_deref().unwrap();
        assert_eq!(join_conn.iter().map(|s| s.ch).collect::<String>(), "├─╯");
        assert_eq!(join_conn[1].color, join_conn[2].color);
        assert_ne!(join_conn[0].color, join_conn[1].color);

        let side_merge = vec![
            mk("m_top", &["t1", "s1"]),
            mk("s1", &["s0", "t1"]),
            mk("s0", &["base"]),
            mk("t1", &["base"]),
            mk("base", &[]),
        ];
        let side_rows = build_graph_rows(&side_merge);
        let side_conn = side_rows[1].connector.as_deref().unwrap();
        assert_eq!(side_conn.iter().map(|s| s.ch).collect::<String>(), "├─┤");
        assert_eq!(side_conn[1].color, side_conn[2].color);
        assert_ne!(side_conn[0].color, side_conn[1].color);

        let wide_gap = vec![
            mk("tip0", &["base", "mid"]),
            mk("tip2", &["c1"]),
            mk("mid", &["base"]),
            mk("c1", &["base"]),
            mk("base", &[]),
        ];
        let gap_rows = build_graph_rows(&wide_gap);
        let c1_conn = gap_rows[3].connector.as_deref().unwrap();
        assert_eq!(c1_conn.iter().map(|s| s.ch).collect::<String>(), "├───╯");
        assert_eq!(c1_conn[1].color, c1_conn[4].color);
        assert_eq!(c1_conn[2].color, c1_conn[4].color);
        assert_eq!(c1_conn[3].color, c1_conn[4].color);
        assert_ne!(c1_conn[0].color, c1_conn[2].color);

        let left_to_right_gap = vec![
            mk("r_0", &["a1", "b1"]),
            mk("r_1", &["c1"]),
            mk("b1", &["a1"]),
            mk("a1", &["a2", "c1"]),
            mk("a2", &[]),
            mk("c1", &[]),
        ];
        let ltr_rows = build_graph_rows(&left_to_right_gap);
        let a_conn = ltr_rows[3].connector.as_deref().unwrap();
        assert_eq!(a_conn.iter().map(|s| s.ch).collect::<String>(), "├───┤");
        assert_eq!(a_conn[1].color, a_conn[4].color);
        assert_eq!(a_conn[2].color, a_conn[4].color);
        assert_eq!(a_conn[3].color, a_conn[4].color);
        assert_ne!(a_conn[0].color, a_conn[2].color);

        let isolated_tip = vec![
            mk("r_0", &["base"]),
            mk("orphan", &[]),
            mk("base", &[]),
        ];
        let iso_rows = build_graph_rows(&isolated_tip);
        assert_eq!(iso_rows[2].node.len(), 1);
        assert!(iso_rows[1].connector.is_none());
        assert!(iso_rows[2].connector.is_none());
        let linear_conn = iso_rows[0].connector.as_deref().unwrap();
        assert_eq!(linear_conn.iter().map(|s| s.ch).collect::<String>(), "│");
        assert_eq!(linear_conn[0].color, iso_rows[0].color);

        let avoid_cross = vec![
            mk("root_0", &["a1", "b1"]),
            mk("root_2", &["c1"]),
            mk("a1", &["b1"]),
            mk("c1", &["c_p1", "c_p2"]),
            mk("b1", &[]),
            mk("c_p1", &[]),
            mk("c_p2", &[]),
        ];
        let cross_rows = build_graph_rows(&avoid_cross);
        let c_conn = cross_rows[3].connector.as_deref().unwrap();
        let chars: String = c_conn.iter().map(|s| s.ch).collect();
        assert!(!chars.contains('┼'), "expected crossing-free slot selection, got {chars:?}");
    }

    #[test]
    fn branch_operations_filter_rename_push_and_archive() {
        let bare = tempfile::tempdir().unwrap();
        let bare_status = Command::new("git")
            .args(["init", "--bare", "-q", "-b", "main"])
            .current_dir(bare.path())
            .status()
            .unwrap();
        assert!(bare_status.success());

        let dir = init_repo();
        let p = dir.path();
        let g = |a: &[&str]| run(p, "git", a).unwrap();
        g(&["config", "user.email", "dev@kiln.local"]);
        g(&["config", "user.name", "Kiln Dev"]);
        g(&["remote", "add", "origin", bare.path().to_str().unwrap()]);
        std::fs::write(p.join("a.rs"), "fn main() {}\n").unwrap();
        g(&["add", "a.rs"]);
        g(&["commit", "-q", "-m", "root"]);

        let main_branch = branch(p).unwrap();
        g(&["checkout", "-q", "-b", "feat/demo"]);
        std::fs::write(p.join("b.rs"), "pub fn demo() {}\n").unwrap();
        g(&["add", "b.rs"]);
        g(&["commit", "-q", "-m", "demo commit"]);

        let mut hidden = std::collections::BTreeSet::new();
        hidden.insert("feat/demo".to_string());
        let (_, commits, refs) = graph_log_filtered(p, true, &hidden, 50).unwrap();
        assert!(refs.iter().any(|r| r.name == "feat/demo"));
        assert!(refs.iter().any(|r| r.name == main_branch));
        assert!(!commits.iter().any(|c| c.subject == "demo commit"));
        assert!(commits.iter().any(|c| c.subject == "root"));

        assert!(rename_branch(p, "feat/demo", "bad branch name").is_err());
        let renamed = rename_branch(p, "feat/demo", "feat/renamed").unwrap();
        assert!(renamed.contains("feat/renamed"));
        assert_eq!(branch(p).as_deref(), Some("feat/renamed"));

        let (remotes, idx) = list_remotes_for_branch(p, "feat/renamed");
        assert_eq!(remotes, vec!["origin".to_string()]);
        assert_eq!(idx, 0);
        let pushed = push_branch(p, "origin", "feat/renamed", false).unwrap();
        assert!(pushed.contains("feat/renamed"));
        let remote_heads = run(bare.path(), "git", &["branch", "--list"]).unwrap();
        assert!(remote_heads.contains("feat/renamed"));

        let out_dir = tempfile::tempdir().unwrap();
        let zip_path = out_dir.path().join("demo.zip");
        let gref = GraphRef { kind: RefKind::Head, name: "feat/renamed".to_string(), is_head: true };
        create_archive(p, &gref, &zip_path).unwrap();
        assert!(std::fs::metadata(&zip_path).unwrap().len() > 0);
        let tgz_path = out_dir.path().join("demo.tar.gz");
        create_archive(p, &gref, &tgz_path).unwrap();
        assert!(std::fs::metadata(&tgz_path).unwrap().len() > 0);
    }
}
