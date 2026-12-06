//! What your agents have used, read from the agents' own logs.
//!
//! Every agent CLI keeps a local log of its turns, including the ones you ran
//! outside kiln (plain `claude`, Zeron, an editor). This indexes those logs
//! incrementally into `usage.db` (path, size, byte offset per file) and keeps
//! one aggregate row per (day, project, agent, origin, model).
//!
//! Dollar figures are API-equivalent: what the tokens would cost at list
//! price. A subscription is not billed per token.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

/// One aggregate row. `day` is days since 1970-01-01 in local time.
#[derive(Clone, Debug, Default)]
pub struct Row {
    pub day: i64,
    pub project: String,
    pub agent: String,
    pub origin: String,
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cread: u64,
    pub cwrite: u64,
    pub cost: f64,
}

/// $/MTok: input, output, cache write 5m, cache write 1h, cache read.
/// Claude list prices; checked against `total_cost_usd` from a live turn.
fn claude_price(model: &str) -> Option<[f64; 5]> {
    let m = model.trim_start_matches("claude-");
    let p = |i: f64, o: f64, r: f64| [i, o, i * 1.25, i * 2.0, r];
    Some(match () {
        _ if m.starts_with("fable-5-2") || m.starts_with("mythos-5-2") => p(8.0, 40.0, 0.20),
        _ if m.starts_with("fable-5-1") || m.starts_with("mythos-5-1") => p(10.0, 50.0, 0.25),
        _ if m.starts_with("fable-5") || m.starts_with("mythos-5") => p(10.0, 50.0, 1.0),
        _ if m.starts_with("opus-5-5") => p(4.0, 20.0, 0.20),
        _ if m.starts_with("opus-5") || m.starts_with("opus-4-8") || m.starts_with("opus-4-7")
            || m.starts_with("opus-4-6") || m.starts_with("opus-4-5") => p(5.0, 25.0, 0.50),
        _ if m.starts_with("opus-4") => p(15.0, 75.0, 1.5),
        _ if m.starts_with("sonnet-5-5") => p(2.0, 10.0, 0.10),
        _ if m.starts_with("sonnet-5") => p(2.0, 10.0, 0.20),
        _ if m.starts_with("sonnet-4") => p(3.0, 15.0, 0.30),
        _ if m.starts_with("haiku-5-5") => p(0.10, 0.50, 0.01),
        _ if m.starts_with("haiku-4-5") => p(1.0, 5.0, 0.10),
        _ => return None,
    })
}

/// Cost of one Claude request. Haiku 5.5 costs 5× above a 100K prompt.
pub fn claude_cost(model: &str, input: u64, output: u64, w5: u64, w1h: u64, read: u64) -> f64 {
    let Some(mut p) = claude_price(model) else { return 0.0 };
    if model.contains("haiku-5-5") && input + w5 + w1h + read > 100_000 {
        p.iter_mut().for_each(|x| *x *= 5.0);
    }
    (input as f64 * p[0] + output as f64 * p[1] + w5 as f64 * p[2] + w1h as f64 * p[3] + read as f64 * p[4])
        / 1e6
}

/// Optional user prices for models kiln has no verified price for:
/// `prices.json` = `{"gpt-6.1-sol": {"input": 1.25, "output": 10, "cached": 0.125}}` ($/MTok).
fn user_prices(dir: &Path) -> HashMap<String, [f64; 3]> {
    let Ok(s) = std::fs::read_to_string(dir.join("prices.json")) else { return HashMap::new() };
    let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&s) else { return HashMap::new() };
    m.into_iter()
        .map(|(k, v)| {
            let f = |n: &str| v[n].as_f64().unwrap_or(0.0);
            (k, [f("input"), f("output"), f("cached")])
        })
        .collect()
}

