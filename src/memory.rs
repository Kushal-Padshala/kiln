//! Tiered durable memory and on-demand `SKILL.md` files.
//!
//! User memory is `{data_dir}/USER.md`. Project memory is
//! `{data_dir}/memory/<slug-or-hash>.md`. Skills live in
//! `$XDG_CONFIG_HOME/kiln/skills/<slug>/SKILL.md` (or `~/.config/kiln/skills`)
//! and `<project>/.kiln/skills/<slug>/SKILL.md`.

use std::borrow::Cow;
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, bail};

/// Hard cap on a memory file. Upserts that would pass it leave the file untouched.
pub const MAX_MEMORY_BYTES: usize = 8192;
/// Bound for [`format_for_prompt`]. The full file can be larger; prompts stay compact.
pub const MAX_PROMPT_BYTES: usize = 2048;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Where a memory file or skill collection lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    User,
    /// `id` names the project memory file. `root` is the working tree for skills.
    /// An empty `id` falls back to `root`'s path.
    Project { id: String, root: PathBuf },
}

/// One `## key` section in a memory file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryEntry {
    pub key: String,
    pub text: String,
}

/// A parsed skill, including where it was loaded from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub version: u64,
    pub body: String,
    pub path: PathBuf,
}

/// Fields written by [`create_skill`]. Version starts at 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillDraft {
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub body: String,
}

/// How [`patch_skill`] changes the markdown body.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum BodyPatch {
    #[default]
    Keep,
    /// Replace the single exact occurrence of `from`. Fails if it is missing or repeated.
    ReplaceExact { from: String, to: String },
    Overwrite(String),
}

/// A create-or-update edit. Applying it to an existing skill bumps `version`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SkillPatch {
    pub name: Option<String>,
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    pub body: BodyPatch,
}

/// Frontmatter plus body, without a filesystem location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillDoc {
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub version: u64,
    pub body: String,
}

fn project_key<'a>(id: &'a str, root: &Path) -> Cow<'a, str> {
    if id.is_empty() {
        Cow::Owned(root.to_string_lossy().into_owned())
    } else {
        Cow::Borrowed(id)
    }
}

/// Stable memory filename stem. Safe slugs pass through; everything else is sanitized plus a hash.
pub fn project_memory_stem(id: &str) -> String {
    if is_safe_slug(id) {
        return id.to_string();
    }
    let hash = format!("{:016x}", fnv1a64(id));
    let slug = sanitize_id(id);
    if slug.is_empty() { hash } else { format!("{slug}-{hash}") }
}

