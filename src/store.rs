//! SQLite persistence for threads and their transcripts.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Context;
use rusqlite::{params, params_from_iter, Connection, types::Value};
use serde::{Deserialize, Serialize};

use crate::app::{Block, ThreadMeta, ToolState};
use crate::provider::Kind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub id: i64,
    pub name: String,
    pub cwd: Option<PathBuf>,
    pub collapsed: bool,
}

pub(crate) fn project_contains(dir: &Path, cwd: &Path) -> bool {
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    if cwd.starts_with(&dir) {
        return !cwd.ancestors().take_while(|p| *p != dir).any(|p| p.join(".git").exists());
    }
    // Linked git worktrees (e.g. `wt` rooms) live outside the main checkout.
    cwd.ancestors().find_map(|p| {
        let g = p.join(".git");
        if g.is_dir() {
            return Some(None);
        }
        if !g.is_file() {
            return None;
        }
        let main = std::fs::read_to_string(&g).ok().and_then(|s| {
            let rel = s.trim().strip_prefix("gitdir:")?.trim();
            let gitdir = p.join(rel);
            let wt = gitdir.parent()?;
            (wt.file_name()? == "worktrees").then(|| wt.parent()?.parent().map(Path::to_path_buf)).flatten()
        });
        Some(main.map(|m| m.canonicalize().unwrap_or(m)))
    }).flatten().is_some_and(|main| main == dir)
}

/// A transcript search match returned from the store or live in-memory threads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub thread_id: u64,
    pub seq: usize,
    pub block_kind: String,
    pub title: String,
    pub kind: String,
    pub archived: bool,
    pub parent: Option<u64>,
    pub lane: Option<String>,
    pub parent_title: Option<String>,
    pub snippet: String,
    pub updated: u64,
}

/// Where kiln keeps its database and worktrees (`$KILN_DATA` overrides).
pub fn data_dir() -> PathBuf {
    match std::env::var_os("KILN_DATA").filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("kiln"),
    }
}

/// First run after a rename: carry threads over from the old `hosh` (or `tama`) data dir.
/// Worktrees stay where they are; each thread stores its cwd as an absolute path.
fn adopt_old_db(new: &std::path::Path) {
    if new.exists() || std::env::var_os("KILN_DATA").is_some_and(|d| !d.is_empty()) {
        return;
    }
    let Some(base) = dirs::data_dir() else { return };
    for (dir, db) in [("hosh", "hosh.db"), ("tama", "tama.db")] {
        let old = base.join(dir);
        if old.join(db).exists() {
            // Fold the WAL into the main file first so the copy is complete.
            if let Ok(c) = Connection::open(old.join(db)) {
                let _ = c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
            }
            let _ = std::fs::copy(old.join(db), new);
            // Model lists, stars and extra agents come along too.
            if let Some(parent) = new.parent() {
                for f in ["models.json", "favorites.json", "agents.json"] {
                    let _ = std::fs::copy(old.join(f), parent.join(f));
                }
            }
            return;
        }
    }
}

/// One reflected outcome kept inside a harness bundle.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LessonEntry {
    pub revision: i64,
    pub task: String,
    pub verdict: String,
    pub lesson: String,
    pub score: Option<f64>,
    pub at: i64,
}

/// Maximum UTF-8 byte length kept for any single harness text field on adoption.
pub const MAX_COMPONENT_BYTES: usize = 16_384;
/// Maximum number of reflected lessons retained inside a harness bundle (newest kept).
pub const MAX_LESSONS: usize = 32;
/// Procedures kept on a bundle. The prompt shows at most the eight live ones.
pub const MAX_PROCEDURES: usize = 32;
pub const LIVE_PROCEDURES: usize = 8;
const RETIRE_FAILS: u32 = 2;

/// A command this project watched fail and then pass.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Procedure {
    pub trigger: String,
    pub action: String,
    pub witness: String,
    pub passes: u32,
    pub fails: u32,
    pub retired: bool,
}

/// What a witnessed turn changed. `prompt_changed` is true when a procedure
/// enters or leaves the next prompt, which is the only time the room restarts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WitnessUpdate {
    pub lesson: String,
    pub prompt_changed: bool,
}

fn truncate_utf8_bytes(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

/// Multi-component harness for one project. JSON in `recipes.instructions`, snapshotted in `harness_history`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct HarnessBundle {
    pub instructions: String,
    pub tool_guidance: String,
    pub guardrails: String,
    pub subagent_policy: String,
    pub skills_index: String,
    pub meta_prompt: String,
    pub lessons: Vec<LessonEntry>,
    pub procedures: Vec<Procedure>,
}

impl HarnessBundle {
    /// Enforce per-field byte caps and retain at most the newest `MAX_LESSONS` entries.
    pub fn enforce_caps(&mut self) {
        for field in [
            &mut self.instructions,
            &mut self.tool_guidance,
            &mut self.guardrails,
            &mut self.subagent_policy,
            &mut self.skills_index,
            &mut self.meta_prompt,
        ] {
            truncate_utf8_bytes(field, MAX_COMPONENT_BYTES);
        }
        if self.lessons.len() > MAX_LESSONS {
            let drop_count = self.lessons.len() - MAX_LESSONS;
            self.lessons.drain(..drop_count);
        }
        for entry in &mut self.lessons {
            truncate_utf8_bytes(&mut entry.task, MAX_COMPONENT_BYTES);
            truncate_utf8_bytes(&mut entry.verdict, MAX_COMPONENT_BYTES);
            truncate_utf8_bytes(&mut entry.lesson, MAX_COMPONENT_BYTES);
        }
        if self.procedures.len() > MAX_PROCEDURES {
            let drop_count = self.procedures.len() - MAX_PROCEDURES;
            self.procedures.drain(..drop_count);
        }
        for p in &mut self.procedures {
            truncate_utf8_bytes(&mut p.trigger, MAX_COMPONENT_BYTES);
            truncate_utf8_bytes(&mut p.action, MAX_COMPONENT_BYTES);
            truncate_utf8_bytes(&mut p.witness, MAX_COMPONENT_BYTES);
        }
    }

    /// Lines for the next prompt. Retired procedures stay stored and out of the prompt.
    pub fn procedure_prompt(&self) -> Option<String> {
        let mut live: Vec<&Procedure> = self.procedures.iter().filter(|p| !p.retired).collect();
        if live.is_empty() {
            return None;
        }
        live.sort_by(|a, b| b.passes.cmp(&a.passes).then(a.witness.cmp(&b.witness)));
        live.truncate(LIVE_PROCEDURES);
        let lines: Vec<String> = live
            .iter()
            .map(|p| format!("- `{}` — {} (passes {}, fails {})", p.witness, p.action, p.passes, p.fails))
            .collect();
        Some(lines.join("\n"))
    }
    /// Shell results from one turn. A command that fails and later passes is kept.
    /// A pass with no earlier failure only scores a procedure that already exists.
    /// A trailing failure scores one fail, and the second fail retires it.
    pub fn note_commands(&mut self, events: &[(String, bool)]) -> Option<WitnessUpdate> {
        let mut groups: Vec<(String, Vec<bool>)> = Vec::new();
        for (cmd, ok) in events {
            let key = witness_key(cmd);
            if key.is_empty() {
                continue;
            }
            if let Some((_, outcomes)) = groups.iter_mut().find(|(c, _)| c == &key) {
                outcomes.push(*ok);
            } else {
                groups.push((key, vec![*ok]));
            }
        }
        let mut notes = Vec::new();
        let mut prompt_changed = false;
        for (cmd, outcomes) in groups {
            let mut saw_fail = false;
            for ok in outcomes {
                if ok && saw_fail {
                    if let Some(update) = self.mark_pass(&cmd, None, true) {
                        prompt_changed |= update.prompt_changed;
                        notes.push(update.lesson);
                    }
                    saw_fail = false;
                } else if ok {
                    if let Some(update) = self.mark_pass(&cmd, None, false) {
                        prompt_changed |= update.prompt_changed;
                        notes.push(update.lesson);
                    }
                    saw_fail = false;
                } else {
                    saw_fail = true;
                }
            }
            if saw_fail {
                if let Some(update) = self.mark_fail(&cmd) {
                    prompt_changed |= update.prompt_changed;
                    notes.push(update.lesson);
                }
            }
        }
        if notes.is_empty() {
            return None;
        }
        self.enforce_caps();
        Some(WitnessUpdate { lesson: notes.join("; "), prompt_changed })
    }

    /// A goal check. Passing creates the procedure. Failing only scores one that exists.
    pub fn note_goal(&mut self, goal: &str, cmd: &str, ok: bool) -> Option<WitnessUpdate> {
        let update = if ok { self.mark_pass(cmd, Some(goal), true) } else { self.mark_fail(cmd) }?;
        self.enforce_caps();
        Some(update)
    }