/// Unix seconds for an RFC 3339 UTC timestamp.
pub(crate) fn unix_of(ts: &str) -> Option<i64> {
    let b = ts.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| ts.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    Some(days_from_civil(y, mo, d) * 86400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

/// Days since epoch for an RFC 3339 UTC timestamp, shifted to local time.
fn day_of(ts: &str, off: i64) -> Option<i64> {
    unix_of(ts).map(|secs| (secs + off).div_euclid(86400))
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Local UTC offset in seconds (from `date +%z`; no tz database needed).
pub fn utc_offset() -> i64 {
    let out = std::process::Command::new("date").arg("+%z").output().ok();
    let s = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    if s.len() != 5 {
        return 0;
    }
    let sign = if s.starts_with('-') { -1 } else { 1 };
    let h: i64 = s[1..3].parse().unwrap_or(0);
    let m: i64 = s[3..5].parse().unwrap_or(0);
    sign * (h * 3600 + m * 60)
}

pub fn today(off: i64) -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    (now as i64 + off).div_euclid(86400)
}

/// Repo a directory belongs to: its git root, with linked worktrees (kiln's,
/// Zeron's, anyone's) mapped back to the main checkout.
pub fn project_of(cwd: &str, cache: &mut HashMap<String, String>) -> String {
    if let Some(p) = cache.get(cwd) {
        return p.clone();
    }
    // Symlinked paths (~/hosh → ~/kiln) are one project.
    let mut dir = std::fs::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
    let mut found = None;
    loop {
        let g = dir.join(".git");
        if g.is_dir() {
            found = Some(dir.clone());
            break;
        }
        if g.is_file() {
            // Linked worktree: "gitdir: /repo/.git/worktrees/name".
            let main = std::fs::read_to_string(&g).ok().and_then(|s| {
                let p = PathBuf::from(s.trim().strip_prefix("gitdir:")?.trim());
                let wt = p.parent()?;
                (wt.file_name()? == "worktrees").then(|| wt.parent()?.parent().map(Path::to_path_buf)).flatten()
            });
            found = Some(main.unwrap_or_else(|| dir.clone()));
            break;
        }
        if !dir.pop() {
            break;
        }
    }
    let p = found.map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| cwd.to_string());
    cache.insert(cwd.to_string(), p.clone());
    p
}

pub struct Index {
    dir: PathBuf,
    db: Connection,
    off: i64,
    prices: HashMap<String, [f64; 3]>,
    projects: HashMap<String, String>,
    oc_sessions: HashMap<String, String>,
    pending: HashMap<(i64, String, String, String, String), Row>,
}

impl Index {
    pub fn open(dir: &Path) -> rusqlite::Result<Index> {
        let db = Connection::open(dir.join("usage.db"))?;
        // Bump when the way rows are keyed changes; the index rebuilds from the logs.
        const VERSION: i64 = 2;
        if db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? != VERSION {
            db.execute_batch(&format!("DROP TABLE IF EXISTS files; DROP TABLE IF EXISTS usage; PRAGMA user_version={VERSION};"))?;
        }
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS files(path TEXT PRIMARY KEY, size INTEGER, offset INTEGER, state TEXT);
             CREATE TABLE IF NOT EXISTS usage(day INTEGER, project TEXT, agent TEXT, origin TEXT, model TEXT,
               input INTEGER, output INTEGER, cread INTEGER, cwrite INTEGER, cost REAL,
               PRIMARY KEY(day, project, agent, origin, model));",
        )?;
        Ok(Index {
            dir: dir.to_path_buf(),
            db,
            off: utc_offset(),
            prices: user_prices(dir),
            projects: HashMap::new(),
            oc_sessions: HashMap::new(),
            pending: HashMap::new(),
        })
    }

    fn add(&mut self, r: Row) {
        let k = (r.day, r.project.clone(), r.agent.clone(), r.origin.clone(), r.model.clone());
        let e = self.pending.entry(k).or_insert_with(|| Row { cost: 0.0, input: 0, output: 0, cread: 0, cwrite: 0, ..r.clone() });
        e.input += r.input;
        e.output += r.output;
        e.cread += r.cread;
        e.cwrite += r.cwrite;
        e.cost += r.cost;
    }

    fn file_state(&self, path: &str) -> Option<(u64, u64, Value)> {
        self.db
            .query_row("SELECT size, offset, state FROM files WHERE path=?1", [path], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64, r.get::<_, String>(2)?))
            })
            .optional()
            .ok()
            .flatten()
            .map(|(s, o, st)| (s, o, serde_json::from_str(&st).unwrap_or(Value::Null)))
    }

    /// Flush aggregates and the file's new offset in one transaction, so a
    /// crash mid-index never counts a line twice.
    fn commit(&mut self, path: &str, size: u64, offset: u64, state: &Value) -> rusqlite::Result<()> {
        let tx = self.db.transaction()?;
        for r in self.pending.values() {
            tx.execute(
                "INSERT INTO usage VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
                 ON CONFLICT(day,project,agent,origin,model) DO UPDATE SET
                 input=input+?6, output=output+?7, cread=cread+?8, cwrite=cwrite+?9, cost=cost+?10",
                params![r.day, r.project, r.agent, r.origin, r.model, r.input as i64, r.output as i64,
                    r.cread as i64, r.cwrite as i64, r.cost],
            )?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO files VALUES (?1,?2,?3,?4)",
            params![path, size as i64, offset as i64, state.to_string()],
        )?;
        tx.commit()?;
        self.pending.clear();
        Ok(())
    }

    /// Index everything new under the user's home directory. Returns how many files had new data.
    #[allow(dead_code)]
    pub fn refresh(&mut self) -> usize {
        let home = dirs::home_dir().unwrap_or_default();
        self.refresh_in(&home)
    }

    /// Index everything new under `home` (plus `<dir>/acp` if present). Returns how many files had new data.
    pub fn refresh_in(&mut self, home: &Path) -> usize {
        let mut n = 0;
        for f in files_under(&home.join(".claude/projects"), &["jsonl"]) {
            n += self.file(&f, Self::claude_line, claude_wanted) as usize;
        }
        for f in files_under(&home.join(".codex/sessions"), &["jsonl"]) {
            n += self.file(&f, Self::codex_line, codex_wanted) as usize;
        }
        for root in [home.join(".gemini/antigravity"), home.join(".agy")] {
            for f in files_under(&root, &["jsonl", "json"]) {
                n += match f.extension().and_then(|e| e.to_str()) {
                    Some("jsonl") => self.file(&f, Self::agy_line, agy_wanted) as usize,
                    Some("json") if !is_config_json(&f) => self.json_file(&f, Self::agy_json) as usize,
                    _ => 0,
                };
            }
        }
        let oc_base = home.join(".local/share/opencode");
        let oc_db = oc_base.join("opencode.db");
        n += self.opencode(&oc_db) as usize;
        n += self.opencode_storage(&oc_base.join("storage"), &oc_db);
        for f in files_under(&oc_base, &["jsonl"]) {
            n += self.file(&f, Self::opencode_jsonl_line, acp_wanted) as usize;
        }
        let mut seen_acp = std::collections::HashSet::new();
        for root in [home.join(".acp/sessions"), home.join(".local/share/acp"), home.join(".local/share/kiln/acp"), self.dir.join("acp")] {
            for f in files_under(&root, &["jsonl", "json"]) {
                let canon = std::fs::canonicalize(&f).unwrap_or_else(|_| f.clone());
                if !seen_acp.insert(canon) {
                    continue;
                }
                n += match f.extension().and_then(|e| e.to_str()) {
                    Some("jsonl") => self.file(&f, Self::acp_line, acp_wanted) as usize,
                    Some("json") if !is_config_json(&f) => self.json_file(&f, Self::acp_json) as usize,
                    _ => 0,
                };
            }
        }
        n
    }

    /// Read a log from its last offset; only whole lines count.
    fn file(&mut self, path: &Path, line: fn(&mut Self, &str, &mut Value), wanted: fn(&[u8]) -> bool) -> bool {
        let key = path.to_string_lossy().into_owned();
        let Ok(meta) = std::fs::metadata(path) else { return false };
        let size = meta.len();
        let (mut offset, mut state) = match self.file_state(&key) {
            Some((s, o, st)) if size >= s && o <= size => (o, st),
            Some(_) => (0, Value::Null), // shrank: rewritten, start over
            None => (0, Value::Null),
        };
        if offset == size {
            return false;
        }
        if state.is_null() {
            state = serde_json::json!({});
        }
        state["mtime"] = serde_json::json!(file_mtime_secs(&meta));
        let Ok(mut f) = File::open(path) else { return false };
        if f.seek(SeekFrom::Start(offset)).is_err() {
            return false;
        }
        let mut rd = BufReader::with_capacity(256 << 10, f);
        let mut buf = Vec::new();
        loop {
            // Peek at the line's start; lines no parser wants (tool output,
            // images, often many MB) are skipped without being buffered.
            let head = match rd.fill_buf() {
                Ok([]) | Err(_) => break,
                Ok(b) => b,
            };
            if !wanted(&head[..head.len().min(200)]) && head.len() >= 200 {
                let mut k = 0u64;
                let mut done = false;
                loop {
                    let b = match rd.fill_buf() {
                        Ok([]) | Err(_) => break,
                        Ok(b) => b,
                    };
                    match b.iter().position(|&c| c == b'\n') {
                        Some(i) => {
                            rd.consume(i + 1);
                            k += i as u64 + 1;
                            done = true;
                            break;
                        }
                        None => {
                            let n = b.len();
                            rd.consume(n);
                            k += n as u64;
                        }
                    }
                }
                if !done {
                    break; // partial line: next time
                }
                offset += k;
                continue;
            }
            buf.clear();
            match rd.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) if buf.last() != Some(&b'\n') => break, // partial line: next time
                Ok(k) => {
                    offset += k as u64;
                    if let Ok(s) = std::str::from_utf8(&buf) {
                        line(self, s, &mut state);
                    }
                }
            }
            if buf.capacity() > 4 << 20 {
                buf = Vec::new();
            }
        }
        self.commit(&key, size, offset, &state).is_ok()
    }

    /// Claude Code writes one line per content block, all with the same
    /// usage; count each (message id, request id) once.
    fn claude_line(&mut self, s: &str, st: &mut Value) {
        if !s.contains("\"usage\"") || !s.contains("\"assistant\"") {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(s) else { return };
        let m = &v["message"];
        let u = &m["usage"];
        if u.is_null() {
            return;
        }
        let key = format!("{}|{}", m["id"].as_str().unwrap_or(""), v["requestId"].as_str().unwrap_or(""));
        if st["last"].as_str() == Some(key.as_str()) {
            return;
        }
        st["last"] = key.into();
        let model = m["model"].as_str().unwrap_or("?").to_string();
        if model == "<synthetic>" {
            return;
        }
        let g = |k: &str| u[k].as_u64().unwrap_or(0);
        let (w1h, w5) = match u["cache_creation"].is_object() {
            true => (u["cache_creation"]["ephemeral_1h_input_tokens"].as_u64().unwrap_or(0),
                     u["cache_creation"]["ephemeral_5m_input_tokens"].as_u64().unwrap_or(0)),
            false => (0, g("cache_creation_input_tokens")),
        };
        let (input, output, read) = (g("input_tokens"), g("output_tokens"), g("cache_read_input_tokens"));
        let Some(day) = v["timestamp"].as_str().and_then(|t| day_of(t, self.off)) else { return };
        let cwd = v["cwd"].as_str().unwrap_or("?");
        let project = project_of(cwd, &mut self.projects);
        let origin = v["entrypoint"].as_str().unwrap_or("cli").to_string();
        let cost = claude_cost(&model, input, output, w5, w1h, read);
        self.add(Row { day, project, agent: "claude".into(), origin, model,
            input: input + read + w5 + w1h, output, cread: read, cwrite: w5 + w1h, cost });
    }

    /// Codex logs a running total per session; count the growth between
    /// `token_count` events. Only a few line types matter, so skip the rest
    /// before parsing (these files run to hundreds of MB).
    fn codex_line(&mut self, s: &str, st: &mut Value) {
        let head = &s[..s.len().min(160)];
        let kind = if head.contains("\"token_count\"") {
            0
        } else if head.contains("\"turn_context\"") {
            1
        } else if head.contains("\"session_meta\"") {
            2
        } else {
            return;
        };
        let Ok(v) = serde_json::from_str::<Value>(s) else { return };
        let p = &v["payload"];
        match kind {
            2 => {
                st["cwd"] = p["cwd"].clone();
                st["origin"] = p["originator"].clone();
            }
            1 => {
                if p["model"].is_string() {
                    st["model"] = p["model"].clone();
                }
                if p["cwd"].is_string() {
                    st["cwd"] = p["cwd"].clone();
                }
            }
            _ => {
                let t = &p["info"]["total_token_usage"];
                if t.is_null() {
                    return;
                }
                let g = |k: &str| t[k].as_u64().unwrap_or(0);
                let now = [g("input_tokens"), g("cached_input_tokens"), g("output_tokens"), g("cache_write_input_tokens")];
                let prev: Vec<u64> = (0..4).map(|i| st["prev"][i].as_u64().unwrap_or(0)).collect();
                st["prev"] = serde_json::json!(now);
                // A total that went down means a new count started.
                let d: Vec<u64> = (0..4).map(|i| if now[i] >= prev[i] { now[i] - prev[i] } else { now[i] }).collect();
                if d.iter().all(|&x| x == 0) {
                    return;
                }
                let Some(day) = v["timestamp"].as_str().and_then(|t| day_of(t, self.off)) else { return };
                let model = st["model"].as_str().unwrap_or("?").to_string();
                let cwd = st["cwd"].as_str().unwrap_or("?").to_string();
                let project = project_of(&cwd, &mut self.projects);
                let origin = st["origin"].as_str().unwrap_or("codex").to_string();
                let cost = self.prices.get(&model).map_or(0.0, |p| {
                    ((d[0] - d[1].min(d[0])) as f64 * p[0] + d[1] as f64 * p[2] + d[2] as f64 * p[1]) / 1e6
                });
                self.add(Row { day, project, agent: "codex".into(), origin, model,
                    input: d[0], output: d[2], cread: d[1], cwrite: d[3], cost });
            }
        }
    }

    /// OpenCode keeps messages in SQLite and records its own cost.
    fn opencode(&mut self, path: &Path) -> bool {
        if !path.exists() {
            return false;
        }
        let key = path.to_string_lossy().into_owned();
        let last = self.file_state(&key).map(|s| s.1).unwrap_or(0);
        let Ok(src) = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return false };
        // Pull only the fields we need, and skip rows over 1 MB before SQLite
        // reads them (user rows carry whole-file diffs, up to 75 MB each).
        let Ok(mut q) = src.prepare(
            "SELECT rowid, json_extract(data,'$.modelID'), json_extract(data,'$.path.cwd'),
                    json_extract(data,'$.time.created'), json_extract(data,'$.cost'),
                    json_extract(data,'$.tokens.input'), json_extract(data,'$.tokens.output'),
                    json_extract(data,'$.tokens.reasoning'), json_extract(data,'$.tokens.cache.read'),
                    json_extract(data,'$.tokens.cache.write')
             FROM message WHERE rowid > ?1 AND octet_length(data) < 1000000 AND instr(substr(data,1,64),'\"role\":\"assistant\"') > 0 ORDER BY rowid",
        ) else { return false };
        type R = (i64, Option<String>, Option<String>, Option<i64>, Option<f64>, [Option<i64>; 5]);
        let rows: Vec<R> = match q.query_map([last as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?,
                [r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?]))
        }) {
            Ok(it) => it.flatten().collect(),
            Err(_) => return false,
        };
        let Some(max) = rows.last().map(|r| r.0 as u64) else { return false };
        for (_, model, cwd, ms, cost, t) in rows {
            let g = |i: usize| t[i].unwrap_or(0).max(0) as u64;
            let day = (ms.unwrap_or(0) / 1000 + self.off).div_euclid(86400);
            let project = project_of(cwd.as_deref().unwrap_or("?"), &mut self.projects);
            self.add(Row { day, project, agent: "opencode".into(), origin: "opencode".into(),
                model: model.unwrap_or_else(|| "?".into()),
                input: g(0) + g(3), output: g(1) + g(2), cread: g(3), cwrite: g(4), cost: cost.unwrap_or(0.0) });
        }
        self.commit(&key, 0, max, &Value::Null).is_ok()
    }

    /// Incrementally index a single JSON file, tracking byte size and prior totals in `usage.db`.
    fn json_file(&mut self, path: &Path, parse: fn(&mut Self, &Path, &Value, &mut Value)) -> bool {
        let key = path.to_string_lossy().into_owned();
        let Ok(meta) = std::fs::metadata(path) else { return false };
        let size = meta.len();
        if size > 20 * 1024 * 1024 {
            return false;
        }
        let mtime_ns = file_mtime_ns(&meta);
        let mut state = match self.file_state(&key) {
            Some((s, o, st)) if s == size && o == size && st["mtime_ns"].as_u64() == Some(mtime_ns) => return false,
            Some((_, _, st)) => st,
            None => Value::Null,
        };
        if state.is_null() {
            state = serde_json::json!({});
        }
        state["mtime"] = serde_json::json!(file_mtime_secs(&meta));
        state["mtime_ns"] = serde_json::json!(mtime_ns);
        let Ok(bytes) = std::fs::read(path) else { return false };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else { return false };
        parse(self, path, &v, &mut state);
        let had = !self.pending.is_empty();
        self.commit(&key, size, size, &state).is_ok() && had
    }

    /// OpenCode file-based storage under `storage/{session,message}/*.json`.
    fn opencode_storage(&mut self, storage: &Path, db_path: &Path) -> usize {
        if !storage.is_dir() {
            return 0;
        }
        let mut projects: HashMap<String, String> = HashMap::new();
        for f in files_under(&storage.join("project"), &["json"]) {
            if let Ok(bytes) = std::fs::read(&f) {
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    if let (Some(id), Some(wt)) = (
                        v["id"].as_str(),
                        v["worktree"].as_str().or(v["directory"].as_str()).or(v["path"].as_str()),
                    ) {
                        projects.insert(id.to_string(), wt.to_string());
                    }
                }
            }
        }
        self.oc_sessions.clear();
        for f in files_under(&storage.join("session"), &["json"]) {
            if let Ok(bytes) = std::fs::read(&f) {
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    let id = v["id"].as_str().map(str::to_string).or_else(|| f.file_stem().map(|s| s.to_string_lossy().into_owned()));
                    let cwd = cwd_of(&v).or_else(|| v["projectID"].as_str().and_then(|pid| projects.get(pid).cloned()));
                    if let (Some(id), Some(cwd)) = (id, cwd) {
                        self.oc_sessions.insert(id, cwd);
                    }
                }
            }
        }
        let mut db_ids = std::collections::HashSet::new();
        if db_path.exists() {
            if let Ok(src) = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) {
                if let Ok(mut q) = src.prepare("SELECT id FROM message") {
                    if let Ok(rows) = q.query_map([], |r| r.get::<_, String>(0)) {
                        for id in rows.flatten() {
                            db_ids.insert(id);
                        }
                    }
                }
            }
        }
        let mut n = 0;
        for f in files_under(&storage.join("message"), &["json"]) {
            if let Some(stem) = f.file_stem().and_then(|s| s.to_str()) {
                if db_ids.contains(stem) {
                    continue;
                }
            }
            n += self.json_file(&f, Self::opencode_storage_msg) as usize;
        }
        n
    }

    fn opencode_storage_msg(&mut self, _path: &Path, v: &Value, st: &mut Value) {
        if v["role"].as_str() != Some("assistant") {
            return;
        }
        if let Some(id) = v["id"].as_str() {
            if st["msg_id"].as_str().is_some_and(|prev_id| prev_id != id) {
                st.as_object_mut().map(|o| {
                    o.remove("prev");
                    o.remove("prev_cost");
                });
            }
            st["msg_id"] = Value::String(id.to_string());
        }
        let t = &v["tokens"];
        if t.is_null() {
            return;
        }
        let inp = t["input"].as_u64().unwrap_or(0);
        let out = t["output"].as_u64().unwrap_or(0);
        let reas = t["reasoning"].as_u64().unwrap_or(0);
        let cread = t["cache"]["read"].as_u64().unwrap_or(0);
        let cwrite = t["cache"]["write"].as_u64().unwrap_or(0);
        let model = v["modelID"].as_str().or(v["model"].as_str()).unwrap_or("?").to_string();
        let total_in = inp + cread;
        let total_out = out + reas;
        let cost = v["cost"].as_f64().unwrap_or_else(|| self.estimate_cost(&model, inp, total_out, cread, cwrite));
        let now = [total_in, total_out, cread, cwrite];
        let prev = [
            st["prev"][0].as_u64().unwrap_or(0),
            st["prev"][1].as_u64().unwrap_or(0),
            st["prev"][2].as_u64().unwrap_or(0),
            st["prev"][3].as_u64().unwrap_or(0),
        ];
        let prev_cost = st["prev_cost"].as_f64().unwrap_or(0.0);
        st["prev"] = serde_json::json!(now);
        st["prev_cost"] = serde_json::json!(cost);
        let d: Vec<u64> = (0..4).map(|i| if now[i] >= prev[i] { now[i] - prev[i] } else { now[i] }).collect();
        let dc = if cost >= prev_cost { cost - prev_cost } else { cost };
        if d.iter().all(|&x| x == 0) && dc == 0.0 {
            return;
        }
        let ts = v["time"]["completed"]
            .as_i64()
            .or_else(|| v["time"]["created"].as_i64())
            .and_then(|n| ts_from_i64(n))
            .or_else(|| ts_of(v))
            .or_else(|| st["mtime"].as_i64())
            .unwrap_or(0);
        let day = (ts + self.off).div_euclid(86400);
        let cwd = cwd_of(v)
            .or_else(|| v["sessionID"].as_str().and_then(|sid| self.oc_sessions.get(sid).cloned()))
            .unwrap_or_else(|| "?".into());
        let project = project_of(&cwd, &mut self.projects);
        self.add(Row {
            day,
            project,
            agent: "opencode".into(),
            origin: "opencode".into(),
            model,
            input: d[0],
            output: d[1],
            cread: d[2],
            cwrite: d[3],
            cost: dc,
        });
    }

    fn agy_line(&mut self, s: &str, st: &mut Value) {
        self.structured_line(s, st, "agy", "agy");
    }

    fn opencode_jsonl_line(&mut self, s: &str, st: &mut Value) {
        self.structured_line(s, st, "opencode", "opencode");
    }

    fn acp_line(&mut self, s: &str, st: &mut Value) {
        self.structured_line(s, st, "acp", "acp");
    }

    fn agy_json(&mut self, path: &Path, v: &Value, st: &mut Value) {
        self.structured_json(path, v, st, "agy", "agy");
    }

    fn acp_json(&mut self, path: &Path, v: &Value, st: &mut Value) {
        self.structured_json(path, v, st, "acp", "acp");
    }

    fn estimate_cost(&self, model: &str, uncached_in: u64, output: u64, cread: u64, cwrite: u64) -> f64 {
        if let Some(p) = self.prices.get(model) {
            return (uncached_in as f64 * p[0] + cread as f64 * p[2] + output as f64 * p[1]) / 1e6;
        }
        if model.contains("claude") || model.starts_with("opus") || model.starts_with("sonnet") || model.starts_with("haiku") {
            return claude_cost(model, uncached_in, output, cwrite, 0, cread);
        }
        0.0
    }

    /// Parse one line from an `agy`, `opencode`, or structured ACP JSONL log.
    fn structured_line(&mut self, s: &str, st: &mut Value, default_agent: &str, default_origin: &str) {
        let Ok(outer) = serde_json::from_str::<Value>(s) else { return };
        let v = outer.get("msg").or_else(|| outer.get("event")).unwrap_or(&outer);
        if let Some(cwd) = cwd_of(&outer).or_else(|| cwd_of(v)) {
            st["cwd"] = Value::String(cwd);
        }
        if let Some(m) = model_of(&outer).or_else(|| model_of(v)) {
            st["model"] = Value::String(m);
        }
        if let Some(a) = agent_of(&outer).or_else(|| agent_of(v)) {
            let norm = crate::provider::Kind::parse(&a).map(|k| k.name().to_string()).unwrap_or(a);
            st["agent"] = Value::String(norm);
        }
        if let Some(o) = origin_of(&outer).or_else(|| origin_of(v)) {
            st["origin"] = Value::String(o);
        }
        if let Some(ts) = ts_of(&outer).or_else(|| ts_of(v)) {
            st["ts"] = serde_json::json!(ts);
        }

        // ACP `session/update` with `sessionUpdate == "usage_update"` reports cumulative session usage/cost.
        let upd = if v["params"]["update"]["sessionUpdate"] == "usage_update" {
            Some(&v["params"]["update"])
        } else if v["sessionUpdate"] == "usage_update" {
            Some(v)
        } else {
            None
        };
        if let Some(u) = upd {
            let has_explicit_turn = u.get("usage").is_some() || u.get("tokens").is_some();
            if !has_explicit_turn {
                let (total_in, uncached_in, output, cread, cwrite) = extract_tokens(u).unwrap_or_else(|| {
                    let used = u["used"].as_u64().unwrap_or(0);
                    (used, used, 0, 0, 0)
                });
                let model = model_of(v)
                    .or_else(|| model_of(u))
                    .or_else(|| st["model"].as_str().map(str::to_string))
                    .unwrap_or_else(|| "?".into());
                let cost = extract_cost(v, u).unwrap_or_else(|| self.estimate_cost(&model, uncached_in, output, cread, cwrite));
                let now = [total_in, output, cread, cwrite];
                let prev = [
                    st["prev_used"][0].as_u64().unwrap_or(0),
                    st["prev_used"][1].as_u64().unwrap_or(0),
                    st["prev_used"][2].as_u64().unwrap_or(0),
                    st["prev_used"][3].as_u64().unwrap_or(0),
                ];
                let prev_cost = st["prev_used_cost"].as_f64().unwrap_or(0.0);
                st["prev_used"] = serde_json::json!(now);
                st["prev_used_cost"] = serde_json::json!(cost);
                let d: Vec<u64> = (0..4).map(|i| if now[i] >= prev[i] { now[i] - prev[i] } else { now[i] }).collect();
                let dc = if cost >= prev_cost { cost - prev_cost } else { cost };
                if d.iter().all(|&x| x == 0) && dc == 0.0 {
                    return;
                }
                let ts = ts_of(&outer).or_else(|| ts_of(v)).or_else(|| st["ts"].as_i64()).or_else(|| st["mtime"].as_i64()).unwrap_or(0);
                let day = (ts + self.off).div_euclid(86400);
                let cwd = st["cwd"].as_str().unwrap_or("?").to_string();
                let project = project_of(&cwd, &mut self.projects);
                let agent = st["agent"].as_str().unwrap_or(default_agent).to_string();
                let origin = st["origin"].as_str().unwrap_or(default_origin).to_string();
                self.add(Row { day, project, agent, origin, model, input: d[0], output: d[1], cread: d[2], cwrite: d[3], cost: dc });
                return;
            }
        }

        let Some(u) = find_usage(v) else { return };
        if let Some(id) = dedup_id(v) {
            if st["last_id"].as_str() == Some(id.as_str()) {
                return;
            }
            st["last_id"] = Value::String(id);
        }
        let Some((total_in, uncached_in, output, cread, cwrite)) = extract_tokens(u) else { return };
        let model = model_of(v)
            .or_else(|| model_of(u))
            .or_else(|| st["model"].as_str().map(str::to_string))
            .unwrap_or_else(|| "?".into());
        if model == "<synthetic>" {
            return;
        }
        let cost = extract_cost(v, u).unwrap_or_else(|| self.estimate_cost(&model, uncached_in, output, cread, cwrite));
        if total_in == 0 && output == 0 && cread == 0 && cwrite == 0 && cost == 0.0 {
            return;
        }
        let ts = ts_of(&outer).or_else(|| ts_of(v)).or_else(|| st["ts"].as_i64()).or_else(|| st["mtime"].as_i64()).unwrap_or(0);
        let day = (ts + self.off).div_euclid(86400);
        let cwd = st["cwd"].as_str().unwrap_or("?").to_string();
        let project = project_of(&cwd, &mut self.projects);
        let agent = st["agent"].as_str().unwrap_or(default_agent).to_string();
        let origin = st["origin"].as_str().unwrap_or(default_origin).to_string();
        self.add(Row { day, project, agent, origin, model, input: total_in, output, cread, cwrite, cost });
    }

    /// Parse a single-JSON `agy` or ACP session file, tracking per-message totals for incremental updates.
    fn structured_json(&mut self, _path: &Path, v: &Value, st: &mut Value, default_agent: &str, default_origin: &str) {
        if let Some(sid) = v["sessionId"].as_str().or_else(|| v["sessionID"].as_str()).filter(|s| !s.is_empty()) {
            if st["session_id"].as_str().is_some_and(|prev| prev != sid) {
                st["msgs"] = serde_json::json!({});
            }
            st["session_id"] = Value::String(sid.to_string());
        }
        let mut cwd = cwd_of(v).or_else(|| st["cwd"].as_str().map(str::to_string));
        let mut model = model_of(v).or_else(|| st["model"].as_str().map(str::to_string));
        let agent = agent_of(v).or_else(|| st["agent"].as_str().map(str::to_string)).unwrap_or_else(|| default_agent.into());
        let origin = origin_of(v).or_else(|| st["origin"].as_str().map(str::to_string)).unwrap_or_else(|| default_origin.into());
        let session_ts = ts_of(v).or_else(|| st["mtime"].as_i64()).unwrap_or(0);

        let items: Vec<&Value> = if let Some(arr) = ["messages", "history", "turns", "contents", "events", "items"]
            .iter()
            .find_map(|k| v[*k].as_array())
        {
            arr.iter().collect()
        } else if let Some(arr) = v.as_array() {
            arr.iter().collect()
        } else {
            vec![v]
        };

        let mut occ: HashMap<u64, usize> = HashMap::new();
        for m in items.iter() {
            if let Some(c) = cwd_of(m) {
                cwd = Some(c);
            }
            if let Some(mo) = model_of(m) {
                model = Some(mo);
            }
            let Some(u) = find_usage(m) else { continue };
            let Some((total_in, uncached_in, output, cread, cwrite)) = extract_tokens(u) else { continue };
            let mod_name = model_of(m).or_else(|| model_of(u)).or_else(|| model.clone()).unwrap_or_else(|| "?".into());
            let cost = extract_cost(m, u).unwrap_or_else(|| self.estimate_cost(&mod_name, uncached_in, output, cread, cwrite));
            let key = item_dedup_key(m, u, &mut occ);
            let now = [total_in, output, cread, cwrite];
            let prev_entry = &st["msgs"][&key];
            let prev = [
                prev_entry[0].as_u64().unwrap_or(0),
                prev_entry[1].as_u64().unwrap_or(0),
                prev_entry[2].as_u64().unwrap_or(0),
                prev_entry[3].as_u64().unwrap_or(0),
            ];
            let prev_cost = prev_entry[4].as_f64().unwrap_or(0.0);
            st["msgs"][&key] = serde_json::json!([now[0], now[1], now[2], now[3], cost]);
            let d: Vec<u64> = (0..4).map(|i| if now[i] >= prev[i] { now[i] - prev[i] } else { now[i] }).collect();
            let dc = if cost >= prev_cost { cost - prev_cost } else { cost };
            if d.iter().all(|&x| x == 0) && dc == 0.0 {
                continue;
            }
            let ts = ts_of(m).unwrap_or(session_ts);
            let day = (ts + self.off).div_euclid(86400);
            let project = project_of(cwd.as_deref().unwrap_or("?"), &mut self.projects);
            self.add(Row {
                day,
                project,
                agent: agent.clone(),
                origin: origin.clone(),
                model: mod_name,
                input: d[0],
                output: d[1],
                cread: d[2],
                cwrite: d[3],
                cost: dc,
            });
        }
    }

    pub fn rows(&self) -> Vec<Row> {
        let Ok(mut q) = self.db.prepare(
            "SELECT day,project,agent,origin,model,input,output,cread,cwrite,cost FROM usage",
        ) else { return Vec::new() };
        q.query_map([], |r| {
            Ok(Row {
                day: r.get(0)?, project: r.get(1)?, agent: r.get(2)?, origin: r.get(3)?, model: r.get(4)?,
                input: r.get::<_, i64>(5)? as u64, output: r.get::<_, i64>(6)? as u64,
                cread: r.get::<_, i64>(7)? as u64, cwrite: r.get::<_, i64>(8)? as u64, cost: r.get(9)?,
            })
        })
        .map(|it| it.flatten().collect())
        .unwrap_or_default()
    }
}

