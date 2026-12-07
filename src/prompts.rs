//! Custom user and project slash prompts and evolved skills discovered from Markdown files.
//!
//! Discovery locations (later entries override earlier ones on matching command names):
//! - User-global: `$XDG_CONFIG_HOME/kiln/prompts/*.md` (when set), else
//!   `dirs::config_dir()/kiln/prompts/*.md` and `~/.config/kiln/prompts/*.md`.
//! - User skills: `$XDG_CONFIG_HOME/kiln/skills/*/SKILL.md` (when set), else
//!   `dirs::config_dir()/kiln/skills/*/SKILL.md` and `~/.config/kiln/skills/*/SKILL.md`.
//! - Project-local: `<repo_root_or_cwd>/.kiln/commands/*.md` and `.kiln/prompts/*.md`.
//! - Project skills: `<repo_root_or_cwd>/.kiln/skills/*/SKILL.md`.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Where a custom prompt or evolved skill was discovered from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    Project,
    User,
    SkillProject,
    SkillUser,
}

impl Scope {
    /// Human-readable hint shown in the `/` popup.
    pub fn label(self) -> &'static str {
        match self {
            Scope::Project => "prompt · project",
            Scope::User => "prompt · user",
            Scope::SkillProject => "skill · project",
            Scope::SkillUser => "skill · user",
        }
    }

    /// Whether this entry was loaded from an evolved `SKILL.md` playbook.
    #[allow(dead_code)]
    pub fn is_skill(self) -> bool {
        matches!(self, Scope::SkillProject | Scope::SkillUser)
    }
}

/// A parsed Markdown slash prompt and optional YAML-style frontmatter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub name: String,
    pub description: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub body: String,
    pub scope: Scope,
    pub path: PathBuf,
}

impl Prompt {
    /// Whether the prompt template expects explicit `$ARGUMENTS` or `{{args}}` substitution.
    pub fn has_placeholder(&self) -> bool {
        self.body.contains("$ARGUMENTS") || self.body.contains("{{args}}")
    }

    /// Expand the prompt with user-supplied arguments.
    ///
    /// Replaces `$ARGUMENTS` and `{{args}}` when present; otherwise appends `\n\n<args>`
    /// when `args` is non-empty.
    pub fn expand(&self, args: &str) -> String {
        let trimmed_args = args.trim();
        if self.has_placeholder() {
            // One pass over the template so an argument that itself contains
            // `$ARGUMENTS` or `{{args}}` is not expanded again.
            substitute_args(&self.body, trimmed_args)
        } else if trimmed_args.is_empty() {
            self.body.clone()
        } else if self.body.trim().is_empty() {
            trimmed_args.to_string()
        } else {
            format!("{}\n\n{trimmed_args}", self.body.trim_end())
        }
    }
}

/// Sanitize a file stem into a valid lowercase slash command identifier.
///
/// Lowercases ASCII letters, maps whitespace runs to `-`, preserves `_` and `-`,
/// drops other characters, collapses repeated dashes, and trims leading/trailing dashes.
pub fn sanitize_name(stem: &str) -> Option<String> {
    let mut out = String::with_capacity(stem.len());
    let mut prev_dash = false;
    for ch in stem.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '_' {
            out.push(lower);
            prev_dash = false;
        } else if (lower.is_whitespace() || lower == '-') && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() || !out.chars().any(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(out)
}

/// Parse a Markdown prompt file with optional `---` YAML-style frontmatter.
pub fn parse(raw: &str, name: String, scope: Scope, path: PathBuf) -> Prompt {
    let normalized = raw.strip_prefix('\u{feff}').unwrap_or(raw).replace("\r\n", "\n");
    let (fm, body_raw) = split_frontmatter(&normalized);
    let mut description = None;
    let mut agent = None;
    let mut model = None;

    if let Some(fm) = fm {
        for line in fm.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = unquote(v.trim());
            if val.is_empty() {
                continue;
            }
            match key.as_str() {
                "description" | "desc" => description = Some(val),
                "agent" => agent = Some(val),
                "model" => model = Some(val),
                _ => {}
            }
        }
    }

    let body = body_raw.trim_start_matches('\n').trim_end().to_string();
    let description = description.unwrap_or_else(|| fallback_description(&body));

    Prompt {
        name,
        description,
        agent,
        model,
        body,
        scope,
        path,
    }
}

