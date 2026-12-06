//! Custom user and project slash prompts discovered from Markdown files.
//!
//! Discovery locations (later entries override earlier ones on matching command names):
//! - User-global: `$XDG_CONFIG_HOME/kiln/prompts/*.md` (when set), else
//!   `dirs::config_dir()/kiln/prompts/*.md` and `~/.config/kiln/prompts/*.md`.
//! - Project-local: `<repo_root_or_cwd>/.kiln/commands/*.md` and `.kiln/prompts/*.md`.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Where a custom prompt was discovered from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    Project,
    User,
}

impl Scope {
    /// Human-readable hint shown in the `/` popup.
    pub fn label(self) -> &'static str {
        match self {
            Scope::Project => "prompt · project",
            Scope::User => "prompt · user",
        }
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
            self.body
                .replace("$ARGUMENTS", trimmed_args)
                .replace("{{args}}", trimmed_args)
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

/// User-global prompt directories, respecting `XDG_CONFIG_HOME` when set.
pub fn user_dirs() -> Vec<PathBuf> {
    resolve_user_dirs(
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
    let mut dirs = Vec::new();
    if let Some(xdg) = xdg_config_home.filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(xdg).join("kiln").join("prompts"));
        return dirs;
    }
    if let Some(cfg) = config_dir {
        dirs.push(cfg.join("kiln").join("prompts"));
    }
    if let Some(home) = home_dir {
        let p = home.join(".config").join("kiln").join("prompts");
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

/// Discover all custom prompts visible from `cwd`, with project-local overriding user-global.
pub fn discover(cwd: &Path) -> Vec<Prompt> {
    let p_dirs = project_dirs(cwd);
    let u_dirs = user_dirs();
    discover_in(&p_dirs, &u_dirs)
}

/// Discover prompts from explicit project and user directories (for deterministic testing).
pub fn discover_in(project_dirs: &[PathBuf], user_dirs: &[PathBuf]) -> Vec<Prompt> {
    let mut map: BTreeMap<String, Prompt> = BTreeMap::new();
    for dir in user_dirs {
        load_dir(dir, Scope::User, &mut map);
    }
    for dir in project_dirs {
        load_dir(dir, Scope::Project, &mut map);
    }
    map.into_values().collect()
}

fn load_dir(dir: &Path, scope: Scope, out: &mut BTreeMap<String, Prompt>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md")))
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
}