fn has(h: &[u8], pat: &[u8]) -> bool {
    h.windows(pat.len()).any(|w| w == pat)
}

/// User lines carry tool results (the big ones) and never usage.
fn claude_wanted(h: &[u8]) -> bool {
    !has(h, b"\"type\":\"user\"") && !has(h, b"\"role\":\"user\"")
}

fn codex_wanted(h: &[u8]) -> bool {
    has(h, b"\"token_count\"") || has(h, b"\"turn_context\"") || has(h, b"\"session_meta\"")
}

fn agy_wanted(h: &[u8]) -> bool {
    !has(h, b"\"tool_result\"") && !has(h, b"\"functionResponse\"")
}

fn acp_wanted(h: &[u8]) -> bool {
    !has(h, b"\"tool_result\"")
}

fn is_config_json(p: &Path) -> bool {
    matches!(
        p.file_name().and_then(|n| n.to_str()),
        Some("settings.json" | "accounts.json" | "mcp_config.json" | "oauth_creds.json" | "credentials.json" | "auth.json" | "config.json" | "state.json" | "models.json" | "prices.json")
    )
}

fn file_mtime_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

fn file_mtime_ns(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as u64)
}

fn ts_from_i64(n: i64) -> Option<i64> {
    if n <= 0 {
        None
    } else if n > 10_000_000_000 {
        Some(n / 1000)
    } else {
        Some(n)
    }
}