/// Project-local prompt directories for `cwd`, ordered from lowest to highest precedence.
pub fn project_dirs(cwd: &Path) -> Vec<PathBuf> {
    let base = crate::git::root(cwd).unwrap_or_else(|| cwd.to_path_buf());
    vec![
        base.join(".kiln").join("commands"),
        base.join(".kiln").join("prompts"),
    ]
}

/// Project-local evolved skill directories for `cwd`.
pub fn skill_dirs(cwd: &Path) -> Vec<PathBuf> {
    let base = crate::git::root(cwd).unwrap_or_else(|| cwd.to_path_buf());
    vec![base.join(".kiln").join("skills")]
}

/// User-global prompt directories, respecting `XDG_CONFIG_HOME` when set.
pub fn user_dirs() -> Vec<PathBuf> {
    resolve_user_dirs(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        dirs::home_dir().as_deref(),
        dirs::config_dir().as_deref(),
    )
}

/// User-global evolved skill directories, respecting `XDG_CONFIG_HOME` when set.
pub fn user_skill_dirs() -> Vec<PathBuf> {
    resolve_user_dirs_for(
        "skills",
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        dirs::home_dir().as_deref(),
        dirs::config_dir().as_deref(),
    )
}

fn resolve_user_dirs(
    xdg_config_home: Option<&OsStr>,
    home_dir: Option<&Path>,
    config_dir: Option<&Path>,
) -> Vec<PathBuf> {
    resolve_user_dirs_for("prompts", xdg_config_home, home_dir, config_dir)
}

fn resolve_user_dirs_for(
    subdir: &str,
    xdg_config_home: Option<&OsStr>,
    home_dir: Option<&Path>,
    config_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(xdg) = xdg_config_home.filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(xdg).join("kiln").join(subdir));
        return dirs;
    }
    if let Some(cfg) = config_dir {
        dirs.push(cfg.join("kiln").join(subdir));
    }
    if let Some(home) = home_dir {
        let p = home.join(".config").join("kiln").join(subdir);
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

/// Discover all custom prompts and evolved skills visible from `cwd`.
pub fn discover(cwd: &Path) -> Vec<Prompt> {
    discover_with_skills(cwd)
}

/// Discover all custom prompts and evolved `SKILL.md` playbooks visible from `cwd`,
/// with project-local entries overriding user-global entries on matching sanitized names.
pub fn discover_with_skills(cwd: &Path) -> Vec<Prompt> {
    let p_dirs = project_dirs(cwd);
    let u_dirs = user_dirs();
    let ps_dirs = skill_dirs(cwd);
    let us_dirs = user_skill_dirs();
    discover_with_skills_in(&p_dirs, &u_dirs, &ps_dirs, &us_dirs)
}

/// Discover prompts from explicit project and user directories (for deterministic testing).
#[allow(dead_code)]
pub fn discover_in(project_dirs: &[PathBuf], user_dirs: &[PathBuf]) -> Vec<Prompt> {
    discover_with_skills_in(project_dirs, user_dirs, &[], &[])
}

/// Discover prompts and nested `<slug>/SKILL.md` playbooks from explicit directories.
pub fn discover_with_skills_in(
    project_dirs: &[PathBuf],
    user_dirs: &[PathBuf],
    project_skill_dirs: &[PathBuf],
    user_skill_dirs: &[PathBuf],
) -> Vec<Prompt> {
    let mut map: BTreeMap<String, Prompt> = BTreeMap::new();
    for dir in user_dirs {
        load_dir(dir, Scope::User, &mut map);
    }
    for dir in user_skill_dirs {
        load_skill_dir(dir, Scope::SkillUser, &mut map);
    }
    for dir in project_dirs {
        load_dir(dir, Scope::Project, &mut map);
    }
    for dir in project_skill_dirs {
        load_skill_dir(dir, Scope::SkillProject, &mut map);
    }
    map.into_values().collect()
}

fn is_real_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir())
}