    fn mark_pass(&mut self, witness: &str, goal: Option<&str>, create: bool) -> Option<WitnessUpdate> {
        let key = witness_key(witness);
        if key.is_empty() {
            return None;
        }
        if let Some(p) = self.procedures.iter_mut().find(|p| p.witness == key) {
            let was_retired = p.retired;
            p.passes = p.passes.saturating_add(1);
            p.fails = 0;
            p.retired = false;
            if let Some(goal) = goal.map(witness_key).filter(|g| !g.is_empty()) {
                p.trigger = goal;
            }
            let lesson = if was_retired {
                format!("`{key}` passed again; restored")
            } else {
                format!("`{key}` passed ({})", p.passes)
            };
            return Some(WitnessUpdate { lesson, prompt_changed: was_retired });
        }
        if !create {
            return None;
        }
        let trigger = goal
            .map(witness_key)
            .filter(|g| !g.is_empty())
            .unwrap_or_else(|| format!("when `{key}` fails"));
        let action = if goal.is_some() {
            format!("keep going until `{key}` passes")
        } else {
            "repeat the change that made this command pass".to_string()
        };
        self.procedures.push(Procedure {
            trigger,
            action,
            witness: key.clone(),
            passes: 1,
            fails: 0,
            retired: false,
        });
        Some(WitnessUpdate {
            lesson: format!("`{key}` failed, then passed"),
            prompt_changed: true,
        })
    }

    fn mark_fail(&mut self, witness: &str) -> Option<WitnessUpdate> {
        let key = witness_key(witness);
        let p = self.procedures.iter_mut().find(|p| p.witness == key && !p.retired)?;
        p.fails = p.fails.saturating_add(1);
        if p.fails >= RETIRE_FAILS {
            p.retired = true;
            Some(WitnessUpdate {
                lesson: format!("`{key}` failed twice; retired"),
                prompt_changed: true,
            })
        } else {
            Some(WitnessUpdate {
                lesson: format!("`{key}` failed once"),
                prompt_changed: false,
            })
        }
    }
}

fn witness_key(cmd: &str) -> String {
    let flat = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(160).collect::<String>().trim().to_string()
}

const HARNESS_HISTORY_SQL: &str = "CREATE TABLE IF NOT EXISTS harness_history(
    project TEXT NOT NULL,
    revision INTEGER NOT NULL,
    bundle TEXT NOT NULL,
    lesson TEXT NOT NULL,
    source TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(project, revision))";

fn decode_harness(raw: &str) -> anyhow::Result<HarnessBundle> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(map) = value.as_object() {
                const KEYS: &[&str] = &[
                    "instructions",
                    "tool_guidance",
                    "guardrails",
                    "subagent_policy",
                    "skills_index",
                    "meta_prompt",
                    "lessons",
                    "procedures",
                ];
                if map.keys().any(|k| KEYS.contains(&k.as_str())) {
                    return serde_json::from_value(value)
                        .context("decoding harness bundle from recipes.instructions");
                }
            }
        }
    }
    Ok(HarnessBundle { instructions: raw.to_string(), ..HarnessBundle::default() })
}

pub struct Store {
    db: Connection,
    path: PathBuf,
}

impl Store {
    pub fn open() -> anyhow::Result<Store> {
        let dir = data_dir();
        std::fs::create_dir_all(&dir)?;
        let db = dir.join("kiln.db");
        adopt_old_db(&db);
        Store::at(db)
    }