fn parse_ts_val(v: &Value) -> Option<i64> {
    if let Some(s) = v.as_str() {
        return unix_of(s);
    }
    if let Some(n) = v.as_i64() {
        return ts_from_i64(n);
    }
    v.as_f64().and_then(|f| ts_from_i64(f as i64))
}

fn ts_of(v: &Value) -> Option<i64> {
    [
        &v["time"]["completed"],
        &v["time"]["updated"],
        &v["time"]["created"],
        &v["timestamp"],
        &v["updatedAt"],
        &v["updated_at"],
        &v["lastUpdated"],
        &v["createdAt"],
        &v["created_at"],
        &v["startTime"],
        &v["ts"],
    ]
    .into_iter()
    .find_map(parse_ts_val)
}

pub(crate) fn cwd_of(v: &Value) -> Option<String> {
    [
        &v["cwd"],
        &v["workingDirectory"],
        &v["working_directory"],
        &v["projectPath"],
        &v["project_path"],
        &v["directory"],
        &v["workspace"],
        &v["root"],
        &v["path"]["cwd"],
        &v["path"]["root"],
        &v["payload"]["cwd"],
        &v["params"]["cwd"],
        &v["metadata"]["cwd"],
        &v["session"]["cwd"],
        &v["context"]["cwd"],
    ]
    .into_iter()
    .find_map(|x| x.as_str().filter(|s| !s.is_empty()).map(str::to_string))
}