fn is_safe_discovery_dir(dir: &Path, scope: Scope) -> bool {
    if !matches!(scope, Scope::Project | Scope::SkillProject) {
        return true;
    }
    if !is_real_dir(dir) {
        return false;
    }
    if let Some(parent) = dir.parent()
        && parent.file_name() == Some(OsStr::new(".kiln"))
        && !is_real_dir(parent)
    {
        return false;
    }
    true
}

fn load_dir(dir: &Path, scope: Scope, out: &mut BTreeMap<String, Prompt>) {
    if !is_safe_discovery_dir(dir, scope) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_real_file(p) && p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md")))
        .collect();
    paths.sort();
    for path in paths {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(name) = sanitize_name(stem) else {
            continue;
        };
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let prompt = parse(&raw, name.clone(), scope, path);
        out.insert(name, prompt);
    }
}

fn load_skill_dir(dir: &Path, scope: Scope, out: &mut BTreeMap<String, Prompt>) {
    if !is_safe_discovery_dir(dir, scope) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_real_dir(p))
        .collect();
    dirs.sort();
    for skill_dir in dirs {
        let skill_path = skill_dir.join("SKILL.md");
        if !is_real_file(&skill_path) {
            continue;
        }
        let Some(slug) = skill_dir.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(name) = sanitize_name(slug) else {
            continue;
        };
        let Ok(raw) = std::fs::read_to_string(&skill_path) else {
            continue;
        };
        let prompt = parse(&raw, name.clone(), scope, skill_path);
        out.insert(name, prompt);
    }
}

fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let Some(first_nl) = text.find('\n') else {
        return (None, text);
    };
    if text[..first_nl].trim() != "---" {
        return (None, text);
    }
    let rest = &text[first_nl + 1..];
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." {
            let fm = &rest[..offset];
            let body = &rest[offset + line.len()..];
            return (Some(fm), body);
        }
        offset += line.len();
    }
    (None, text)
}