    pub fn at(path: PathBuf) -> anyhow::Result<Store> {
        let mut db = Connection::open(&path)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS threads(
                id INTEGER PRIMARY KEY, title TEXT, kind TEXT, acp_cmd TEXT, model TEXT, cwd TEXT,
                wt_branch TEXT, session TEXT, bili INTEGER, updated INTEGER);
             CREATE TABLE IF NOT EXISTS blocks(
                thread INTEGER, seq INTEGER, kind TEXT, a TEXT, b TEXT, c TEXT,
                PRIMARY KEY(thread, seq));",
        )?;
        // Columns added after the first release, applied once per database.
        let v: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if v < 1 {
            let _ = db.execute("ALTER TABLE threads ADD COLUMN effort TEXT", []);
            let _ = db.execute("ALTER TABLE threads ADD COLUMN spend REAL", []);
            let _ = db.execute("ALTER TABLE threads ADD COLUMN tokens INTEGER", []);
            db.execute_batch("PRAGMA user_version = 1")?;
        }
        if v < 2 {
            // Lanes: side chats and subagents hang off a parent room.
            let _ = db.execute("ALTER TABLE threads ADD COLUMN parent INTEGER", []);
            let _ = db.execute("ALTER TABLE threads ADD COLUMN lane TEXT", []);
            let _ = db.execute("ALTER TABLE threads ADD COLUMN done INTEGER", []);
            db.execute_batch("PRAGMA user_version = 2")?;
        }
        if v < 3 {
            let _ = db.execute("ALTER TABLE threads ADD COLUMN delegate INTEGER", []);
            let _ = db.execute("ALTER TABLE threads ADD COLUMN drive TEXT", []);
            db.execute_batch("PRAGMA user_version = 3")?;
        }
        if v < 4 {
            let _ = db.execute("ALTER TABLE threads ADD COLUMN prior REAL", []);
            db.execute_batch("PRAGMA user_version = 4")?;
        }
        if v < 5 {
            let _ = db.execute("ALTER TABLE threads ADD COLUMN auto INTEGER DEFAULT 0", []);
            db.execute_batch("PRAGMA user_version = 5")?;
        }
        if v < 6 {
            let _ = db.execute("ALTER TABLE threads ADD COLUMN orchestrate INTEGER DEFAULT 0", []);
            db.execute_batch("PRAGMA user_version = 6")?;
        }
        if v < 7 {
            let _ = db.execute("ALTER TABLE threads ADD COLUMN python INTEGER DEFAULT 0", []);
            db.execute_batch("PRAGMA user_version = 7")?;
        }
        if v < 8 {
            let _ = db.execute("ALTER TABLE threads ADD COLUMN native INTEGER DEFAULT 0", []);
            db.execute_batch("PRAGMA user_version = 8")?;
        }
        if v < 9 {
            let _ = db.execute("ALTER TABLE threads ADD COLUMN standing TEXT", []);
            let _ = db.execute("ALTER TABLE threads ADD COLUMN helper INTEGER DEFAULT 0", []);
            db.execute_batch("PRAGMA user_version = 9")?;
        }
        if v < 10 {
            // Archived rooms leave the list but keep everything; restore brings them back.
            let _ = db.execute("ALTER TABLE threads ADD COLUMN archived INTEGER DEFAULT 0", []);
            db.execute_batch("PRAGMA user_version = 10")?;
        }
        if v < 11 {
            db.execute_batch(HARNESS_HISTORY_SQL)?;
            db.execute_batch("PRAGMA user_version = 11")?;
        }
        if v < 12 {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if version < 12 {
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS folders(
                        id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL COLLATE NOCASE UNIQUE,
                        cwd TEXT, collapsed INTEGER NOT NULL DEFAULT 0);
                     ALTER TABLE threads ADD COLUMN folder INTEGER;
                     CREATE INDEX IF NOT EXISTS threads_folder ON threads(folder) WHERE folder IS NOT NULL;
                     PRAGMA user_version = 12;",
                )?;
            }
            tx.commit()?;
        }
        if v < 13 {
            let _ = db.execute("ALTER TABLE threads ADD COLUMN octopus TEXT", []);
            db.execute_batch("PRAGMA user_version = 13")?;
        }
        if v < 14 {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if version < 14 {
                tx.execute_batch("ALTER TABLE threads ADD COLUMN research INTEGER NOT NULL DEFAULT 0;
                                  PRAGMA user_version = 14;")?;
            }
            tx.commit()?;
        }
        db.execute_batch("CREATE TABLE IF NOT EXISTS cards(id INTEGER PRIMARY KEY, room INTEGER NOT NULL, question TEXT NOT NULL, bullets TEXT NOT NULL, recommend TEXT NOT NULL, at INTEGER NOT NULL, answer TEXT, snooze INTEGER, delivered INTEGER NOT NULL DEFAULT 0)")?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS recipes(project TEXT PRIMARY KEY, instructions TEXT NOT NULL,lesson TEXT NOT NULL,revision INTEGER NOT NULL)")?;
        db.execute_batch(HARNESS_HISTORY_SQL)?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS handoffs(thread INTEGER PRIMARY KEY, context TEXT NOT NULL)")?;
        Ok(Store { db, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn folders(&self) -> anyhow::Result<Vec<Folder>> {
        let mut q = self.db.prepare("SELECT id,name,cwd,collapsed FROM folders ORDER BY id")?;
        let rows = q.query_map([], |r| Ok(Folder {
            id: r.get(0)?,
            name: r.get(1)?,
            cwd: r.get::<_, Option<String>>(2)?.map(PathBuf::from),
            collapsed: r.get(3)?,
        }))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn add_folder(&self, name: &str, cwd: Option<&Path>) -> anyhow::Result<i64> {
        self.db.execute("INSERT INTO folders(name,cwd) VALUES (?1,?2)", params![name, cwd.map(Path::to_string_lossy)])?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn collect_project_chats(&mut self, folder: i64) -> anyhow::Result<Vec<u64>> {
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let dir: String = tx.query_row("SELECT cwd FROM folders WHERE id=?1 AND cwd IS NOT NULL", [folder], |r| r.get(0))?;
        let dir = Path::new(&dir);
        let mut ids = Vec::new();
        {
            let mut q = tx.prepare(
                "SELECT id,cwd FROM threads WHERE parent IS NULL AND folder IS NULL AND COALESCE(archived,0)=0 AND cwd IS NOT NULL",
            )?;
            for row in q.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
                let (id, cwd) = row?;
                if project_contains(dir, Path::new(&cwd)) {
                    ids.push(id);
                }
            }
        }
        {
            let mut update = tx.prepare("UPDATE threads SET folder=?1 WHERE id=?2")?;
            for &id in &ids {
                update.execute(params![folder, id])?;
            }
        }
        tx.commit()?;
        Ok(ids.into_iter().map(|id| id as u64).collect())
    }

    pub fn update_folder(&self, f: &Folder) -> anyhow::Result<()> {
        let n = self.db.execute(
            "UPDATE folders SET name=?2,cwd=?3,collapsed=?4 WHERE id=?1",
            params![f.id, f.name, f.cwd.as_deref().map(Path::to_string_lossy), f.collapsed],
        )?;
        anyhow::ensure!(n == 1, "folder no longer exists");
        Ok(())
    }

    pub fn remove_folder(&mut self, id: i64) -> anyhow::Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("UPDATE threads SET folder=NULL WHERE folder=?1", [id])?;
        tx.execute("DELETE FROM folders WHERE id=?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_room_folder(&self, room: u64, folder: Option<i64>) -> anyhow::Result<()> {
        let n = self.db.execute(
            "UPDATE threads SET folder=?2 WHERE id=?1 AND parent IS NULL
             AND (?2 IS NULL OR EXISTS (SELECT 1 FROM folders WHERE id=?2))",
            params![room as i64, folder],
        )?;
        anyhow::ensure!(n == 1, "room or folder no longer exists");
        Ok(())
    }

    pub fn handoff(&self, id: u64) -> Option<String> {
        self.db.query_row("SELECT context FROM handoffs WHERE thread=?1", [id as i64], |r| r.get(0)).ok()
    }
    pub fn save_handoff(&self, id: u64, context: &str) -> anyhow::Result<()> {
        self.db.execute("INSERT OR REPLACE INTO handoffs VALUES (?1,?2)", params![id as i64, context])?;
        Ok(())
    }

    pub fn recipe(&self, project: &str) -> anyhow::Result<Option<(String, String, i64)>> {
        use rusqlite::OptionalExtension;
        Ok(self.db.query_row("SELECT instructions,lesson,revision FROM recipes WHERE project=?1", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?)
    }

    #[cfg(test)]
    pub fn adopt_recipe(&self, project: &str, revision: i64, next: &str, lesson: &str) -> anyhow::Result<bool> {
        let changed = if revision == 0 {
            self.db.execute("INSERT OR IGNORE INTO recipes(project,instructions,lesson,revision) VALUES (?1,?2,?3,1)",
                params![project, next, lesson])?
        } else {
            self.db.execute("UPDATE recipes SET instructions=?2,lesson=?3,revision=revision+1 WHERE project=?1 AND revision=?4",
                params![project, next, lesson, revision])?
        };
        Ok(changed == 1)
    }

    /// Latest harness bundle and its revision.
    ///
    /// JSON in `recipes.instructions` decodes as a bundle. Legacy plain text becomes
    /// `HarnessBundle { instructions, .. }` and is not written back.
    pub fn load_harness(&self, project: &str) -> anyhow::Result<Option<(HarnessBundle, i64)>> {
        let Some((instructions, _lesson, revision)) = self.recipe(project)? else {
            return Ok(None);
        };
        Ok(Some((decode_harness(&instructions)?, revision)))
    }

    /// Store `bundle` when `expected_rev` is still current.
    ///
    /// `0` inserts revision 1. Any other value updates only the matching revision, then
    /// increments it, and appends that snapshot to `harness_history`. `None` means the
    /// revision check failed.
    pub fn adopt_harness(
        &self,
        project: &str,
        expected_rev: i64,
        bundle: &HarnessBundle,
        lesson: &str,
        source: &str,
    ) -> anyhow::Result<Option<i64>> {
        let mut capped = bundle.clone();
        capped.enforce_caps();
        let mut capped_lesson = lesson.to_string();
        truncate_utf8_bytes(&mut capped_lesson, MAX_COMPONENT_BYTES);
        let json = serde_json::to_string(&capped)?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs() as i64;
        let tx = self.db.unchecked_transaction()?;
        let changed = if expected_rev == 0 {
            tx.execute(
                "INSERT OR IGNORE INTO recipes(project,instructions,lesson,revision) VALUES (?1,?2,?3,1)",
                params![project, json, capped_lesson],
            )?
        } else {
            tx.execute(
                "UPDATE recipes SET instructions=?2,lesson=?3,revision=revision+1 WHERE project=?1 AND revision=?4",
                params![project, json, capped_lesson, expected_rev],
            )?
        };
        if changed != 1 {
            return Ok(None);
        }
        let new_rev: i64 = tx.query_row("SELECT revision FROM recipes WHERE project=?1", [project], |r| r.get(0))?;
        tx.execute(
            "INSERT INTO harness_history(project,revision,bundle,lesson,source,at) VALUES (?1,?2,?3,?4,?5,?6)",
            params![project, new_rev, json, capped_lesson, source, now],
        )?;
        tx.commit()?;
        Ok(Some(new_rev))
    }

    /// Newest snapshots first: `(revision, bundle, lesson, source, at)`.
    /// Corrupt JSON rows are skipped so one damaged snapshot does not break history queries.
    pub fn harness_history(&self, project: &str, limit: usize) -> anyhow::Result<Vec<(i64, HarnessBundle, String, String, i64)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self.db.prepare(
            "SELECT revision,bundle,lesson,source,at FROM harness_history WHERE project=?1 ORDER BY revision DESC",
        )?;
        let rows = stmt.query_map(params![project], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let Ok((revision, raw, lesson, source, at)) = row else {
                continue;
            };
            let Ok(bundle) = serde_json::from_str::<HarnessBundle>(&raw) else {
                continue;
            };
            out.push((revision, bundle, lesson, source, at));
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    /// Restore `target_rev`'s bundle as the next revision.
    /// `None` when that snapshot or the live recipe is missing, or the live revision moved.
    pub fn rollback_harness(&self, project: &str, target_rev: i64) -> anyhow::Result<Option<i64>> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = self.db.query_row(
            "SELECT bundle FROM harness_history WHERE project=?1 AND revision=?2",
            params![project, target_rev],
            |r| r.get(0),
        ).optional()?;
        let Some(raw) = raw else { return Ok(None) };
        let bundle: HarnessBundle = serde_json::from_str(&raw)
            .with_context(|| format!("harness history {project}@{target_rev} is corrupt"))?;
        let Some((_instructions, _lesson, rev)) = self.recipe(project)? else { return Ok(None) };
        self.adopt_harness(project, rev, &bundle, &format!("rollback to {target_rev}"), "rollback")
    }

    /// Write the thread row, and blocks from index `from` on (`None`: row only).
    pub fn save(&mut self, m: &ThreadMeta, blocks: &[Block], from: Option<usize>) -> anyhow::Result<()> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
        self.save_at(m, blocks, from, now)
    }

    pub fn save_at(&mut self, m: &ThreadMeta, blocks: &[Block], from: Option<usize>, updated: u64) -> anyhow::Result<()> {
        let tx = self.db.transaction()?;
        let acp = match &m.kind {
            Kind::Acp { cmd, .. } => Some(serde_json::to_string(cmd)?),
            _ => None,
        };
        let ts = if updated > 0 {
            updated as i64
        } else {
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs() as i64
        };
        tx.execute(
            "INSERT OR REPLACE INTO threads(id,title,kind,acp_cmd,model,cwd,wt_branch,session,bili,updated,effort,spend,tokens,parent,lane,done,delegate,drive,prior,auto,orchestrate,python,native,standing,helper,folder,octopus,research)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,(SELECT id FROM folders WHERE id=?26),?27,?28)",
            params![
                m.id as i64,
                m.title,
                m.kind.name(),
                acp,
                m.model,
                m.cwd.to_string_lossy(),
                m.branch,
                m.session,
                m.bili as i64,
                ts,
                m.effort,
                m.spend,
                m.tokens as i64,
                m.parent.map(|p| p as i64),
                m.lane,
                if m.stopped { Some(2) } else { m.done.map(|d| d as i64) },
                m.delegate as i64,
                m.drive.as_ref().and_then(|d| serde_json::to_string(d).ok()),
                m.prior,
                m.auto as i64,
                m.orchestrate as i64,
                m.python as i64,
                m.native as i64,
                m.standing.as_ref().and_then(|d| serde_json::to_string(d).ok()),
                m.helper as i64,
                m.folder,
                if m.octopus.is_blank() { None } else { serde_json::to_string(&m.octopus).ok() },
                m.research as i64,
            ],
        )?;
        if let Some(from) = from {
            tx.execute("DELETE FROM blocks WHERE thread=?1 AND seq>=?2", params![m.id as i64, blocks.len() as i64])?;
            let mut ins = tx.prepare_cached("INSERT OR REPLACE INTO blocks VALUES (?1,?2,?3,?4,?5,?6)")?;
            for (i, b) in blocks.iter().enumerate().skip(from) {
                let (k, a, bb, c): (&str, &str, &str, String) = match b {
                    Block::User(t) => ("user", t, "", String::new()),
                    Block::Image(p) => ("image", p, "", String::new()),
                    Block::Assistant(t) => ("assistant", t, "", String::new()),
                    Block::Thinking(t) => ("thinking", t, "", String::new()),
                    Block::Notice(t) => ("notice", t, "", String::new()),
                    Block::Error(t) => ("error", t, "", String::new()),
                    Block::Tool { title, detail, state, output, .. } => {
                        let st = match state {
                            ToolState::Ok => "ok",
                            ToolState::Failed => "failed",
                            ToolState::Running => "failed",
                        };
                        ("tool", title, detail, format!("{st}\n{output}"))
                    }
                };
                ins.execute(params![m.id as i64, i as i64, k, a, bb, c])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete(&mut self, id: u64) -> anyhow::Result<()> {
        // The room and its lanes, with every block.
        self.db.execute("DELETE FROM blocks WHERE thread=?1 OR thread IN (SELECT id FROM threads WHERE parent=?1)", params![id as i64])?;
        self.db.execute("DELETE FROM threads WHERE id=?1 OR parent=?1", params![id as i64])?;
        Ok(())
    }

    /// Folder rooms plus the 40 most recent rooms, with their lanes (blocks load lazily).
    pub fn load(&self) -> anyhow::Result<Vec<(ThreadMeta, u64)>> {
        self.load_where(
            "SELECT id FROM (SELECT id FROM threads WHERE parent IS NULL AND COALESCE(archived,0)=0 ORDER BY updated DESC, id DESC LIMIT 40)
             UNION SELECT id FROM threads WHERE parent IS NULL AND COALESCE(archived,0)=0 AND folder IS NOT NULL",
            [],
        )
    }

    /// One room and its lanes (restoring it from the archive).
    pub fn load_room(&self, id: u64) -> anyhow::Result<Vec<(ThreadMeta, u64)>> {
        self.load_where("SELECT ?1", [id as i64])
    }

    /// Highest room id ever used (archived rooms included), so new ids never collide.
    pub fn max_id(&self) -> u64 {
        self.db.query_row("SELECT COALESCE(MAX(id),0) FROM threads", [], |r| r.get::<_, i64>(0)).unwrap_or(0).max(0) as u64
    }

    /// Archive or restore one row. A side chat archived on its own stays out
    /// when its room is restored; archiving a room does not mark its lanes.
    pub fn set_archived(&self, id: u64, on: bool) -> anyhow::Result<()> {
        self.db.execute("UPDATE threads SET archived=?2 WHERE id=?1", params![id as i64, on as i64])?;
        Ok(())
    }

    /// Parent room of a side chat, if this row is one.
    pub fn parent_of(&self, id: u64) -> Option<u64> {
        self.db
            .query_row("SELECT parent FROM threads WHERE id=?1", [id as i64], |r| r.get::<_, Option<i64>>(0))
            .ok()
            .flatten()
            .filter(|p| *p > 0)
            .map(|p| p as u64)
    }

    /// Archived rooms and side chats whose room is still open. Newest first: (id, title, agent, last changed).
    pub fn archived(&self) -> anyhow::Result<Vec<(u64, String, String, u64)>> {
        let mut q = self.db.prepare(
            "SELECT t.id,
                    CASE WHEN t.parent IS NULL THEN COALESCE(t.title,'')
                         ELSE COALESCE(t.title,'') || ' \u{00b7} ' || COALESCE(p.title,'room') END,
                    t.kind, t.updated
             FROM threads t
             LEFT JOIN threads p ON p.id = t.parent
             WHERE COALESCE(t.archived,0)=1
               AND (t.parent IS NULL OR COALESCE(p.archived,0)=0)
             ORDER BY t.updated DESC LIMIT 200",
        )?;
        let rows = q.query_map([], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, Option<String>>(1)?.unwrap_or_default(), r.get::<_, String>(2)?, r.get::<_, Option<i64>>(3)?.unwrap_or(0).max(0) as u64)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Archived rooms with their working directory and branch, for worktree matching.
    pub fn archived_worktrees(&self) -> anyhow::Result<Vec<(u64, String, String, PathBuf, Option<String>)>> {
        let mut q = self.db.prepare("SELECT id,title,kind,cwd,wt_branch FROM threads WHERE parent IS NULL AND archived=1 ORDER BY updated DESC")?;
        let rows = q.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)? as u64,
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                r.get::<_, String>(2)?,
                PathBuf::from(r.get::<_, Option<String>>(3)?.unwrap_or_default()),
                r.get::<_, Option<String>>(4)?,
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn load_where<P: rusqlite::Params>(&self, top: &str, p: P) -> anyhow::Result<Vec<(ThreadMeta, u64)>> {
        let mut q = self.db.prepare(&format!(
            "WITH top AS ({top})
             SELECT id,title,kind,acp_cmd,model,cwd,wt_branch,session,bili,updated,effort,spend,tokens,parent,lane,done,delegate,drive,prior,auto,orchestrate,python,native,standing,helper,folder,octopus,research
             FROM threads WHERE (id IN top OR parent IN top)
               AND NOT (parent IS NOT NULL AND COALESCE(archived,0)=1)
             ORDER BY updated DESC, id DESC"
        ))?;
        let mut out: Vec<(ThreadMeta, u64)> = q
            .query_map(p, |r| {
                let kind_s: String = r.get(2)?;
                let acp: Option<String> = r.get(3)?;
                let kind = match acp {
                    Some(j) => Kind::Acp { name: kind_s.clone(), cmd: serde_json::from_str(&j).unwrap_or_default() },
                    None => Kind::parse(&kind_s).unwrap_or(Kind::Claude),
                };
                Ok((ThreadMeta {
                    id: r.get::<_, i64>(0)? as u64,
                    title: r.get(1)?,
                    kind,
                    model: r.get(4)?,
                    cwd: PathBuf::from(r.get::<_, String>(5)?),
                    branch: r.get(6)?,
                    session: r.get(7)?,
                    bili: r.get::<_, i64>(8)? != 0,
                    effort: r.get(10)?,
                    spend: r.get::<_, Option<f64>>(11)?.unwrap_or(0.0),
                    tokens: r.get::<_, Option<i64>>(12)?.unwrap_or(0).max(0) as u64,
                    parent: r.get::<_, Option<i64>>(13)?.map(|p| p as u64),
                    lane: r.get(14)?,
                    done: r.get::<_, Option<i64>>(15)?.map(|d| d != 0),
                    stopped: r.get::<_, Option<i64>>(15)? == Some(2),
                    delegate: r.get::<_, Option<i64>>(16)?.is_none_or(|d| d != 0),
                    drive: r.get::<_, Option<String>>(17)?.and_then(|j| serde_json::from_str(&j).ok()),
                    prior: r.get::<_, Option<f64>>(18)?.unwrap_or(0.0),
                    auto: r.get::<_, Option<i64>>(19)?.is_some_and(|a| a != 0),
                    orchestrate: r.get::<_, Option<i64>>(20)?.is_some_and(|a| a != 0),
                    python: r.get::<_, Option<i64>>(21)?.is_some_and(|a| a != 0),
                    native: r.get::<_, Option<i64>>(22)?.is_some_and(|a| a != 0),
                    standing: r.get::<_, Option<String>>(23)?.and_then(|j| serde_json::from_str(&j).ok()),
                    helper: r.get::<_, Option<i64>>(24)?.is_some_and(|a| a != 0),
                    folder: r.get(25)?,
                    research: r.get::<_, i64>(27)? != 0,
                    octopus: r.get::<_, Option<String>>(26)?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
                }, r.get::<_, Option<i64>>(9)?.unwrap_or(0).max(0) as u64))
            })?
            .collect::<Result<_, _>>()?;
        out.reverse();
        Ok(out)
    }

    pub fn save_card(&self, c: &crate::standing::Card) -> anyhow::Result<i64> {
        let bullets = serde_json::to_string(&c.bullets)?;
        if c.id > 0 {
            self.db.execute(
                "UPDATE cards SET answer=?2, snooze=?3, delivered=?4 WHERE id=?1",
                params![c.id, c.answer, c.snooze, c.delivered as i64],
            )?;
            return Ok(c.id);
        }
        self.db.execute(
            "INSERT INTO cards(room,question,bullets,recommend,at,answer,snooze,delivered) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![c.room as i64, c.question, bullets, c.recommend, c.at, c.answer, c.snooze, c.delivered as i64],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    /// Cards still waiting on the person or on delivery (answered and delivered ones are history).
    pub fn cards(&self) -> anyhow::Result<Vec<crate::standing::Card>> {
        let mut q = self.db.prepare("SELECT id,room,question,bullets,recommend,at,answer,snooze,delivered FROM cards WHERE delivered=0 ORDER BY id")?;
        let out = q
            .query_map([], |r| {
                Ok(crate::standing::Card {
                    id: r.get(0)?,
                    room: r.get::<_, i64>(1)? as u64,
                    question: r.get(2)?,
                    bullets: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                    recommend: r.get(4)?,
                    at: r.get(5)?,
                    answer: r.get(6)?,
                    snooze: r.get(7)?,
                    delivered: r.get::<_, i64>(8)? != 0,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(out)
    }

    pub fn blocks(&self, id: u64) -> anyhow::Result<Vec<Block>> {
        let mut bq = self.db.prepare_cached("SELECT kind,a,b,c FROM blocks WHERE thread=?1 ORDER BY seq")?;
        let blocks = bq
                .query_map(params![id as i64], |r| {
                    let k: String = r.get(0)?;
                    let a: String = r.get(1)?;
                    let b: String = r.get(2)?;
                    let c: String = r.get(3)?;
                    Ok(match k.as_str() {
                        "user" => Block::User(a),
                        "image" => Block::Image(a),
                        "assistant" => Block::Assistant(a),
                        "thinking" => Block::Thinking(a),
                        "error" => Block::Error(a),
                        "tool" => {
                            let (st, output) = c.split_once('\n').unwrap_or((&c, ""));
                            Block::Tool {
                                id: String::new(),
                                title: a,
                                detail: b,
                                state: if st == "ok" { ToolState::Ok } else { ToolState::Failed },
                                output: output.to_string(),
                            }
                        }
                        _ => Block::Notice(a),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
        Ok(blocks)
    }

    /// Full-text substring search across active and archived room transcripts.
    #[cfg(test)]
    pub fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<SearchHit>> {
        self.search_excluding(query, &[], limit)
    }

    /// Substring search across persisted transcripts, skipping threads already searched in memory.
    #[cfg(test)]
    pub(crate) fn search_excluding(&self, query: &str, exclude_threads: &[u64], limit: usize) -> anyhow::Result<Vec<SearchHit>> {
        search_excluding_conn(&self.db, query, exclude_threads, limit)
    }

    /// Open a read-only connection to `path` and run transcript search off the UI thread.
    pub(crate) fn search_at(path: &Path, query: &str, exclude_threads: &[u64], limit: usize) -> anyhow::Result<Vec<SearchHit>> {
        if path == Path::new(":memory:") {
            return Ok(Vec::new());
        }
        let db = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let _ = db.busy_timeout(std::time::Duration::from_millis(250));
        search_excluding_conn(&db, query, exclude_threads, limit)
    }
}

fn search_excluding_conn(db: &Connection, query: &str, exclude_threads: &[u64], limit: usize) -> anyhow::Result<Vec<SearchHit>> {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let pattern = format!("%{}%", escape_like(q));
        let use_sql_exclude = !exclude_threads.is_empty() && exclude_threads.len() <= 500;
        let exclude_set: HashSet<u64> = if use_sql_exclude {
            HashSet::new()
        } else {
            exclude_threads.iter().copied().collect()
        };
        let mut sql = String::from(
            "SELECT
                b.thread,
                b.seq,
                COALESCE(b.kind, ''),
                COALESCE(b.a, ''),
                COALESCE(b.b, ''),
                COALESCE(b.c, ''),
                COALESCE(t.title, ''),
                COALESCE(t.kind, 'claude'),
                (COALESCE(t.archived, 0) != 0 OR COALESCE(p.archived, 0) != 0) AS is_archived,
                t.parent,
                t.lane,
                p.title,
                COALESCE(t.updated, 0)
             FROM blocks b
             JOIN threads t ON t.id = b.thread
             LEFT JOIN threads p ON p.id = t.parent
             WHERE (
                COALESCE(b.a, '') LIKE ?1 ESCAPE '\\'
                OR COALESCE(b.b, '') LIKE ?1 ESCAPE '\\'
                OR (
                    CASE
                        WHEN b.kind = 'tool' AND instr(COALESCE(b.c, ''), char(10)) > 0
                        THEN substr(b.c, instr(b.c, char(10)) + 1)
                        ELSE COALESCE(b.c, '')
                    END
                ) LIKE ?1 ESCAPE '\\'
             )",
        );
        let mut bind: Vec<Value> = vec![Value::Text(pattern)];
        if use_sql_exclude {
            sql.push_str(" AND b.thread NOT IN (");
            for (idx, id) in exclude_threads.iter().enumerate() {
                if idx > 0 {
                    sql.push(',');
                }
                sql.push('?');
                bind.push(Value::Integer(*id as i64));
            }
            sql.push(')');
        }
        let sql_limit = if exclude_set.is_empty() { limit } else { limit.saturating_add(exclude_set.len().saturating_mul(8)) };
        sql.push_str(" ORDER BY is_archived ASC, COALESCE(t.updated, 0) DESC, b.seq DESC LIMIT ?");
        bind.push(Value::Integer(sql_limit as i64));

        let mut stmt = db.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(bind), |r| {
            let thread_id = r.get::<_, i64>(0)?.max(0) as u64;
            let seq = r.get::<_, i64>(1)?.max(0) as usize;
            let block_kind: String = r.get(2)?;
            let a: String = r.get(3)?;
            let b: String = r.get(4)?;
            let c: String = r.get(5)?;
            let title: String = r.get(6)?;
            let kind: String = r.get(7)?;
            let archived = r.get::<_, i64>(8)? != 0;
            let parent = r.get::<_, Option<i64>>(9)?.map(|id| id.max(0) as u64);
            let lane: Option<String> = r.get(10)?;
            let parent_title: Option<String> = r.get(11)?;
            let updated = r.get::<_, i64>(12)?.max(0) as u64;
            let output = if block_kind == "tool" {
                c.split_once('\n').map_or(c.as_str(), |(_, out)| out)
            } else {
                c.as_str()
            };
            let snippet = block_snippet(&block_kind, &a, &b, output, q);
            Ok(SearchHit {
                thread_id,
                seq,
                block_kind,
                title,
                kind,
                archived,
                parent,
                lane,
                parent_title,
                snippet,
                updated,
            })
        })?;
        let mut hits = Vec::new();
        for row in rows {
            let hit = row?;
            if exclude_set.contains(&hit.thread_id) {
                continue;
            }
            hits.push(hit);
            if hits.len() >= limit {
                break;
            }
        }
        Ok(hits)
}

fn escape_like(q: &str) -> String {
    let mut out = String::with_capacity(q.len() + 4);
    for c in q.chars() {
        match c {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

pub(crate) fn contains_ci(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if hay.is_ascii() && needle.is_ascii() {
        let h = hay.as_bytes();
        let n = needle.as_bytes();
        return h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    hay.to_lowercase().contains(&needle.to_lowercase())
}

fn matching_line<'a>(text: &'a str, query: &str) -> Option<&'a str> {
    text.lines().find(|l| contains_ci(l, query))
}

/// Build a single-line preview snippet centered around the matching text.
pub(crate) fn make_snippet(text: &str, query: &str, max_chars: usize) -> String {
    let q = query.trim();
    let bounded: String;
    let src = if text.len() > 4096 {
        // Keep snippet construction O(1) even on large tool outputs.
        let mut take = String::new();
        for c in text.chars().take(2048) {
            take.push(c);
        }
        bounded = take;
        bounded.as_str()
    } else {
        text
    };
    let mut clean = String::with_capacity(src.len().min(512));
    let mut prev_space = true;
    for ch in src.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                clean.push(' ');
                prev_space = true;
            }
        } else {
            clean.push(ch);
            prev_space = false;
        }
    }
    let clean = clean.trim_end();
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() <= max_chars {
        return clean.to_string();
    }
    let q_low: Vec<char> = q.to_lowercase().chars().collect();
    let hit_pos = if q_low.is_empty() {
        None
    } else {
        (0..chars.len()).find(|&i| {
            let mut qi = 0usize;
            for &c in &chars[i..] {
                for lc in c.to_lowercase() {
                    if qi >= q_low.len() || lc != q_low[qi] {
                        return false;
                    }
                    qi += 1;
                }
                if qi == q_low.len() {
                    return true;
                }
            }
            false
        })
    };
    let start = match hit_pos {
        Some(pos) if pos > max_chars / 3 => {
            let mut s = pos.saturating_sub(max_chars / 3);
            if s + max_chars > chars.len() {
                s = chars.len().saturating_sub(max_chars);
            }
            s
        }
        _ => 0,
    };
    let end = (start + max_chars).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}

pub(crate) fn block_snippet(kind: &str, a: &str, b: &str, output: &str, query: &str) -> String {
    let q = query.trim();
    if kind == "tool" {
        if contains_ci(output, q) {
            let line = matching_line(output, q).unwrap_or(output);
            let sn = make_snippet(line, q, 64);
            return if a.is_empty() { sn } else { format!("{a}: {sn}") };
        }
        if contains_ci(b, q) {
            let line = matching_line(b, q).unwrap_or(b);
            let sn = make_snippet(line, q, 64);
            return if a.is_empty() { sn } else { format!("{a} {sn}") };
        }
        let line = matching_line(a, q).unwrap_or(a);
        return make_snippet(line, q, 72);
    }
    let text = if contains_ci(a, q) {
        a
    } else if contains_ci(b, q) {
        b
    } else {
        output
    };
    let line = matching_line(text, q).unwrap_or(text);
    make_snippet(line, q, 72)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipe_updates_require_the_observed_revision() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("recipes.db")).unwrap();
        assert!(store.adopt_recipe("alpha", 0, "A", "one").unwrap());
        assert!(!store.adopt_recipe("alpha", 0, "B", "stale").unwrap());
        assert!(store.adopt_recipe("alpha", 1, "A", "two").unwrap());
        assert!(!store.adopt_recipe("alpha", 1, "B", "old evidence").unwrap());
        assert_eq!(store.recipe("alpha").unwrap(), Some(("A".into(), "two".into(), 2)));
        assert_eq!(store.recipe("beta").unwrap(), None);
    }

    fn sample_bundle(instructions: &str) -> HarnessBundle {
        HarnessBundle {
            instructions: instructions.into(),
            tool_guidance: "prefer rg".into(),
            guardrails: "no force push".into(),
            subagent_policy: "one worker".into(),
            skills_index: "review: check diffs".into(),
            meta_prompt: "be brief".into(),
            lessons: vec![LessonEntry {
                revision: 1,
                task: "fix tests".into(),
                verdict: "ADOPT".into(),
                lesson: "run cargo test".into(),
                score: Some(0.75),
                at: 42,
            }],
            procedures: Vec::new(),
        }
    }

    #[test]
    fn legacy_plaintext_recipe_loads_as_harness_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("legacy.db")).unwrap();
        assert!(store.adopt_recipe("alpha", 0, "be careful with tools", "learned").unwrap());
        let (bundle, rev) = store.load_harness("alpha").unwrap().unwrap();
        assert_eq!(rev, 1);
        assert_eq!(bundle.instructions, "be careful with tools");
        assert_eq!(bundle.tool_guidance, "");
        assert_eq!(bundle.guardrails, "");
        assert_eq!(bundle.subagent_policy, "");
        assert_eq!(bundle.skills_index, "");
        assert_eq!(bundle.meta_prompt, "");
        assert!(bundle.lessons.is_empty());
        assert_eq!(store.recipe("alpha").unwrap(), Some(("be careful with tools".into(), "learned".into(), 1)));
        assert!(store.adopt_recipe("brace", 0, "{not really json", "x").unwrap());
        assert_eq!(store.load_harness("brace").unwrap().unwrap().0.instructions, "{not really json");
        assert!(store.adopt_recipe("obj", 0, "{\"note\":\"hi\"}", "x").unwrap());
        let (obj, _) = store.load_harness("obj").unwrap().unwrap();
        assert_eq!(obj.instructions, "{\"note\":\"hi\"}");
        assert_eq!(obj.tool_guidance, "");
        assert_eq!(store.load_harness("missing").unwrap(), None);
        let v: i64 = rusqlite::Connection::open(store.path()).unwrap().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 14);
    }

    #[test]
    fn harness_adopt_is_optimistic_and_keeps_history() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("harness.db")).unwrap();
        let first = sample_bundle("one");
        assert_eq!(store.adopt_harness("p", 0, &first, "l1", "reflect").unwrap(), Some(1));
        assert_eq!(store.adopt_harness("p", 0, &sample_bundle("nope"), "stale", "reflect").unwrap(), None);
        let second = sample_bundle("two");
        assert_eq!(store.adopt_harness("p", 1, &second, "l2", "reflect").unwrap(), Some(2));
        assert_eq!(store.adopt_harness("p", 1, &sample_bundle("old"), "old evidence", "reflect").unwrap(), None);

        let (loaded, rev) = store.load_harness("p").unwrap().unwrap();
        assert_eq!(rev, 2);
        assert_eq!(loaded, second);
        let (raw, lesson, recipe_rev) = store.recipe("p").unwrap().unwrap();
        assert_eq!(recipe_rev, 2);
        assert_eq!(lesson, "l2");
        assert_eq!(raw, serde_json::to_string(&second).unwrap());

        let history = store.harness_history("p", 10).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].0, 2);
        assert_eq!(history[0].1, second);
        assert_eq!(history[0].2, "l2");
        assert_eq!(history[0].3, "reflect");
        assert!(history[0].4 > 0);
        assert_eq!(history[1].0, 1);
        assert_eq!(history[1].1.instructions, "one");
        assert_eq!(store.harness_history("p", 1).unwrap().len(), 1);
        assert_eq!(store.harness_history("p", 1).unwrap()[0].0, 2);
        assert!(store.harness_history("other", 10).unwrap().is_empty());
    }

    #[test]
    fn harness_rollback_restores_target_bundle_as_new_revision() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("rollback.db")).unwrap();
        let v1 = sample_bundle("A");
        let mut v2 = sample_bundle("B");
        v2.tool_guidance = "different".into();
        assert_eq!(store.adopt_harness("p", 0, &v1, "first", "reflect").unwrap(), Some(1));
        assert_eq!(store.adopt_harness("p", 1, &v2, "second", "reflect").unwrap(), Some(2));
        assert_eq!(store.rollback_harness("p", 99).unwrap(), None);
        assert_eq!(store.load_harness("p").unwrap().unwrap().0.instructions, "B");
        assert_eq!(store.rollback_harness("p", 1).unwrap(), Some(3));
        let (loaded, rev) = store.load_harness("p").unwrap().unwrap();
        assert_eq!(rev, 3);
        assert_eq!(loaded, v1);
        let history = store.harness_history("p", 10).unwrap();
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].0, 3);
        assert_eq!(history[0].1, v1);
        assert_eq!(history[0].2, "rollback to 1");
        assert_eq!(history[0].3, "rollback");
        assert_eq!(store.rollback_harness("missing", 1).unwrap(), None);
    }

    #[test]
    fn adopt_harness_enforces_component_and_lesson_caps() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("capped.db")).unwrap();

        // Include multi-byte UTF-8 characters crossing the byte limit boundary.
        let giant_utf8 = "é".repeat(MAX_COMPONENT_BYTES);
        let lessons: Vec<LessonEntry> = (1..=45)
            .map(|i| LessonEntry {
                revision: i,
                task: format!("task {i}"),
                verdict: "ADOPT".into(),
                lesson: format!("lesson {i}: {}", "x".repeat(MAX_COMPONENT_BYTES + 200)),
                score: Some(1.0),
                at: i,
            })
            .collect();
        let big = HarnessBundle {
            instructions: giant_utf8.clone(),
            tool_guidance: giant_utf8.clone(),
            guardrails: giant_utf8.clone(),
            subagent_policy: giant_utf8.clone(),
            skills_index: giant_utf8.clone(),
            meta_prompt: giant_utf8,
            lessons,
            procedures: Vec::new(),
        };

        assert_eq!(store.adopt_harness("p", 0, &big, &"y".repeat(MAX_COMPONENT_BYTES + 500), "evolve").unwrap(), Some(1));
        let (loaded, rev) = store.load_harness("p").unwrap().unwrap();
        assert_eq!(rev, 1);
        for field in [
            &loaded.instructions,
            &loaded.tool_guidance,
            &loaded.guardrails,
            &loaded.subagent_policy,
            &loaded.skills_index,
            &loaded.meta_prompt,
        ] {
            assert!(field.len() <= MAX_COMPONENT_BYTES);
            assert!(field.len() >= MAX_COMPONENT_BYTES - 2);
        }
        assert_eq!(loaded.lessons.len(), MAX_LESSONS);
        // Oldest 13 dropped; newest 32 (14..=45) retained in order.
        assert_eq!(loaded.lessons.first().unwrap().revision, 14);
        assert_eq!(loaded.lessons.last().unwrap().revision, 45);
        assert_eq!(loaded.lessons.last().unwrap().lesson.len(), MAX_COMPONENT_BYTES);

        let (_, stored_lesson, _) = store.recipe("p").unwrap().unwrap();
        assert_eq!(stored_lesson.len(), MAX_COMPONENT_BYTES);
    }

    #[test]
    fn harness_history_skips_corrupt_json_rows() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("corrupt_history.db")).unwrap();

        let v1 = sample_bundle("rev one");
        let v4 = sample_bundle("rev four");
        assert_eq!(store.adopt_harness("p", 0, &v1, "l1", "compare").unwrap(), Some(1));

        // Inject corrupt JSON and wrong-schema JSON rows directly into harness_history.
        let conn = rusqlite::Connection::open(store.path()).unwrap();
        conn.execute(
            "INSERT INTO harness_history(project,revision,bundle,lesson,source,at) VALUES (?1,?2,?3,?4,?5,?6)",
            params!["p", 2, "{not valid json", "l2", "evolve", 100],
        ).unwrap();
        conn.execute(
            "INSERT INTO harness_history(project,revision,bundle,lesson,source,at) VALUES (?1,?2,?3,?4,?5,?6)",
            params!["p", 3, r#"{"instructions": 12345}"#, "l3", "evolve", 101],
        ).unwrap();
        conn.execute(
            "UPDATE recipes SET revision=3 WHERE project=?1",
            params!["p"],
        ).unwrap();
        assert_eq!(store.adopt_harness("p", 3, &v4, "l4", "compare").unwrap(), Some(4));

        let history = store.harness_history("p", 10).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].0, 4);
        assert_eq!(history[0].1, v4);
        assert_eq!(history[1].0, 1);
        assert_eq!(history[1].1, v1);

        // Limit still returns up to `limit` valid rows even when corrupt rows appear between them.
        let limited = store.harness_history("p", 2).unwrap();
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0].0, 4);
        assert_eq!(limited[1].0, 1);
        assert!(store.harness_history("p", 0).unwrap().is_empty());
    }

    #[test]
    fn archived_worktrees_returns_cwd_and_branch() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::at(dir.path().join("arch.db")).unwrap();
        let wt_dir = dir.path().join("wt-archived");
        let m = ThreadMeta {
            id: 11,
            title: "old room".into(),
            kind: Kind::Claude,
            model: None,
            cwd: wt_dir.clone(),
            branch: Some("kiln/t11".into()),
            session: None,
            bili: false,
            effort: None,
            spend: 0.0,
            prior: 0.0,
            tokens: 0,
            parent: None,
            lane: None,
            done: None,
            stopped: false,
            delegate: true,
            auto: false,
            orchestrate: false,
            python: false,
            native: false,
            research: false,
            drive: None,
            standing: None,
            helper: false,
            folder: None,
            octopus: Default::default(),
        };
        store.save(&m, &[], None).unwrap();
        assert!(store.archived_worktrees().unwrap().is_empty());
        store.set_archived(11, true).unwrap();
        let rows = store.archived_worktrees().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, 11);
        assert_eq!(rows[0].1, "old room");
        assert_eq!(rows[0].3, wt_dir);
        assert_eq!(rows[0].4.as_deref(), Some("kiln/t11"));
    }

    #[test]
    fn archived_worktrees_returns_all_beyond_200() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::at(dir.path().join("arch_many.db")).unwrap();
        for i in 1..=215u64 {
            let m = ThreadMeta {
                id: i,
                title: format!("room {i}"),
                kind: Kind::Claude,
                model: None,
                cwd: dir.path().join(format!("wt-{i}")),
                branch: Some(format!("kiln/t{i}")),
                session: None,
                bili: false,
                effort: None,
                spend: 0.0,
                prior: 0.0,
                tokens: 0,
                parent: None,
                lane: None,
                done: None,
                stopped: false,
                delegate: true,
                auto: false,
                orchestrate: false,
                python: false,
                native: false,
                research: false,
                drive: None,
                standing: None,
                helper: false,
                folder: None,
                octopus: Default::default(),
            };
            store.save(&m, &[], None).unwrap();
            store.set_archived(i, true).unwrap();
        }
        let rows = store.archived_worktrees().unwrap();
        assert_eq!(rows.len(), 215);
        assert!(rows.iter().any(|(id, _, _, _, br)| *id == 1 && br.as_deref() == Some("kiln/t1")));
        assert!(rows.iter().any(|(id, _, _, _, br)| *id == 215 && br.as_deref() == Some("kiln/t215")));
    }

    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join(format!("kiln-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Store::at(dir.join("t.db")).unwrap();
        let mut m = ThreadMeta {
            id: 7,
            title: "fix auth".into(),
            kind: Kind::Codex,
            model: Some("gpt-5".into()),
            cwd: dir.clone(),
            branch: Some("kiln/fix".into()),
            session: Some("abc".into()),
            bili: true,
            effort: Some("high".into()),
            spend: 0.25,
            prior: 0.0,
            tokens: 1234,
            parent: None,
            lane: None,
            done: None,
            stopped: false,
            delegate: false,
            auto: true,
            orchestrate: true,
            python: true,
            native: false,
            research: false,
            standing: Some(crate::standing::Standing::new("watch CI".into(), 1800, 5)),
            helper: true,
            folder: None,
            octopus: Default::default(),
            drive: crate::drive::parse_goal("x3 green build check: true").ok(),
        };
        m.octopus.on = true;
        m.octopus.goals.push(crate::octopus::Rec { id: "g1".into(), text: "ship the diff".into(), detail: String::new(), done: false });
        let blocks = vec![
            Block::User("hi".into()),
            Block::Tool { id: "x".into(), title: "run".into(), detail: "ls".into(), state: ToolState::Ok, output: "a\nb".into() },
        ];
        s.save(&m, &blocks, Some(0)).unwrap();
        let got = s.load().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0.title, "fix auth");
        assert!(got[0].0.bili);
        assert!(got[0].0.orchestrate);
        assert!(got[0].0.python);
        assert!(!got[0].0.delegate);
        assert!(got[0].0.auto);
        assert_eq!(got[0].0.drive, m.drive);
        assert_eq!(got[0].0.standing, m.standing);
        assert!(got[0].0.helper);
        assert!(got[0].0.octopus.on);
        assert_eq!(got[0].0.octopus.goals[0].text, "ship the diff");
        // Cards: saved, answered, and gone from the open list once delivered.
        let mut c = crate::standing::Card { id: 0, room: 7, question: "merge?".into(), bullets: vec!["green".into()], recommend: "yes".into(), at: 9, answer: None, snooze: None, delivered: false };
        c.id = s.save_card(&c).unwrap();
        assert!(c.id > 0);
        assert_eq!(s.cards().unwrap(), vec![c.clone()]);
        c.answer = Some("yes".into());
        c.delivered = true;
        s.save_card(&c).unwrap();
        assert!(s.cards().unwrap().is_empty());
        assert_eq!(got[0].0.effort.as_deref(), Some("high"));
        assert_eq!((got[0].0.spend, got[0].0.tokens), (0.25, 1234));
        let b = s.blocks(7).unwrap();
        assert!(matches!(&b[1], Block::Tool { output, .. } if output == "a\nb"));
        // Incremental: rewrite from index 1, shrink to one block, row-only save keeps blocks.
        s.save(&m, &blocks[..1], Some(1)).unwrap();
        assert_eq!(s.blocks(7).unwrap().len(), 1);
        s.save(&m, &[], None).unwrap();
        assert_eq!(s.blocks(7).unwrap().len(), 1);
        // A tool finishing and an assistant reply growing, saved from the first changed block.
        let mut live = vec![
            Block::User("go".into()),
            Block::Tool { id: "t".into(), title: "read".into(), detail: "a.rs".into(), state: ToolState::Running, output: String::new() },
            Block::Assistant("par".into()),
        ];
        s.save(&m, &live, Some(0)).unwrap();
        live[1] = Block::Tool { id: "t".into(), title: "read".into(), detail: "a.rs".into(), state: ToolState::Ok, output: "ok".into() };
        live[2] = Block::Assistant("partial and then the rest".into());
        s.save(&m, &live, Some(1)).unwrap();
        let b = s.blocks(7).unwrap();
        assert_eq!(b.len(), 3);
        assert!(matches!(&b[1], Block::Tool { state: ToolState::Ok, output, .. } if output == "ok"));
        assert!(matches!(&b[2], Block::Assistant(t) if t == "partial and then the rest"));
        live.pop();
        s.save(&m, &live, Some(live.len())).unwrap();
        assert_eq!(s.blocks(7).unwrap().len(), 2);
        std::fs::remove_dir_all(dir).ok();
    }

    fn test_meta(id: u64, title: &str, parent: Option<u64>, lane: Option<&str>) -> ThreadMeta {
        ThreadMeta {
            id,
            title: title.into(),
            kind: Kind::Claude,
            model: None,
            cwd: PathBuf::from("/tmp"),
            branch: None,
            session: None,
            bili: false,
            effort: None,
            spend: 0.0,
            prior: 0.0,
            tokens: 0,
            parent,
            lane: lane.map(str::to_string),
            done: None,
            stopped: false,
            delegate: true,
            auto: false,
            orchestrate: false,
            python: false,
            native: false,
            research: false,
            drive: None,
            standing: None,
            helper: false,
            folder: None,
            octopus: Default::default(),
        }
    }

    #[test]
    fn search_active_archived_lanes_and_like_escaping() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::at(dir.path().join("search.db")).unwrap();

        let active = test_meta(1, "Auth Fix", None, None);
        let active_blocks = vec![
            Block::User("Check 100% coverage and snake_case".into()),
            Block::Tool {
                id: "t1".into(),
                title: "Bash".into(),
                detail: "cargo test foo_bar".into(),
                state: ToolState::Failed,
                output: "line one\nassertion failed at C:\\src\\auth.rs".into(),
            },
            Block::Tool {
                id: "t2".into(),
                title: "Read".into(),
                detail: "src/lib.rs".into(),
                state: ToolState::Ok,
                output: String::new(),
            },
            Block::Assistant("Updated oauth session refresh".into()),
        ];
        s.save(&active, &active_blocks, Some(0)).unwrap();

        let archived_room = test_meta(2, "Old Migration", None, None);
        let archived_blocks = vec![
            Block::User("migrate database".into()),
            Block::Assistant("Finished 1000 rows and snakeXcase".into()),
        ];
        s.save(&archived_room, &archived_blocks, Some(0)).unwrap();
        s.set_archived(2, true).unwrap();

        // Lane hanging off archived room 2 inherits its archived state.
        let archived_lane = test_meta(3, "Research lane", Some(2), Some("task-1"));
        let lane_blocks = vec![
            Block::Thinking("Inspecting oauth fallback path".into()),
        ];
        s.save(&archived_lane, &lane_blocks, Some(0)).unwrap();

        // Active side chat lane off active room 1.
        let active_lane = test_meta(4, "Side Chat", Some(1), None);
        let side_blocks = vec![
            Block::Assistant("Consider oauth PKCE flow".into()),
        ];
        s.save(&active_lane, &side_blocks, Some(0)).unwrap();

        // Empty / whitespace queries return nothing.
        assert!(s.search("", 20).unwrap().is_empty());
        assert!(s.search("   ", 20).unwrap().is_empty());

        // Case-insensitive search across active room, active lane, and archived lane.
        let hits = s.search("OAUTH", 20).unwrap();
        assert_eq!(hits.len(), 3);
        let active_hits: Vec<&SearchHit> = hits.iter().filter(|h| !h.archived).collect();
        let arch_hits: Vec<&SearchHit> = hits.iter().filter(|h| h.archived).collect();
        assert_eq!(active_hits.len(), 2);
        assert_eq!(arch_hits.len(), 1);
        assert_eq!(arch_hits[0].thread_id, 3);
        assert_eq!(arch_hits[0].parent, Some(2));
        assert_eq!(arch_hits[0].lane.as_deref(), Some("task-1"));
        assert_eq!(arch_hits[0].parent_title.as_deref(), Some("Old Migration"));
        assert!(arch_hits[0].snippet.contains("oauth"));

        // Escaping `%` must NOT match `1000`.
        let pct = s.search("100%", 20).unwrap();
        assert_eq!(pct.len(), 1);
        assert_eq!(pct[0].thread_id, 1);
        assert_eq!(pct[0].seq, 0);

        // Escaping `_` must NOT match `snakeXcase`.
        let under = s.search("snake_case", 20).unwrap();
        assert_eq!(under.len(), 1);
        assert_eq!(under[0].thread_id, 1);

        // Escaping `\` matches literal backslash in tool output.
        let slash = s.search("C:\\src\\auth.rs", 20).unwrap();
        assert_eq!(slash.len(), 1);
        assert_eq!(slash[0].thread_id, 1);
        assert_eq!(slash[0].seq, 1);
        assert!(slash[0].snippet.contains("Bash:"));

        // Tool status prefix ("ok"/"failed") in `c` must NOT cause false matches.
        let status = s.search("failed", 20).unwrap();
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].seq, 1);
        assert!(s.search("ok", 20).unwrap().is_empty());

        // Archived top-level room hit returns archived=true.
        let mig = s.search("migrate", 20).unwrap();
        assert_eq!(mig.len(), 1);
        assert_eq!(mig[0].thread_id, 2);
        assert!(mig[0].archived);
        assert_eq!(mig[0].title, "Old Migration");

        // Limit and exclusion work.
        assert_eq!(s.search("oauth", 2).unwrap().len(), 2);
        let excl = s.search_excluding("oauth", &[1, 4], 20).unwrap();
        assert_eq!(excl.len(), 1);
        assert_eq!(excl[0].thread_id, 3);
    }

    #[test]
    fn folder_migration_preserves_legacy_room_and_archived_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kiln.db");
        let mut store = Store::at(path.clone()).unwrap();
        let mut meta = test_meta(1, "Existing chat", None, None);
        meta.cwd = dir.path().to_path_buf();
        store.save_at(&meta, &[Block::User("keep this".into())], Some(0), 100).unwrap();
        store.db.execute_batch(
            "DROP INDEX threads_folder; ALTER TABLE threads DROP COLUMN folder;
             DROP TABLE folders; ALTER TABLE threads DROP COLUMN research; PRAGMA user_version = 11;",
        ).unwrap();
        drop(store);

        let store = Store::at(path.clone()).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded[0].0.folder, None);
        assert!(!loaded[0].0.research);
        assert_eq!(loaded[0].1, 100);
        let id = store.add_folder("Final project", Some(&meta.cwd)).unwrap();
        let mut folder = store.folders().unwrap().pop().unwrap();
        folder.name = "Capstone".into();
        folder.collapsed = true;
        store.update_folder(&folder).unwrap();
        store.set_room_folder(meta.id, Some(id)).unwrap();
        assert_eq!(store.load().unwrap()[0].1, 100);
        store.set_archived(meta.id, true).unwrap();
        drop(store);

        let mut store = Store::at(path).unwrap();
        assert_eq!(store.folders().unwrap(), vec![folder]);
        assert_eq!(store.load_room(meta.id).unwrap()[0].0.folder, Some(id));
        assert_eq!(store.load_room(meta.id).unwrap()[0].0.cwd, meta.cwd);
        assert!(store.load().unwrap().is_empty());
        store.remove_folder(id).unwrap();
        assert!(store.folders().unwrap().is_empty());
        assert_eq!(store.archived().unwrap()[0].0, meta.id);
        assert_eq!(store.load_room(meta.id).unwrap()[0].0.folder, None);
        assert!(matches!(&store.blocks(meta.id).unwrap()[..], [Block::User(s)] if s == "keep this"));
    }

    #[test]
    fn grouped_room_and_its_lanes_stay_visible_beyond_recent_room_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::at(dir.path().join("kiln.db")).unwrap();
        let folder = store.add_folder("Old work", None).unwrap();
        for id in 1..=43 {
            store.save_at(&test_meta(id, "Chat", None, None), &[], None, id).unwrap();
        }
        store.set_room_folder(1, Some(folder)).unwrap();
        store.save_at(&test_meta(44, "Side chat", Some(1), None), &[], None, 44).unwrap();

        let saved = store.load().unwrap();
        assert_eq!(saved.len(), 42);
        assert_eq!(saved[0].0.id, 1);
        assert_eq!(saved[0].0.folder, Some(folder));
        assert_eq!(saved.last().unwrap().0.parent, Some(1));
        assert!(!saved.iter().any(|(m, _)| m.id == 2));
    }

    #[test]
    fn project_contains_matches_linked_worktrees_only_for_repo_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let repo = root.join("app");
        let sub = repo.join("sub");
        let wt = root.join("worktrees/t1");
        let wt_sub = wt.join("src");
        let other = root.join("other");
        std::fs::create_dir_all(repo.join(".git/worktrees/t1")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&wt_sub).unwrap();
        std::fs::create_dir_all(other.join(".git")).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", repo.join(".git/worktrees/t1").display())).unwrap();

        assert!(project_contains(&repo, &wt));
        assert!(project_contains(&repo, &wt_sub));
        assert!(!project_contains(&sub, &wt));
        assert!(!project_contains(&other, &wt));
    }

    #[test]
    fn save_at_preserves_distinct_timestamps_and_orders_oldest_to_newest() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::at(dir.path().join("kiln.db")).unwrap();
        s.save_at(&test_meta(1, "Oldest", None, None), &[], None, 1_700_000_100).unwrap();
        s.save_at(&test_meta(2, "Newest", None, None), &[], None, 1_700_000_900).unwrap();
        s.save_at(&test_meta(3, "Middle", None, None), &[], None, 1_700_000_500).unwrap();

        let loaded = s.load().unwrap();
        let ids_and_ts: Vec<(u64, u64)> = loaded.into_iter().map(|(m, ts)| (m.id, ts)).collect();
        assert_eq!(ids_and_ts, vec![(1, 1_700_000_100), (3, 1_700_000_500), (2, 1_700_000_900)]);
    }
    #[test]
    fn witnessed_command_is_kept_scored_and_retired() {
        let mut bundle = HarnessBundle::default();
        assert!(bundle.note_commands(&[("cargo test -q".into(), true)]).is_none());

        let created = bundle
            .note_commands(&[("cargo test -q".into(), false), ("cargo  test   -q".into(), true)])
            .unwrap();
        assert!(created.prompt_changed);
        assert!(created.lesson.contains("failed, then passed"));
        assert_eq!(bundle.procedures.len(), 1);
        assert_eq!(bundle.procedures[0].witness, "cargo test -q");
        assert_eq!(bundle.procedures[0].passes, 1);
        let prompt = bundle.procedure_prompt().unwrap();
        assert!(prompt.contains("cargo test -q") && prompt.contains("passes 1"), "{prompt}");

        let once = bundle.note_commands(&[("cargo test -q".into(), false)]).unwrap();
        assert!(!once.prompt_changed);
        assert_eq!(bundle.procedures[0].fails, 1);
        assert!(!bundle.procedures[0].retired);

        let twice = bundle.note_commands(&[("cargo test -q".into(), false)]).unwrap();
        assert!(twice.prompt_changed && bundle.procedures[0].retired);
        assert!(bundle.procedure_prompt().is_none());

        let back = bundle
            .note_commands(&[("cargo test -q".into(), false), ("cargo test -q".into(), true)])
            .unwrap();
        assert!(back.prompt_changed);
        assert!(!bundle.procedures[0].retired);
        assert_eq!(bundle.procedures[0].fails, 0);
        assert_eq!(bundle.procedures[0].passes, 2);

        let goal = bundle.note_goal("ship the crate", "kiln --version", true).unwrap();
        assert!(goal.prompt_changed);
        assert!(bundle.procedures.iter().any(|p| p.witness == "kiln --version" && p.action.contains("keep going")));
        assert!(bundle.note_goal("ship", "kiln --version", false).unwrap().lesson.contains("failed once"));
        assert!(bundle.note_goal("nope", "false", false).is_none());
    }
}