fn model_of(v: &Value) -> Option<String> {
    let from_set_cfg = (v["method"].as_str() == Some("session/set_config_option")
        && v["params"]["configId"].as_str() == Some("model"))
    .then(|| v["params"]["value"].as_str())
    .flatten();
    let from_set_model = (v["method"].as_str() == Some("session/set_model"))
        .then(|| v["params"]["modelId"].as_str())
        .flatten();
    from_set_cfg
        .or(from_set_model)
        .or_else(|| {
            [
                &v["model"],
                &v["modelID"],
                &v["modelId"],
                &v["modelVersion"],
                &v["message"]["model"],
                &v["payload"]["model"],
                &v["metadata"]["model"],
                &v["result"]["models"]["currentModelId"],
            ]
            .into_iter()
            .find_map(|x| x.as_str().filter(|s| !s.is_empty()))
        })
        .map(str::to_string)
}

fn agent_of(v: &Value) -> Option<String> {
    [
        &v["agent"],
        &v["provider"],
        &v["client"],
        &v["result"]["agentInfo"]["name"],
        &v["params"]["agentInfo"]["name"],
    ]
    .into_iter()
    .find_map(|x| x.as_str().filter(|s| !s.is_empty()).map(str::to_string))
}

fn origin_of(v: &Value) -> Option<String> {
    [&v["origin"], &v["originator"], &v["entrypoint"]]
        .into_iter()
        .find_map(|x| x.as_str().filter(|s| !s.is_empty()).map(str::to_string))
}