fn unquote(s: &str) -> String {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

/// Replace `$ARGUMENTS` and `{{args}}` while copying the replacement text verbatim.
fn substitute_args(body: &str, args: &str) -> String {
    let mut out = String::with_capacity(body.len().saturating_add(args.len()));
    let mut rest = body;
    while !rest.is_empty() {
        if let Some(tail) = rest.strip_prefix("$ARGUMENTS") {
            out.push_str(args);
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("{{args}}") {
            out.push_str(args);
            rest = tail;
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

fn fallback_description(body: &str) -> String {
    let Some(line) = body.lines().map(str::trim).find(|l| !l.is_empty()) else {
        return String::new();
    };
    let clean = line.trim_start_matches('#').trim();
    let clean = if clean.is_empty() { line } else { clean };
    truncate_chars(clean, 80)
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_name_handles_spaces_case_and_invalid_chars() {
        assert_eq!(sanitize_name("review"), Some("review".into()));
        assert_eq!(sanitize_name("Code Review"), Some("code-review".into()));
        assert_eq!(sanitize_name("  My   PR_Check! "), Some("my-pr_check".into()));
        assert_eq!(sanitize_name("--fix--bugs--"), Some("fix-bugs".into()));
        assert_eq!(sanitize_name("---"), None);
        assert_eq!(sanitize_name("___"), None);
        assert_eq!(sanitize_name(""), None);
    }

    #[test]
    fn parse_frontmatter_and_fallback_description() {
        let with_fm = "\
---
description: \"Review staged changes\"
agent: claude
model: claude-sonnet-4-6
---

Inspect git diff carefully:
$ARGUMENTS
";
        let p = parse(with_fm, "review".into(), Scope::Project, PathBuf::from("review.md"));
        assert_eq!(p.description, "Review staged changes");
        assert_eq!(p.agent.as_deref(), Some("claude"));
        assert_eq!(p.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(p.body, "Inspect git diff carefully:\n$ARGUMENTS");
        assert!(p.has_placeholder());

        let without_fm = "\n## Security Audit\nCheck auth and input validation.\n";
        let p2 = parse(without_fm, "audit".into(), Scope::User, PathBuf::from("audit.md"));
        assert_eq!(p2.description, "Security Audit");
        assert_eq!(p2.agent, None);
        assert_eq!(p2.model, None);
        assert_eq!(p2.body, "## Security Audit\nCheck auth and input validation.");
        assert!(!p2.has_placeholder());

        // Unclosed frontmatter is treated as ordinary Markdown body.
        let unclosed = "---\ndescription: not closed\nBody line\n";
        let p3 = parse(unclosed, "hr".into(), Scope::User, PathBuf::from("hr.md"));
        assert_eq!(p3.agent, None);
        assert_eq!(p3.description, "---");
        assert_eq!(p3.body, "---\ndescription: not closed\nBody line");
    }

    #[test]
    fn expansion_supports_arguments_mustache_and_append() {
        let arg_prompt = parse("Fix bug:\n$ARGUMENTS", "fix".into(), Scope::Project, PathBuf::new());
        assert_eq!(arg_prompt.expand("  null pointer in parser  "), "Fix bug:\nnull pointer in parser");
        assert_eq!(arg_prompt.expand(""), "Fix bug:\n");

        let brace_prompt = parse("Explain {{args}} simply.", "explain".into(), Scope::User, PathBuf::new());
        assert_eq!(brace_prompt.expand("lifetimes"), "Explain lifetimes simply.");

        let plain_prompt = parse("Summarize the repository.\n", "summary".into(), Scope::User, PathBuf::new());
        assert_eq!(plain_prompt.expand(""), "Summarize the repository.");
        assert_eq!(
            plain_prompt.expand("focus on tests"),
            "Summarize the repository.\n\nfocus on tests"
        );
    }

    #[test]
    fn arguments_expand_once_when_they_contain_placeholders() {
        let dollar = parse("Do $ARGUMENTS now", "do".into(), Scope::Project, PathBuf::new());
        assert_eq!(dollar.expand("see {{args}} and $ARGUMENTS"), "Do see {{args}} and $ARGUMENTS now");

        let brace = parse("Do {{args}} now", "do".into(), Scope::User, PathBuf::new());
        assert_eq!(brace.expand("$ARGUMENTS {{args}}"), "Do $ARGUMENTS {{args}} now");

        let both = parse("$ARGUMENTS / {{args}}", "both".into(), Scope::Project, PathBuf::new());
        assert_eq!(both.expand("{{args}} $ARGUMENTS"), "{{args}} $ARGUMENTS / {{args}} $ARGUMENTS");
    }

    #[test]
    fn discovery_in_temp_dirs_and_project_overrides_user() {
        let tmp = tempfile::tempdir().unwrap();
        let user_dir = tmp.path().join("user_prompts");
        let repo_root = tmp.path().join("repo");
        let nested_cwd = repo_root.join("src").join("nested");
        let proj_prompts = repo_root.join(".kiln").join("prompts");
        let proj_commands = repo_root.join(".kiln").join("commands");

        std::fs::create_dir_all(repo_root.join(".git")).unwrap();
        std::fs::create_dir_all(&nested_cwd).unwrap();
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::create_dir_all(&proj_prompts).unwrap();
        std::fs::create_dir_all(&proj_commands).unwrap();

        std::fs::write(user_dir.join("review.md"), "---\ndescription: User review\n---\nUser body").unwrap();
        std::fs::write(user_dir.join("Global Helper.md"), "# Help out\nDo global things.").unwrap();
        std::fs::write(user_dir.join("ignore.txt"), "not markdown").unwrap();

        std::fs::write(proj_commands.join("deploy.md"), "Deploy {{args}}").unwrap();
        std::fs::write(proj_prompts.join("review.md"), "---\ndescription: Project review\nagent: codex\n---\nProject body").unwrap();

        let p_dirs = project_dirs(&nested_cwd);
        let found = discover_in(&p_dirs, &[user_dir]);
        let names: Vec<&str> = found.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["deploy", "global-helper", "review"]);

        let review = found.iter().find(|p| p.name == "review").unwrap();
        assert_eq!(review.scope, Scope::Project);
        assert_eq!(review.description, "Project review");
        assert_eq!(review.agent.as_deref(), Some("codex"));
        assert_eq!(review.body, "Project body");

        let deploy = found.iter().find(|p| p.name == "deploy").unwrap();
        assert_eq!(deploy.scope, Scope::Project);
        assert!(deploy.has_placeholder());

        let global = found.iter().find(|p| p.name == "global-helper").unwrap();
        assert_eq!(global.scope, Scope::User);
        assert_eq!(global.description, "Help out");
    }

    #[test]
    fn resolve_user_dirs_respects_xdg_config_home() {
        let dirs = resolve_user_dirs(
            Some(OsStr::new("/tmp/custom-xdg")),
            Some(Path::new("/home/alice")),
            Some(Path::new("/home/alice/Library/Application Support")),
        );
        assert_eq!(dirs, vec![PathBuf::from("/tmp/custom-xdg/kiln/prompts")]);

        let fallback = resolve_user_dirs(
            None,
            Some(Path::new("/home/alice")),
            Some(Path::new("/home/alice/Library/Application Support")),
        );
        assert_eq!(
            fallback,
            vec![
                PathBuf::from("/home/alice/Library/Application Support/kiln/prompts"),
                PathBuf::from("/home/alice/.config/kiln/prompts"),
            ]
        );
    }

    #[test]
    fn skill_discovery_loads_nested_skill_md_and_project_overrides_user() {
        let tmp = tempfile::tempdir().unwrap();
        let root_tmp = tmp.path().canonicalize().unwrap();
        let user_skills = root_tmp.join("user_skills");
        let repo_root = root_tmp.join("repo");
        let nested_cwd = repo_root.join("crates").join("core");
        let proj_prompts = repo_root.join(".kiln").join("prompts");
        let proj_skills = repo_root.join(".kiln").join("skills");

        std::fs::create_dir_all(repo_root.join(".git")).unwrap();
        std::fs::create_dir_all(&nested_cwd).unwrap();
        std::fs::create_dir_all(user_skills.join("Deploy Check")).unwrap();
        std::fs::create_dir_all(user_skills.join("db-migrate")).unwrap();
        std::fs::create_dir_all(user_skills.join("no-skill-file")).unwrap();
        std::fs::create_dir_all(user_skills.join("---")).unwrap();
        std::fs::create_dir_all(&proj_prompts).unwrap();
        std::fs::create_dir_all(proj_skills.join("deploy-check")).unwrap();

        std::fs::write(
            user_skills.join("Deploy Check").join("SKILL.md"),
            "---\ndescription: User deploy skill\n---\nRun user deploy checks.",
        )
        .unwrap();
        std::fs::write(
            user_skills.join("db-migrate").join("SKILL.md"),
            "# Database migration\nVerify reversible steps for $ARGUMENTS.",
        )
        .unwrap();
        std::fs::write(user_skills.join("no-skill-file").join("README.md"), "Ignore me").unwrap();
        std::fs::write(user_skills.join("---").join("SKILL.md"), "Invalid slug").unwrap();
        std::fs::write(proj_prompts.join("plain-prompt.md"), "Regular prompt body").unwrap();
        std::fs::write(
            proj_skills.join("deploy-check").join("SKILL.md"),
            "---\ndescription: Project deploy skill\nagent: codex\n---\nRun project deploy checks.",
        )
        .unwrap();

        let p_dirs = project_dirs(&nested_cwd);
        let ps_dirs = skill_dirs(&nested_cwd);
        assert_eq!(ps_dirs, vec![repo_root.join(".kiln").join("skills")]);

        let found = discover_with_skills_in(&p_dirs, &[], &ps_dirs, &[user_skills]);
        let names: Vec<&str> = found.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["db-migrate", "deploy-check", "plain-prompt"]);

        let deploy = found.iter().find(|p| p.name == "deploy-check").unwrap();
        assert_eq!(deploy.scope, Scope::SkillProject);
        assert_eq!(deploy.scope.label(), "skill · project");
        assert!(deploy.scope.is_skill());
        assert_eq!(deploy.description, "Project deploy skill");
        assert_eq!(deploy.agent.as_deref(), Some("codex"));
        assert_eq!(deploy.body, "Run project deploy checks.");
        assert_eq!(deploy.path, repo_root.join(".kiln").join("skills").join("deploy-check").join("SKILL.md"));

        let migrate = found.iter().find(|p| p.name == "db-migrate").unwrap();
        assert_eq!(migrate.scope, Scope::SkillUser);
        assert_eq!(migrate.scope.label(), "skill · user");
        assert!(migrate.scope.is_skill());
        assert_eq!(migrate.description, "Database migration");
        assert!(migrate.has_placeholder());

        let plain = found.iter().find(|p| p.name == "plain-prompt").unwrap();
        assert_eq!(plain.scope, Scope::Project);
        assert!(!plain.scope.is_skill());
    }

    #[test]
    fn resolve_user_skill_dirs_resolves_skills_subdir() {
        let xdg = resolve_user_dirs_for(
            "skills",
            Some(OsStr::new("/tmp/custom-xdg")),
            Some(Path::new("/home/alice")),
            Some(Path::new("/home/alice/Library/Application Support")),
        );
        assert_eq!(xdg, vec![PathBuf::from("/tmp/custom-xdg/kiln/skills")]);

        let fallback = resolve_user_dirs_for(
            "skills",
            None,
            Some(Path::new("/home/alice")),
            Some(Path::new("/home/alice/Library/Application Support")),
        );
        assert_eq!(
            fallback,
            vec![
                PathBuf::from("/home/alice/Library/Application Support/kiln/skills"),
                PathBuf::from("/home/alice/.config/kiln/skills"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn discovery_skips_symlinks_in_prompts_and_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(outside.join("skill_dir")).unwrap();
        std::fs::write(outside.join("secret.md"), "SECRET_PROMPT").unwrap();
        std::fs::write(outside.join("skill_dir").join("SKILL.md"), "SECRET_SKILL").unwrap();

        // Case 1: symlinked files and skill subdirs inside .kiln/prompts and .kiln/skills.
        let repo = tmp.path().join("repo");
        let prompts_dir = repo.join(".kiln").join("prompts");
        let skills_dir = repo.join(".kiln").join("skills");
        std::fs::create_dir_all(&prompts_dir).unwrap();
        std::fs::create_dir_all(skills_dir.join("linked-file")).unwrap();
        std::fs::create_dir_all(skills_dir.join("ok-skill")).unwrap();
        std::fs::write(prompts_dir.join("ok.md"), "Safe prompt").unwrap();
        std::fs::write(skills_dir.join("ok-skill").join("SKILL.md"), "Safe skill").unwrap();

        std::os::unix::fs::symlink(outside.join("secret.md"), prompts_dir.join("evil.md")).unwrap();
        std::os::unix::fs::symlink(outside.join("skill_dir"), skills_dir.join("linked-dir")).unwrap();
        std::os::unix::fs::symlink(
            outside.join("skill_dir").join("SKILL.md"),
            skills_dir.join("linked-file").join("SKILL.md"),
        )
        .unwrap();

        let found = discover_with_skills_in(&[prompts_dir], &[], &[skills_dir], &[]);
        let names: Vec<&str> = found.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["ok", "ok-skill"]);

        // Case 2: symlinked .kiln/prompts and .kiln/skills directories themselves.
        let repo2 = tmp.path().join("repo2");
        std::fs::create_dir_all(repo2.join(".kiln")).unwrap();
        std::os::unix::fs::symlink(&outside, repo2.join(".kiln").join("prompts")).unwrap();
        std::os::unix::fs::symlink(&outside, repo2.join(".kiln").join("skills")).unwrap();
        let found2 = discover_with_skills_in(
            &[repo2.join(".kiln").join("prompts")],
            &[],
            &[repo2.join(".kiln").join("skills")],
            &[],
        );
        assert!(found2.is_empty());

        // Case 3: symlinked .kiln parent directory.
        let repo3 = tmp.path().join("repo3");
        let outside_kiln = tmp.path().join("outside_kiln");
        std::fs::create_dir_all(outside_kiln.join("prompts")).unwrap();
        std::fs::write(outside_kiln.join("prompts").join("p.md"), "Escaped").unwrap();
        std::fs::create_dir_all(&repo3).unwrap();
        std::os::unix::fs::symlink(&outside_kiln, repo3.join(".kiln")).unwrap();
        let found3 = discover_with_skills_in(&[repo3.join(".kiln").join("prompts")], &[], &[], &[]);
        assert!(found3.is_empty());
    }
}