fn is_safe_slug(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => {}
        _ => return false,
    }
    id.len() <= 64 && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn sanitize_id(id: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for c in id.chars() {
        let mapped = if c.is_ascii_lowercase() || c.is_ascii_digit() {
            c
        } else if c.is_ascii_uppercase() {
            c.to_ascii_lowercase()
        } else {
            '-'
        };
        if mapped == '-' {
            if prev_dash || out.is_empty() {
                continue;
            }
            prev_dash = true;
        } else {
            prev_dash = false;
        }
        out.push(mapped);
        if out.len() >= 40 {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn fnv1a64(data: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in data.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// `{data_dir}/USER.md` or `{data_dir}/memory/<stem>.md`.
pub fn memory_path(data_dir: &Path, scope: &Scope) -> PathBuf {
    match scope {
        Scope::User => data_dir.join("USER.md"),
        Scope::Project { id, root } => {
            let stem = project_memory_stem(&project_key(id, root));
            data_dir.join("memory").join(format!("{stem}.md"))
        }
    }
}

/// `$XDG_CONFIG_HOME/kiln` when that variable is set, otherwise `~/.config/kiln`.
pub fn user_kiln_dir() -> PathBuf {
    user_kiln_dir_from(std::env::var_os("XDG_CONFIG_HOME").as_deref(), dirs::home_dir().as_deref())
}

/// Resolve the kiln config directory without reading the process environment.
pub fn user_kiln_dir_from(xdg_config_home: Option<&OsStr>, home: Option<&Path>) -> PathBuf {
    if let Some(xdg) = xdg_config_home.filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("kiln");
    }
    home.unwrap_or_else(|| Path::new(".")).join(".config").join("kiln")
}

/// Directory of `<slug>/SKILL.md` folders for this scope.
/// `user_kiln` is the kiln config dir (`~/.config/kiln`), ignored for project scope.
pub fn skills_dir(user_kiln: &Path, scope: &Scope) -> PathBuf {
    match scope {
        Scope::User => user_kiln.join("skills"),
        Scope::Project { root, .. } => root.join(".kiln").join("skills"),
    }
}

/// Reject anything that is not a single `[a-z0-9_-]+` path component.
pub fn validate_slug(slug: &str) -> anyhow::Result<()> {
    let ok = !slug.is_empty()
        && slug.len() <= 128
        && slug != "."
        && slug != ".."
        && !slug.contains("..")
        && !slug.contains('/')
        && !slug.contains('\\')
        && slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !ok {
        bail!("invalid skill slug {slug:?}");
    }
    Ok(())
}

fn skill_file(user_kiln: &Path, scope: &Scope, slug: &str) -> anyhow::Result<PathBuf> {
    validate_slug(slug)?;
    let path = skills_dir(user_kiln, scope).join(slug).join("SKILL.md");
    if path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        bail!("skill path escapes its root");
    }
    Ok(path)
}

fn validate_key(key: &str) -> anyhow::Result<()> {
    if key.is_empty() || key.len() > 128 || key.trim() != key || key.chars().any(|c| c == '\n' || c == '\r' || c == '#') {
        bail!("invalid memory key {key:?}");
    }
    Ok(())
}

/// Every memory entry in file order. A missing file is an empty list.
pub fn read_memory(scope: &Scope) -> anyhow::Result<Vec<MemoryEntry>> {
    read_memory_at(&crate::store::data_dir(), scope)
}

/// [`read_memory`] against an explicit data directory (tests pass a temp dir).
pub fn read_memory_at(data_dir: &Path, scope: &Scope) -> anyhow::Result<Vec<MemoryEntry>> {
    load_entries(&memory_path(data_dir, scope))
}

/// Keys in file order.
pub fn list_memory(scope: &Scope) -> anyhow::Result<Vec<String>> {
    list_memory_at(&crate::store::data_dir(), scope)
}

pub fn list_memory_at(data_dir: &Path, scope: &Scope) -> anyhow::Result<Vec<String>> {
    Ok(read_memory_at(data_dir, scope)?.into_iter().map(|e| e.key).collect())
}

/// Insert or replace `key`. Fails without writing when the file would exceed [`MAX_MEMORY_BYTES`].
pub fn upsert_memory(scope: &Scope, key: &str, text: &str) -> anyhow::Result<()> {
    upsert_memory_at(&crate::store::data_dir(), scope, key, text)
}

pub fn upsert_memory_at(data_dir: &Path, scope: &Scope, key: &str, text: &str) -> anyhow::Result<()> {
    validate_key(key)?;
    let path = memory_path(data_dir, scope);
    let mut entries = load_entries(&path)?;
    let text = text.trim().to_string();
    if let Some(existing) = entries.iter_mut().find(|e| e.key == key) {
        existing.text = text;
    } else {
        entries.push(MemoryEntry { key: key.to_string(), text });
    }
    store_entries(&path, &entries)
}

/// Drop `key`. Returns whether it was present. The file is removed when nothing remains.
pub fn remove_memory(scope: &Scope, key: &str) -> anyhow::Result<bool> {
    remove_memory_at(&crate::store::data_dir(), scope, key)
}

pub fn remove_memory_at(data_dir: &Path, scope: &Scope, key: &str) -> anyhow::Result<bool> {
    validate_key(key)?;
    let path = memory_path(data_dir, scope);
    let mut entries = load_entries(&path)?;
    let before = entries.len();
    entries.retain(|e| e.key != key);
    if entries.len() == before {
        return Ok(false);
    }
    store_entries(&path, &entries)?;
    Ok(true)
}

/// Compact `key: text` lines, at most [`MAX_PROMPT_BYTES`].
pub fn format_for_prompt(entries: &[MemoryEntry]) -> String {
    let mut out = String::new();
    let ell = '…'.len_utf8();
    for entry in entries {
        let line = compact_line(&entry.key, &entry.text);
        let sep = usize::from(!out.is_empty());
        if out.len() + sep + line.len() <= MAX_PROMPT_BYTES {
            if sep == 1 {
                out.push('\n');
            }
            out.push_str(&line);
            continue;
        }
        let budget = MAX_PROMPT_BYTES.saturating_sub(out.len() + sep + ell);
        if budget > 0 {
            if sep == 1 {
                out.push('\n');
            }
            let mut piece = String::new();
            for ch in line.chars() {
                if piece.len() + ch.len_utf8() > budget {
                    break;
                }
                piece.push(ch);
            }
            out.push_str(&piece);
            out.push('…');
        } else if !out.is_empty() && out.len() + 1 + ell <= MAX_PROMPT_BYTES {
            out.push('\n');
            out.push('…');
        }
        break;
    }
    out
}

fn compact_line(key: &str, text: &str) -> String {
    truncate_bytes(&format!("{key}: {}", collapse_ws(text)), 240)
}

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let budget = max.saturating_sub('…'.len_utf8());
    let mut out = String::new();
    for ch in s.chars() {
        if out.len() + ch.len_utf8() > budget {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

fn load_entries(path: &Path) -> anyhow::Result<Vec<MemoryEntry>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(parse_memory(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn store_entries(path: &Path, entries: &[MemoryEntry]) -> anyhow::Result<()> {
    if entries.is_empty() {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
        };
    }
    let text = serialize_memory(entries);
    if text.len() > MAX_MEMORY_BYTES {
        bail!("memory is {} bytes, over the {MAX_MEMORY_BYTES} byte cap", text.len());
    }
    atomic_write(path, text.as_bytes(), 0o600)
}

fn serialize_memory(entries: &[MemoryEntry]) -> String {
    let mut out = String::new();
    for (i, entry) in entries.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str("## ");
        out.push_str(&entry.key);
        out.push('\n');
        let text = entry.text.trim();
        if text.is_empty() {
            continue;
        }
        out.push('\n');
        for line in text.split('\n') {
            if line.starts_with("## ") || line.starts_with('\\') {
                out.push('\\');
            }
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn parse_memory(text: &str) -> Vec<MemoryEntry> {
    let mut entries = Vec::new();
    let mut key: Option<String> = None;
    let mut body = String::new();
    let flush = |key: &mut Option<String>, body: &mut String, entries: &mut Vec<MemoryEntry>| {
        if let Some(k) = key.take() {
            entries.push(MemoryEntry { key: k, text: body.trim().to_string() });
            body.clear();
        }
    };
    for line in text.split_inclusive('\n') {
        let raw = line.trim_end_matches(['\n', '\r']);
        if let Some(rest) = raw.strip_prefix("## ") {
            flush(&mut key, &mut body, &mut entries);
            let next = rest.trim();
            if !next.is_empty() {
                key = Some(next.to_string());
            }
            continue;
        }
        if key.is_none() {
            continue;
        }
        let decoded = raw.strip_prefix('\\').unwrap_or(raw);
        body.push_str(decoded);
        body.push('\n');
    }
    flush(&mut key, &mut body, &mut entries);
    entries
}

pub fn list_skills(scope: &Scope) -> anyhow::Result<Vec<Skill>> {
    list_skills_at(&user_kiln_dir(), scope)
}

/// `user_kiln` is the kiln config directory. Project scope ignores it and uses `scope`'s root.
pub fn list_skills_at(user_kiln: &Path, scope: &Scope) -> anyhow::Result<Vec<Skill>> {
    let dir = skills_dir(user_kiln, scope);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("listing {}", dir.display())),
    };
    let mut skills = Vec::new();
    for entry in entries {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if !file_type.is_dir() {
            continue;
        }
        let Some(slug) = entry.file_name().to_str().map(str::to_string) else { continue };
        if validate_slug(&slug).is_err() {
            continue;
        }
        let path = entry.path().join("SKILL.md");
        if !is_regular_file(&path) {
            continue;
        }
        skills.push(load_skill(&path, &slug)?);
    }
    skills.sort_by(|a, b| a.slug.cmp(&b.slug));
    Ok(skills)
}

pub fn read_skill(scope: &Scope, slug: &str) -> anyhow::Result<Skill> {
    read_skill_at(&user_kiln_dir(), scope, slug)
}

pub fn read_skill_at(user_kiln: &Path, scope: &Scope, slug: &str) -> anyhow::Result<Skill> {
    let path = skill_file(user_kiln, scope, slug)?;
    if !is_regular_file(&path) {
        bail!("skill {slug} not found");
    }
    load_skill(&path, slug)
}

pub fn create_skill(scope: &Scope, slug: &str, draft: &SkillDraft) -> anyhow::Result<Skill> {
    create_skill_at(&user_kiln_dir(), scope, slug, draft)
}

pub fn create_skill_at(user_kiln: &Path, scope: &Scope, slug: &str, draft: &SkillDraft) -> anyhow::Result<Skill> {
    let path = skill_file(user_kiln, scope, slug)?;
    write_new_skill(&path, slug, draft)
}

/// Create the skill when it is missing, or update it and bump `version`.
///
/// `BodyPatch::ReplaceExact` edits one unique snippet. `BodyPatch::Overwrite` replaces the body.
pub fn patch_skill(scope: &Scope, slug: &str, patch: &SkillPatch) -> anyhow::Result<Skill> {
    patch_skill_at(&user_kiln_dir(), scope, slug, patch)
}

pub fn patch_skill_at(user_kiln: &Path, scope: &Scope, slug: &str, patch: &SkillPatch) -> anyhow::Result<Skill> {
    let path = skill_file(user_kiln, scope, slug)?;
    if !is_regular_file(&path) {
        if matches!(patch.body, BodyPatch::ReplaceExact { .. }) {
            bail!("cannot replace text in missing skill {slug}");
        }
        if patch_is_empty(patch) {
            bail!("empty skill patch");
        }
        if matches!(patch.name.as_deref(), Some("")) {
            bail!("skill name is empty");
        }
        let draft = SkillDraft {
            name: patch.name.clone().unwrap_or_else(|| slug.to_string()),
            description: patch.description.clone().unwrap_or_default(),
            tags: patch.tags.clone().unwrap_or_default(),
            body: match &patch.body {
                BodyPatch::Overwrite(body) => body.clone(),
                _ => String::new(),
            },
        };
        return write_new_skill(&path, slug, &draft);
    }
    if patch_is_empty(patch) {
        bail!("empty skill patch");
    }
    let mut skill = load_skill(&path, slug)?;
    apply_patch(&mut skill, patch)?;
    skill.version = skill.version.saturating_add(1);
    write_skill_doc(&path, &skill_doc(&skill))?;
    Ok(skill)
}

pub fn delete_skill(scope: &Scope, slug: &str) -> anyhow::Result<bool> {
    delete_skill_at(&user_kiln_dir(), scope, slug)
}

pub fn delete_skill_at(user_kiln: &Path, scope: &Scope, slug: &str) -> anyhow::Result<bool> {
    let path = skill_file(user_kiln, scope, slug)?;
    match std::fs::remove_file(&path) {
        Ok(()) => {
            if let Some(dir) = path.parent() {
                let _ = std::fs::remove_dir(dir);
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("deleting skill {slug}")),
    }
}

/// `name: description (path)` lines. Bodies stay on disk until a skill is read.
pub fn format_skills_index(skills: &[Skill]) -> String {
    skills
        .iter()
        .map(|skill| {
            let name = if skill.name.is_empty() { skill.slug.as_str() } else { skill.name.as_str() };
            let desc = truncate_chars(&collapse_ws(&skill.description), 160);
            let path = skill.path.display();
            if desc.is_empty() {
                format!("{name}: ({path})")
            } else {
                format!("{name}: {desc} ({path})")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn patch_is_empty(patch: &SkillPatch) -> bool {
    patch.name.is_none() && patch.description.is_none() && patch.tags.is_none() && matches!(patch.body, BodyPatch::Keep)
}

fn apply_patch(skill: &mut Skill, patch: &SkillPatch) -> anyhow::Result<()> {
    if let Some(name) = &patch.name {
        if name.is_empty() {
            bail!("skill name is empty");
        }
        skill.name.clone_from(name);
    }
    if let Some(description) = &patch.description {
        skill.description.clone_from(description);
    }
    if let Some(tags) = &patch.tags {
        skill.tags.clone_from(tags);
    }
    match &patch.body {
        BodyPatch::Keep => {}
        BodyPatch::Overwrite(body) => skill.body = body.trim_end().to_string(),
        BodyPatch::ReplaceExact { from, to } => skill.body = replace_exact(&skill.body, from, to)?,
    }
    Ok(())
}

fn replace_exact(body: &str, from: &str, to: &str) -> anyhow::Result<String> {
    if from.is_empty() {
        bail!("exact replacement text is empty");
    }
    let count = body.matches(from).count();
    if count == 0 {
        bail!("exact text not found in skill body");
    }
    if count > 1 {
        bail!("exact text appears {count} times in skill body");
    }
    Ok(body.replacen(from, to, 1))
}

fn skill_doc(skill: &Skill) -> SkillDoc {
    SkillDoc {
        name: skill.name.clone(),
        description: skill.description.clone(),
        tags: skill.tags.clone(),
        version: skill.version,
        body: skill.body.clone(),
    }
}

fn write_new_skill(path: &Path, slug: &str, draft: &SkillDraft) -> anyhow::Result<Skill> {
    if draft.name.trim().is_empty() {
        bail!("skill name is empty");
    }
    if path.exists() {
        bail!("skill {slug} already exists");
    }
    let doc = SkillDoc {
        name: draft.name.clone(),
        description: draft.description.clone(),
        tags: draft.tags.clone(),
        version: 1,
        body: draft.body.trim_end().to_string(),
    };
    write_skill_doc(path, &doc)?;
    Ok(Skill {
        slug: slug.to_string(),
        name: doc.name,
        description: doc.description,
        tags: doc.tags,
        version: doc.version,
        body: doc.body,
        path: path.to_path_buf(),
    })
}

fn write_skill_doc(path: &Path, doc: &SkillDoc) -> anyhow::Result<()> {
    atomic_write(path, serialize_skill_md(doc).as_bytes(), 0o644)
}

fn load_skill(path: &Path, slug: &str) -> anyhow::Result<Skill> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading skill {slug}"))?;
    let doc = parse_skill_md(&text).with_context(|| format!("parsing skill {slug}"))?;
    Ok(Skill {
        slug: slug.to_string(),
        name: doc.name,
        description: doc.description,
        tags: doc.tags,
        version: doc.version,
        body: doc.body,
        path: path.to_path_buf(),
    })
}

fn is_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
}

/// Parse `SKILL.md` YAML frontmatter (`name`, `description`, optional `tags` and `version`) and the body.
pub fn parse_skill_md(text: &str) -> anyhow::Result<SkillDoc> {
    let normalized = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n");
    let Some((front, body_raw)) = split_frontmatter(&normalized) else {
        bail!("SKILL.md is missing YAML frontmatter");
    };
    let mut name = None;
    let mut description = String::new();
    let mut tags = Vec::new();
    let mut version = 0u64;
    let lines: Vec<&str> = front.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        i += 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            bail!("bad frontmatter line: {line}");
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "name" => name = Some(parse_scalar(value)?),
            "description" => description = parse_scalar(value)?,
            "version" => {
                let raw = parse_scalar(value)?;
                version = raw.parse::<u64>().map_err(|_| anyhow::anyhow!("skill version must be an integer"))?;
            }
            "tags" => {
                if value.is_empty() {
                    while i < lines.len() {
                        let item = lines[i].trim();
                        if let Some(rest) = item.strip_prefix("- ") {
                            tags.push(parse_scalar(rest.trim())?);
                            i += 1;
                        } else if item == "-" {
                            tags.push(String::new());
                            i += 1;
                        } else {
                            break;
                        }
                    }
                } else {
                    tags = parse_flow_seq(value)?;
                }
            }
            _ => {
                if value.is_empty() {
                    while i < lines.len() && (lines[i].starts_with(' ') || lines[i].starts_with('\t')) {
                        i += 1;
                    }
                }
            }
        }
    }
    Ok(SkillDoc {
        name: name.ok_or_else(|| anyhow::anyhow!("skill frontmatter needs name"))?,
        description,
        tags,
        version,
        body: body_raw.trim_start_matches('\n').trim_end().to_string(),
    })
}

pub fn serialize_skill_md(doc: &SkillDoc) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("name: {}\n", yaml_quote(&doc.name)));
    out.push_str(&format!("description: {}\n", yaml_quote(&doc.description)));
    out.push_str("tags: [");
    for (i, tag) in doc.tags.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&yaml_quote(tag));
    }
    out.push_str("]\n");
    out.push_str(&format!("version: {}\n", doc.version));
    out.push_str("---\n");
    if !doc.body.is_empty() {
        out.push('\n');
        out.push_str(doc.body.trim_end_matches(['\n', '\r']));
        out.push('\n');
    }
    out
}

fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let first_nl = text.find('\n')?;
    if text[..first_nl].trim() != "---" {
        return None;
    }
    let rest = &text[first_nl + 1..];
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." {
            return Some((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

fn parse_scalar(value: &str) -> anyhow::Result<String> {
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        return unescape_double(&value[1..value.len() - 1]);
    }
    if value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'') {
        return Ok(value[1..value.len() - 1].replace("''", "'"));
    }
    Ok(value.to_string())
}

fn unescape_double(value: &str) -> anyhow::Result<String> {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => bail!("trailing escape in frontmatter string"),
        }
    }
    Ok(out)
}