fn dedup_id(v: &Value) -> Option<String> {
    let m_id = v["message"]["id"].as_str().or(v["id"].as_str()).unwrap_or("");
    let r_id = v["requestId"].as_str().unwrap_or("");
    if !m_id.is_empty() || !r_id.is_empty() {
        return Some(format!("{m_id}|{r_id}"));
    }
    v["id"].as_i64().map(|n| format!("rpc:{n}"))
}

fn fnv1a_update(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= b as u64;
        *h = h.wrapping_mul(0x100000001b3);
    }
}

fn unid_signature(m: &Value, u: &Value) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    let mut has_identity = false;
    if let Some(ts) = ts_of(m) {
        has_identity = true;
        fnv1a_update(&mut h, b"ts:");
        fnv1a_update(&mut h, &ts.to_le_bytes());
    }
    for (tag, val) in [
        (&b"role:"[..], &m["role"]),
        (b"type:", &m["type"]),
        (b"author:", &m["author"]),
        (b"content:", &m["content"]),
        (b"text:", &m["text"]),
        (b"parts:", &m["parts"]),
        (b"mcontent:", &m["message"]["content"]),
        (b"mparts:", &m["message"]["parts"]),
        (b"delta:", &m["delta"]),
    ] {
        if !val.is_null() {
            has_identity = true;
            fnv1a_update(&mut h, tag);
            fnv1a_update(&mut h, val.to_string().as_bytes());
        }
    }
    if let Some(mo) = model_of(m) {
        has_identity = true;
        fnv1a_update(&mut h, b"model:");
        fnv1a_update(&mut h, mo.as_bytes());
    }
    if !has_identity {
        fnv1a_update(&mut h, b"usage:");
        fnv1a_update(&mut h, u.to_string().as_bytes());
    }
    h
}

/// Stable deduplication key for a message in a single-JSON session file.
/// Uses explicit IDs when present; otherwise hashes stable non-usage identity fields
/// (or usage when bare) plus occurrence count so shrunk/reindexed arrays don't double-count.
fn item_dedup_key(m: &Value, u: &Value, occ: &mut HashMap<u64, usize>) -> String {
    if let Some(id) = m["id"]
        .as_str()
        .or_else(|| m["uuid"].as_str())
        .or_else(|| m["messageId"].as_str())
        .or_else(|| m["message"]["id"].as_str())
        .filter(|s| !s.is_empty())
    {
        return id.to_string();
    }
    if let Some(n) = m["id"].as_i64() {
        return format!("n:{n}");
    }
    if let Some(rid) = m["requestId"].as_str().filter(|s| !s.is_empty()) {
        return format!("r:{rid}");
    }
    let sig = unid_signature(m, u);
    let n = occ.entry(sig).or_insert(0);
    let k = format!("u:{sig:016x}:{}", *n);
    *n += 1;
    k
}

fn find_usage(v: &Value) -> Option<&Value> {
    [
        &v["usageMetadata"],
        &v["usage"],
        &v["tokens"],
        &v["result"]["usageMetadata"],
        &v["result"]["usage"],
        &v["result"]["_meta"]["usage"],
        &v["message"]["usageMetadata"],
        &v["message"]["usage"],
        &v["message"]["tokens"],
        &v["payload"]["usageMetadata"],
        &v["payload"]["usage"],
        &v["metadata"]["usageMetadata"],
        &v["metadata"]["usage"],
        &v["params"]["update"]["usage"],
        &v["params"]["update"]["tokens"],
    ]
    .into_iter()
    .find(|u| u.is_object())
}

/// Returns `(total_in, uncached_in, output, cread, cwrite)`.
fn extract_tokens(u: &Value) -> Option<(u64, u64, u64, u64, u64)> {
    let g = |keys: &[&str]| keys.iter().find_map(|k| u[*k].as_u64()).unwrap_or(0);
    if u.get("promptTokenCount").is_some() || u.get("candidatesTokenCount").is_some() {
        let prompt = g(&["promptTokenCount"]);
        let out = g(&["candidatesTokenCount"]) + g(&["thoughtsTokenCount"]);
        let cread = g(&["cachedContentTokenCount"]);
        let cwrite = g(&["cacheCreationTokenCount", "cache_creation_input_tokens"]);
        let uncached = prompt.saturating_sub(cread);
        return Some((prompt, uncached, out, cread, cwrite));
    }
    let has_any = [
        "inputTokens",
        "input_tokens",
        "prompt_tokens",
        "input",
        "outputTokens",
        "output_tokens",
        "completion_tokens",
        "output",
    ]
    .iter()
    .any(|k| u.get(*k).is_some());
    if !has_any {
        return None;
    }
    let raw_in = g(&["inputTokens", "input_tokens", "prompt_tokens", "input"]);
    let raw_out = g(&["outputTokens", "output_tokens", "completion_tokens", "output"]);
    let reas = g(&["reasoningTokens", "reasoning_tokens", "reasoning", "thoughtsTokenCount"]);
    let cread = u["cache"]["read"]
        .as_u64()
        .unwrap_or_else(|| g(&["cachedReadTokens", "cached_read_tokens", "cache_read_input_tokens", "cached_input_tokens"]))
        + u["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
    let cwrite = u["cache"]["write"]
        .as_u64()
        .unwrap_or_else(|| g(&["cachedWriteTokens", "cached_write_tokens", "cache_creation_input_tokens", "cache_write_input_tokens"]));
    let total_tok = u["totalTokens"].as_u64().or_else(|| u["total_tokens"].as_u64());
    // OpenAI / totalTokens-consistent schemas already include cached tokens inside `raw_in`.
    let in_includes_cache = u.get("prompt_tokens").is_some()
        || u.get("cached_input_tokens").is_some()
        || total_tok.is_some_and(|t| cread > 0 && t == raw_in + raw_out);
    let (total_in, uncached) = if in_includes_cache {
        (raw_in.max(cread), raw_in.saturating_sub(cread))
    } else {
        (raw_in + cread + cwrite, raw_in)
    };
    Some((total_in, uncached, raw_out + reas, cread, cwrite))
}

fn cost_val(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v["amount"].as_f64())
}

fn extract_cost(v: &Value, u: &Value) -> Option<f64> {
    [
        &v["cost"],
        &v["total_cost_usd"],
        &v["totalCostUsd"],
        &v["result"]["cost"],
        &v["result"]["total_cost_usd"],
        &v["result"]["_meta"]["cost"],
        &v["message"]["cost"],
        &u["cost"],
        &u["total_cost_usd"],
        &u["totalCostUsd"],
    ]
    .into_iter()
    .find_map(cost_val)
}

fn files_under(dir: &Path, exts: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(p),
                Ok(t) if t.is_file() && p.extension().and_then(|x| x.to_str()).is_some_and(|x| exts.contains(&x)) => out.push(p),
                _ => {}
            }
        }
    }
    out
}

/// Index and summarize; runs on a blocking thread.
pub fn scan(dir: &Path) -> (Vec<Row>, i64) {
    let home = dirs::home_dir().unwrap_or_default();
    scan_in(dir, &home)
}

/// Index and summarize using `home` as the base directory for agent logs.
pub fn scan_in(dir: &Path, home: &Path) -> (Vec<Row>, i64) {
    match Index::open(dir) {
        Ok(mut ix) => {
            ix.refresh_in(home);
            (ix.rows(), ix.off)
        }
        Err(_) => (Vec::new(), 0),
    }
}

/// Totals for one group.
#[derive(Clone, Debug, Default)]
pub struct Sum {
    pub tokens: u64,
    pub output: u64,
    pub cread: u64,
    pub cost: f64,
    /// Some tokens had no known price, so `cost` is a floor.
    pub unpriced: bool,
}

impl Sum {
    fn add(&mut self, r: &Row) {
        self.tokens += r.input + r.output;
        self.output += r.output;
        self.cread += r.cread;
        self.cost += r.cost;
        self.unpriced |= r.cost == 0.0 && r.input + r.output > 0;
    }
}

/// Rows since `from` (local day), grouped by `key`, largest first.
pub fn group(rows: &[Row], from: i64, key: impl Fn(&Row) -> String) -> (Sum, Vec<(String, Sum)>) {
    let mut total = Sum::default();
    let mut m: HashMap<String, Sum> = HashMap::new();
    for r in rows.iter().filter(|r| r.day >= from) {
        total.add(r);
        m.entry(key(r)).or_default().add(r);
    }
    let mut v: Vec<(String, Sum)> = m.into_iter().collect();
    v.sort_by(|a, b| b.1.cost.total_cmp(&a.1.cost).then(b.1.tokens.cmp(&a.1.tokens)));
    (total, v)
}

pub fn tokens(n: u64) -> String {
    match n {
        n if n >= 1_000_000_000 => format!("{:.1}B", n as f64 / 1e9),
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
        n if n >= 1_000 => format!("{:.1}k", n as f64 / 1e3),
        n => n.to_string(),
    }
}

pub fn dollars(s: &Sum) -> String {
    match (s.cost, s.unpriced) {
        (c, _) if c > 0.0 && c < 0.01 => "<$0.01".into(),
        (c, true) if c == 0.0 => "—".into(),
        (c, _) => format!("${c:.2}"),
    }
}

/// Short project label: the repo's folder name.
pub fn short(project: &str) -> String {
    let home = dirs::home_dir().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
    if project == home {
        return "~".into();
    }
    Path::new(project).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| project.into())
}

/// `kiln usage`: a plain-text report for the terminal or a pipe.
pub fn report(rows: &[Row], off: i64, project: Option<&str>) -> String {
    use std::fmt::Write;
    let now = today(off);
    let rows: Vec<Row> = rows.iter().filter(|r| project.is_none_or(|p| r.project == p)).cloned().collect();
    let mut o = String::new();
    for (label, from) in [("today", now), ("7 days", now - 6), ("30 days", now - 29), ("all time", i64::MIN)] {
        let (t, _) = group(&rows, from, |_| String::new());
        let _ = writeln!(o, "{label:<10} {:>9}  {:>8} tokens", dollars(&t), tokens(t.tokens));
    }
    let sections: [(&str, Box<dyn Fn(&Row) -> String>); 3] = [
        ("by project (30 days)", Box::new(|r: &Row| short(&r.project))),
        ("by agent", Box::new(|r: &Row| format!("{} · {}", r.agent, r.origin))),
        ("by model", Box::new(|r: &Row| r.model.clone())),
    ];
    for (title, key) in sections {
        let (_, g) = group(&rows, now - 29, key);
        let _ = writeln!(o, "\n{title}");
        for (k, s) in g.iter().take(12) {
            let _ = writeln!(o, "  {k:<34} {:>9}  {:>8}", dollars(s), tokens(s.tokens));
        }
    }
    o.push_str("\nAPI-equivalent list price; a subscription isn't billed per token.\nModels without a known price show tokens only (add them to prices.json).\n");
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn haiku_turn_matches_claude_total() {
        // Live `result.total_cost_usd` for this usage was 0.0114035.
        let c = claude_cost("claude-haiku-5-5", 2, 21, 0, 56964, 0);
        assert!((c - 0.0114035).abs() < 1e-9, "{c}");
    }

    #[test]
    fn days() {
        assert_eq!(day_of("1970-01-02T00:00:00Z", 0), Some(1));
        assert_eq!(day_of("2026-11-30T05:00:00.1Z", -8 * 3600), Some(days_from_civil(2026, 11, 29)));
    }

    #[test]
    fn codex_running_totals_count_once() {
        let dir = std::env::temp_dir().join(format!("kiln-usage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut ix = Index::open(&dir).unwrap();
        let mut st = serde_json::json!({});
        let tc = |i: u64, c: u64, o: u64| format!(
            r#"{{"timestamp":"2026-11-16T22:47:47.429Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{i},"cached_input_tokens":{c},"output_tokens":{o}}}}}}}}}"#);
        ix.codex_line(r#"{"timestamp":"2026-11-16T22:47:47.429Z","type":"turn_context","payload":{"model":"gpt-x","cwd":"/nowhere"}}"#, &mut st);
        ix.codex_line(&tc(100, 50, 10), &mut st);
        ix.codex_line(&tc(100, 50, 10), &mut st); // repeated total: nothing new
        ix.codex_line(&tc(250, 120, 30), &mut st);
        let r: Vec<&Row> = ix.pending.values().collect();
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].input, r[0].cread, r[0].output, r[0].model.as_str()), (250, 120, 30, "gpt-x"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_incremental_jsonl_and_json_indexing() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let home = tmp.path().join("home");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        let proj_canon = std::fs::canonicalize(&proj).unwrap().to_string_lossy().into_owned();

        // User pricing for gemini-2.5-pro: $2/MTok input, $10/MTok output, $0.5/MTok cached.
        std::fs::write(
            data.join("prices.json"),
            r#"{"gemini-2.5-pro":{"input":2.0,"output":10.0,"cached":0.5}}"#,
        )
        .unwrap();

        let gem_dir = home.join(".gemini/antigravity/sessions");
        let agy_dir = home.join(".agy/sessions");
        std::fs::create_dir_all(&gem_dir).unwrap();
        std::fs::create_dir_all(&agy_dir).unwrap();
        std::fs::write(gem_dir.join("settings.json"), r#"{"usage":{"inputTokens":999}}"#).unwrap();

        let jsonl_path = gem_dir.join("s1.jsonl");
        let line1 = serde_json::json!({"timestamp":"2026-12-01T10:00:00Z","method":"session/new","params":{"cwd":proj}}).to_string();
        let line2 = serde_json::json!({
            "timestamp":"2026-12-01T10:01:00Z",
            "id": 2,
            "model":"gemini-2.5-pro",
            "result":{"usageMetadata":{"promptTokenCount":1000,"candidatesTokenCount":200,"cachedContentTokenCount":400}}
        })
        .to_string();
        // Partial trailing line without newline must NOT be indexed yet.
        let partial = r#"{"timestamp":"2026-12-01T10:02:00Z","id":3,"model":"gemini-2.5-pro","result":{"usageMetadata":"#;
        std::fs::write(&jsonl_path, format!("{line1}\n{line2}\n{partial}")).unwrap();

        // Single JSON session under ~/.agy.
        let json_path = agy_dir.join("s2.json");
        std::fs::write(
            &json_path,
            serde_json::json!({
                "sessionId": "s2",
                "cwd": proj,
                "model": "gemini-2.5-pro",
                "messages": [
                    {"id": "m1", "timestamp": "2026-12-01T11:00:00Z", "usageMetadata": {"promptTokenCount": 500, "candidatesTokenCount": 100, "cachedContentTokenCount": 0}}
                ]
            })
            .to_string(),
        )
        .unwrap();

        let (rows, _) = scan_in(&data, &home);
        let agy_rows: Vec<&Row> = rows.iter().filter(|r| r.agent == "agy" && r.project == proj_canon).collect();
        assert_eq!(agy_rows.len(), 1, "{agy_rows:?}");
        // 1000 + 500 = 1500 input, 200 + 100 = 300 output, 400 cread.
        // Cost: (600*2 + 400*0.5 + 200*10)/1e6 + (500*2 + 100*10)/1e6 = 0.0034 + 0.0020 = 0.0054.
        assert_eq!((agy_rows[0].input, agy_rows[0].output, agy_rows[0].cread), (1500, 300, 400));
        assert!((agy_rows[0].cost - 0.0054).abs() < 1e-9, "{}", agy_rows[0].cost);

        // Second scan without changes must not double-count.
        let (rows2, _) = scan_in(&data, &home);
        let r2 = rows2.iter().find(|r| r.agent == "agy").unwrap();
        assert_eq!((r2.input, r2.output, r2.cread), (1500, 300, 400));

        // Finish partial line in s1.jsonl and add m2 to s2.json.
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&jsonl_path).unwrap();
            writeln!(f, r#"{{"promptTokenCount":200,"candidatesTokenCount":50,"cachedContentTokenCount":0}}}}}}"#).unwrap();
        }
        std::fs::write(
            &json_path,
            serde_json::json!({
                "sessionId": "s2",
                "cwd": proj,
                "model": "gemini-2.5-pro",
                "messages": [
                    {"id": "m1", "timestamp": "2026-12-01T11:00:00Z", "usageMetadata": {"promptTokenCount": 500, "candidatesTokenCount": 100, "cachedContentTokenCount": 0}},
                    {"id": "m2", "timestamp": "2026-12-01T11:05:00Z", "usageMetadata": {"promptTokenCount": 300, "candidatesTokenCount": 40, "cachedContentTokenCount": 100}}
                ]
            })
            .to_string(),
        )
        .unwrap();

        let (rows3, _) = scan_in(&data, &home);
        let r3 = rows3.iter().find(|r| r.agent == "agy").unwrap();
        assert_eq!((r3.input, r3.output, r3.cread), (2000, 390, 500));
    }

    #[test]
    fn opencode_storage_and_acp_incremental_indexing() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let home = tmp.path().join("home");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        let proj_canon = std::fs::canonicalize(&proj).unwrap().to_string_lossy().into_owned();

        let storage = home.join(".local/share/opencode/storage");
        std::fs::create_dir_all(storage.join("session/p1")).unwrap();
        std::fs::create_dir_all(storage.join("message/ses_1")).unwrap();

        std::fs::write(
            storage.join("session/p1/ses_1.json"),
            serde_json::json!({"id": "ses_1", "directory": proj}).to_string(),
        )
        .unwrap();
        std::fs::write(
            storage.join("message/ses_1/msg_u1.json"),
            serde_json::json!({"id": "msg_u1", "sessionID": "ses_1", "role": "user"}).to_string(),
        )
        .unwrap();
        let msg_a1 = storage.join("message/ses_1/msg_a1.json");
        std::fs::write(
            &msg_a1,
            serde_json::json!({
                "id": "msg_a1",
                "sessionID": "ses_1",
                "role": "assistant",
                "modelID": "claude-sonnet-4-5",
                "time": {"created": 1764580000000i64},
                "cost": 0.015,
                "tokens": {"input": 500, "output": 100, "reasoning": 50, "cache": {"read": 200, "write": 25}}
            })
            .to_string(),
        )
        .unwrap();

        // Also test ACP log under ~/.acp/sessions with cumulative usage_update + prompt result.
        let acp_dir = home.join(".acp/sessions");
        std::fs::create_dir_all(&acp_dir).unwrap();
        let acp_lines = [
            serde_json::json!({"timestamp":"2026-12-01T12:00:00Z","jsonrpc":"2.0","id":1,"result":{"agentInfo":{"name":"antigravity"}}}),
            serde_json::json!({"timestamp":"2026-12-01T12:00:01Z","jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":proj}}),
            serde_json::json!({"timestamp":"2026-12-01T12:00:02Z","jsonrpc":"2.0","id":3,"method":"session/set_config_option","params":{"configId":"model","value":"claude-sonnet-4-5"}}),
            serde_json::json!({"timestamp":"2026-12-01T12:00:03Z","jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"usage_update","used":1000,"size":200000,"cost":{"amount":0.010}}}}),
            serde_json::json!({"timestamp":"2026-12-01T12:00:04Z","jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"usage_update","used":1500,"size":200000,"cost":{"amount":0.018}}}}),
            serde_json::json!({"timestamp":"2026-12-01T12:00:05Z","jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn","usage":{"inputTokens":200,"outputTokens":40},"cost":0.002}}),
        ]
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
            + "\n";
        std::fs::write(acp_dir.join("run1.jsonl"), acp_lines).unwrap();

        let (rows, _) = scan_in(&data, &home);
        let oc = rows.iter().find(|r| r.agent == "opencode" && r.project == proj_canon).unwrap();
        assert_eq!((oc.input, oc.output, oc.cread, oc.cwrite), (700, 150, 200, 25));
        assert!((oc.cost - 0.015).abs() < 1e-9);

        let agy_acp = rows.iter().find(|r| r.agent == "agy" && r.project == proj_canon).unwrap();
        assert_eq!((agy_acp.input, agy_acp.output), (1700, 40));
        assert!((agy_acp.cost - 0.020).abs() < 1e-9, "{}", agy_acp.cost);

        // Update msg_a1 in place and add msg_a2; re-scan must add only the delta + msg_a2.
        std::fs::write(
            &msg_a1,
            serde_json::json!({
                "id": "msg_a1",
                "sessionID": "ses_1",
                "role": "assistant",
                "modelID": "claude-sonnet-4-5",
                "time": {"created": 1764580000000i64},
                "cost": 0.018,
                "tokens": {"input": 600, "output": 120, "reasoning": 50, "cache": {"read": 200, "write": 25}}
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            storage.join("message/ses_1/msg_a2.json"),
            serde_json::json!({
                "id": "msg_a2",
                "sessionID": "ses_1",
                "role": "assistant",
                "modelID": "claude-sonnet-4-5",
                "time": {"created": 1764580010000i64},
                "cost": 0.004,
                "tokens": {"input": 100, "output": 30, "reasoning": 0, "cache": {"read": 0, "write": 0}}
            })
            .to_string(),
        )
        .unwrap();

        let (rows2, _) = scan_in(&data, &home);
        let oc2 = rows2.iter().find(|r| r.agent == "opencode" && r.project == proj_canon).unwrap();
        assert_eq!((oc2.input, oc2.output, oc2.cread, oc2.cwrite), (900, 200, 200, 25));
        assert!((oc2.cost - 0.022).abs() < 1e-9, "{}", oc2.cost);
    }

    #[test]
    fn json_file_handles_shrunk_files_truncation_and_unidd_messages() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let home = tmp.path().join("home");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        let proj_canon = std::fs::canonicalize(&proj).unwrap().to_string_lossy().into_owned();

        let agy_dir = home.join(".agy/sessions");
        std::fs::create_dir_all(&agy_dir).unwrap();
        let json_path = agy_dir.join("session.json");

        // 1. Initial pretty-printed file with one ID'd message and two un-ID'd messages.
        let initial = serde_json::json!({
            "sessionId": "s-shrink",
            "cwd": proj,
            "model": "gemini-2.5-pro",
            "extraPadding": "x".repeat(400),
            "messages": [
                {"id": "m1", "timestamp": "2026-12-01T11:00:00Z", "usageMetadata": {"promptTokenCount": 500, "candidatesTokenCount": 100, "cachedContentTokenCount": 0}},
                {"timestamp": "2026-12-01T11:01:00Z", "role": "assistant", "text": "first", "usageMetadata": {"promptTokenCount": 200, "candidatesTokenCount": 40, "cachedContentTokenCount": 0}},
                {"timestamp": "2026-12-01T11:02:00Z", "role": "assistant", "text": "second", "usageMetadata": {"promptTokenCount": 300, "candidatesTokenCount": 60, "cachedContentTokenCount": 0}}
            ]
        });
        std::fs::write(&json_path, serde_json::to_string_pretty(&initial).unwrap()).unwrap();

        let (rows1, _) = scan_in(&data, &home);
        let r1 = rows1.iter().find(|r| r.agent == "agy" && r.project == proj_canon).unwrap();
        assert_eq!((r1.input, r1.output), (1000, 200));

        // 2. Truncate to invalid/partial JSON -> must be ignored without corrupting totals.
        std::fs::write(&json_path, r#"{"sessionId":"s-shrink","messages":[{"#).unwrap();
        let (rows_trunc, _) = scan_in(&data, &home);
        let rt = rows_trunc.iter().find(|r| r.agent == "agy" && r.project == proj_canon).unwrap();
        assert_eq!((rt.input, rt.output), (1000, 200));

        // 3. Rewrite smaller (compacted, padding removed, first un-ID'd message pruned, second un-ID'd
        //    message grew in place by +50 input / +10 output, and m1 unchanged):
        //    Must NOT double-count m1 or the surviving un-ID'd message even though size shrank and index shifted!
        let shrunk = serde_json::json!({
            "sessionId": "s-shrink",
            "cwd": proj,
            "model": "gemini-2.5-pro",
            "messages": [
                {"id": "m1", "timestamp": "2026-12-01T11:00:00Z", "usageMetadata": {"promptTokenCount": 500, "candidatesTokenCount": 100, "cachedContentTokenCount": 0}},
                {"timestamp": "2026-12-01T11:02:00Z", "role": "assistant", "text": "second", "usageMetadata": {"promptTokenCount": 350, "candidatesTokenCount": 70, "cachedContentTokenCount": 0}}
            ]
        });
        std::fs::write(&json_path, shrunk.to_string()).unwrap();

        let (rows2, _) = scan_in(&data, &home);
        let r2 = rows2.iter().find(|r| r.agent == "agy" && r.project == proj_canon).unwrap();
        assert_eq!((r2.input, r2.output), (1050, 210));
    }
}