fn yaml_quote(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn parse_flow_seq(raw: &str) -> anyhow::Result<Vec<String>> {
    let inner = raw
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| anyhow::anyhow!("tags must be a list"))?;
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut tags = Vec::new();
    let mut buf = String::new();
    let mut quoted: Option<char> = None;
    let mut escape = false;
    let mut token_quoted = false;
    let push_token = |tags: &mut Vec<String>, buf: &mut String, token_quoted: bool| {
        let token = std::mem::take(buf);
        tags.push(if token_quoted { token } else { token.trim().to_string() });
    };
    for c in inner.chars() {
        if let Some(q) = quoted {
            if escape {
                match c {
                    'n' => buf.push('\n'),
                    'r' => buf.push('\r'),
                    't' => buf.push('\t'),
                    other => buf.push(other),
                }
                escape = false;
                continue;
            }
            if c == '\\' && q == '"' {
                escape = true;
                continue;
            }
            if c == q {
                quoted = None;
                continue;
            }
            buf.push(c);
            continue;
        }
        match c {
            '"' | '\'' => {
                if buf.trim().is_empty() {
                    buf.clear();
                }
                quoted = Some(c);
                token_quoted = true;
            }
            ',' => {
                push_token(&mut tags, &mut buf, token_quoted);
                token_quoted = false;
            }
            _ => buf.push(c),
        }
    }
    if quoted.is_some() || escape {
        bail!("unclosed quote in tags");
    }
    if !buf.trim().is_empty() || token_quoted {
        push_token(&mut tags, &mut buf, token_quoted);
    }
    Ok(tags)
}

fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> anyhow::Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("kiln");
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.{}.{n}.tmp", std::process::id()));
    let write_tmp = (|| -> anyhow::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        {
            let _ = mode;
        }
        Ok(())
    })();
    if let Err(err) = write_tmp {
        let _ = std::fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("writing {}", tmp.display()));
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("replacing {}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(root: &Path) -> Scope {
        Scope::Project { id: "kiln".into(), root: root.to_path_buf() }
    }

    fn draft(body: &str) -> SkillDraft {
        SkillDraft {
            name: "Review".into(),
            description: "Look at the diff".into(),
            tags: vec!["rust".into(), "git".into()],
            body: body.into(),
        }
    }

    fn assert_no_tmp(dir: &Path) {
        let mut stack = vec![dir.to_path_buf()];
        while let Some(current) = stack.pop() {
            for entry in std::fs::read_dir(&current).unwrap() {
                let entry = entry.unwrap();
                let name = entry.file_name().to_string_lossy().into_owned();
                assert!(!name.contains(".tmp"), "leftover temp file {name}");
                if entry.path().is_dir() {
                    stack.push(entry.path());
                }
            }
        }
    }

    #[test]
    fn memory_writes_are_atomic_capped_and_keyed() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let scope = Scope::User;
        upsert_memory_at(data, &scope, "likes", "rust\nand kiln").unwrap();
        upsert_memory_at(data, &scope, "stack", "ratatui").unwrap();
        upsert_memory_at(data, &scope, "likes", "rust, quietly").unwrap();

        let path = memory_path(data, &scope);
        assert_eq!(path, data.join("USER.md"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let entries = read_memory_at(data, &scope).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].key, "likes");
        assert_eq!(entries[0].text, "rust, quietly");
        assert_eq!(entries[1].text, "ratatui");
        assert_eq!(list_memory_at(data, &scope).unwrap(), vec!["likes".to_string(), "stack".to_string()]);

        let before = std::fs::read(&path).unwrap();
        let err = upsert_memory_at(data, &scope, "big", &"x".repeat(MAX_MEMORY_BYTES)).unwrap_err();
        assert!(err.to_string().contains("8192"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_no_tmp(data);

        let overhead = "## k\n\n\n".len();
        let fit = "a".repeat(MAX_MEMORY_BYTES - overhead);
        let alone = Scope::Project { id: "cap".into(), root: data.join("unused") };
        upsert_memory_at(data, &alone, "k", &fit).unwrap();
        assert_eq!(std::fs::read(memory_path(data, &alone)).unwrap().len(), MAX_MEMORY_BYTES);
        assert!(upsert_memory_at(data, &alone, "k", &format!("{fit}a")).is_err());
        assert_eq!(read_memory_at(data, &alone).unwrap()[0].text.len(), fit.len());

        assert!(remove_memory_at(data, &scope, "likes").unwrap());
        assert!(!remove_memory_at(data, &scope, "likes").unwrap());
        assert_eq!(list_memory_at(data, &scope).unwrap(), vec!["stack".to_string()]);
        assert!(remove_memory_at(data, &scope, "stack").unwrap());
        assert!(!path.exists());
        assert!(read_memory_at(data, &scope).unwrap().is_empty());
        assert_no_tmp(data);
    }

    #[test]
    fn memory_roundtrips_headings_and_stays_inside_the_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let scope = Scope::User;
        let text = "keep this\n## not a key\n\\already escaped";
        upsert_memory_at(data, &scope, "note", text).unwrap();
        assert_eq!(read_memory_at(data, &scope).unwrap()[0].text, text);

        let nasty = Scope::Project { id: "../../etc/passwd".into(), root: PathBuf::from("/nope") };
        let path = memory_path(data, &nasty);
        assert_eq!(path.parent().unwrap(), data.join("memory"));
        let stem = path.file_stem().unwrap().to_string_lossy();
        assert!(stem.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'));
        assert!(!stem.contains(".."));
        upsert_memory_at(data, &nasty, "x", "y").unwrap();
        assert!(path.is_file());
        assert_eq!(project_memory_stem("kiln"), "kiln");
        assert_ne!(project_memory_stem("Foo Bar"), project_memory_stem("foo-bar"));
    }

    #[test]
    fn prompt_summary_is_compact_and_bounded() {
        let entries = vec![
            MemoryEntry { key: "likes".into(), text: "rust\nand kiln".into() },
            MemoryEntry { key: "stack".into(), text: "ratatui".into() },
        ];
        assert_eq!(format_for_prompt(&entries), "likes: rust and kiln\nstack: ratatui");

        let many: Vec<_> = (0..200)
            .map(|i| MemoryEntry { key: format!("k{i:03}"), text: "word ".repeat(30) })
            .collect();
        let rendered = format_for_prompt(&many);
        assert!(rendered.len() <= MAX_PROMPT_BYTES, "{}", rendered.len());
        assert!(rendered.contains('\u{2026}'));
        assert!(rendered.lines().count() < 200);
        assert!(format_for_prompt(&[]).is_empty());
    }

    #[test]
    fn skill_crud_frontmatter_and_index() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let root = dir.path().join("repo");
        let scope = project(&root);

        let created = create_skill_at(&config, &scope, "review", &draft("Check alpha before editing.")).unwrap();
        assert_eq!(created.version, 1);
        assert_eq!(created.path, root.join(".kiln/skills/review/SKILL.md"));
        assert!(create_skill_at(&config, &scope, "review", &draft("again")).is_err());

        let replaced = patch_skill_at(
            &config,
            &scope,
            "review",
            &SkillPatch {
                body: BodyPatch::ReplaceExact { from: "alpha".into(), to: "the diff".into() },
                ..SkillPatch::default()
            },
        )
        .unwrap();
        assert_eq!(replaced.version, 2);
        assert_eq!(replaced.body, "Check the diff before editing.");
        assert!(
            patch_skill_at(
                &config,
                &scope,
                "review",
                &SkillPatch {
                    body: BodyPatch::ReplaceExact { from: "e".into(), to: "twice".into() },
                    ..SkillPatch::default()
                },
            )
            .is_err()
        );
        assert_eq!(read_skill_at(&config, &scope, "review").unwrap().version, 2);

        let overwritten = patch_skill_at(
            &config,
            &scope,
            "review",
            &SkillPatch {
                description: Some("Look: carefully".into()),
                tags: Some(vec!["rust".into()]),
                body: BodyPatch::Overwrite("Do the thing.\n".into()),
                ..SkillPatch::default()
            },
        )
        .unwrap();
        assert_eq!(overwritten.version, 3);
        assert_eq!(overwritten.description, "Look: carefully");
        assert_eq!(overwritten.tags, vec!["rust".to_string()]);
        assert_eq!(overwritten.body, "Do the thing.");

        let raw = std::fs::read_to_string(&created.path).unwrap();
        let parsed = parse_skill_md(&raw).unwrap();
        assert_eq!(parsed.name, "Review");
        assert_eq!(parsed.version, 3);
        assert_eq!(parsed.body, "Do the thing.");

        let user_scope = Scope::User;
        let user_skill = create_skill_at(&config, &user_scope, "ship", &draft("Ship it.")).unwrap();
        assert_eq!(user_skill.path, config.join("skills/ship/SKILL.md"));

        let listed = list_skills_at(&config, &scope).unwrap();
        assert_eq!(listed.len(), 1);
        let index = format_skills_index(&listed);
        assert_eq!(index, format!("Review: Look: carefully ({})", created.path.display()));
        assert!(!index.contains("Do the thing"));

        let block = "\
---
name: audit
description: \"Check auth\"
tags:
  - rust
  - git
version: 2
---

Inspect input.
";
        let doc = parse_skill_md(block).unwrap();
        assert_eq!(doc.name, "audit");
        assert_eq!(doc.description, "Check auth");
        assert_eq!(doc.tags, vec!["rust".to_string(), "git".to_string()]);
        assert_eq!(doc.version, 2);
        assert_eq!(doc.body, "Inspect input.");
        let round = parse_skill_md(&serialize_skill_md(&doc)).unwrap();
        assert_eq!(round, doc);

        assert!(delete_skill_at(&config, &scope, "review").unwrap());
        assert!(!delete_skill_at(&config, &scope, "review").unwrap());
        assert!(list_skills_at(&config, &scope).unwrap().is_empty());
        assert!(read_skill_at(&config, &scope, "review").is_err());
    }

    #[test]
    fn skill_slugs_reject_path_traversal() {
        for bad in ["", ".", "..", "../x", "..\\x", "a/b", "a\\b", "A", "has space", "a.b", "foo/../../etc", "a..b"] {
            assert!(validate_slug(bad).is_err(), "{bad}");
        }
        assert!(validate_slug("ok").is_ok());
        assert!(validate_slug("ok-skill_1").is_ok());

        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let root = dir.path().join("repo");
        let scope = project(&root);
        for bad in ["../evil", "foo/bar", "..", ".", "a\\b"] {
            assert!(create_skill_at(&config, &scope, bad, &draft("x")).is_err(), "{bad}");
        }
        assert!(!root.join("evil").exists());
        assert!(!root.join(".kiln").exists());
        assert!(!config.join("skills").exists());
    }

    #[test]
    fn user_skills_follow_xdg_or_home_config() {
        let home = Path::new("/home/ada");
        assert_eq!(
            user_kiln_dir_from(Some(OsStr::new("/tmp/xdg")), Some(home)),
            PathBuf::from("/tmp/xdg/kiln")
        );
        assert_eq!(user_kiln_dir_from(None, Some(home)), home.join(".config/kiln"));
        assert_eq!(user_kiln_dir_from(Some(OsStr::new("")), Some(home)), home.join(".config/kiln"));
        let scope = Scope::Project { id: "p".into(), root: PathBuf::from("/repo") };
        assert_eq!(
            skill_file(Path::new("/unused"), &scope, "review").unwrap(),
            PathBuf::from("/repo/.kiln/skills/review/SKILL.md")
        );
    }

    #[test]
    fn patch_can_create_and_refuses_an_ambiguous_replace() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let scope = Scope::User;
        let created = patch_skill_at(
            &config,
            &scope,
            "notes",
            &SkillPatch {
                description: Some("scratch".into()),
                body: BodyPatch::Overwrite("alpha alpha".into()),
                ..SkillPatch::default()
            },
        )
        .unwrap();
        assert_eq!(created.version, 1);
        assert_eq!(created.name, "notes");
        let err = patch_skill_at(
            &config,
            &scope,
            "notes",
            &SkillPatch {
                body: BodyPatch::ReplaceExact { from: "alpha".into(), to: "beta".into() },
                ..SkillPatch::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("2 times"), "{err}");
        assert_eq!(read_skill_at(&config, &scope, "notes").unwrap().body, "alpha alpha");
        assert!(patch_skill_at(&config, &scope, "missing", &SkillPatch::default()).is_err());
    }
}
