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

/// Published list price, $/MTok: uncached input, cached input, output, 30-minute cache write.
/// `prompt` is one request's input size. Pass 0 for a stored day-total: that row is a
/// sum of requests, so it stays on the short-context rate.
///
/// A request over the long-context line is priced entirely at the long rate.
/// Codex logs one cache-write count and does not say 30 minutes versus 12 hours,
/// so the write column is the shorter published rate. Grok and Gemini publish no
/// separate write price, and a write there is billed as input.
///
/// Grok 4.x: docs.grok.com, long context from 200k. Gemini 4 Hydrogen: ai.google.dev, flat.
/// GPT: developers.openai.com, long context above 272k. Standard speed. Fast and
/// Ultrafast are a separate rate, and these logs do not record that tier.
fn list_rates(model: &str, prompt: u64) -> Option<[f64; 4]> {
    let m = model.to_ascii_lowercase();
    let grok_long = prompt >= 200_000;
    let gpt_long = prompt > 272_000;
    let grok = |i: f64, c: f64, o: f64| Some([i, c, o, i]);
    let gpt = |s: [f64; 4], l: [f64; 4]| Some(if gpt_long { l } else { s });
    if m.contains("grok-4.7") || m.contains("grok-4.6") {
        return if grok_long { grok(4.0, 1.0, 12.0) } else { grok(2.0, 0.5, 6.0) };
    }
    if m.contains("grok-4.5") {
        return if grok_long { grok(4.0, 0.6, 12.0) } else { grok(2.0, 0.3, 6.0) };
    }
    if m.contains("grok-4.3") || m.contains("grok-4.20") {
        return if grok_long { grok(2.5, 0.4, 5.0) } else { grok(1.25, 0.2, 2.5) };
    }
    if m.contains("gemini-4-hydrogen") {
        return Some([1.50, 0.075, 7.50, 1.50]);
    }
    if m.contains("gpt-6.2-astra") {
        return gpt([8.0, 0.40, 40.0, 10.0], [16.0, 0.80, 60.0, 20.0]);
    }
    if m.contains("gpt-6.2-sol") {
        return gpt([2.0, 0.10, 10.0, 2.50], [4.0, 0.20, 15.0, 5.0]);
    }
    if m.contains("gpt-6.1-sol") {
        return gpt([2.0, 0.10, 10.0, 2.50], [4.0, 0.20, 15.0, 5.0]);
    }
    if m.contains("gpt-6.1-terra") {
        return gpt([1.0, 0.05, 5.0, 1.25], [2.0, 0.10, 7.50, 2.50]);
    }
    if m.contains("gpt-6-luna") {
        return gpt([0.10, 0.01, 0.50, 0.125], [0.20, 0.02, 0.75, 0.25]);
    }
    if m.contains("gpt-6-astra") {
        return gpt([10.0, 1.0, 50.0, 12.50], [20.0, 2.0, 75.0, 25.0]);
    }
    if m.contains("gpt-6-sol") {
        return gpt([2.0, 0.20, 10.0, 2.50], [4.0, 0.40, 15.0, 5.0]);
    }
    None
}

/// Optional user prices, $/MTok. `write` is the cache-write rate; omit it to bill writes as input.
/// `prices.json` = `{"gpt-6.1-sol": {"input": 1.25, "output": 10, "cached": 0.125}}`.
fn user_prices(dir: &Path) -> HashMap<String, [f64; 4]> {
    let Ok(s) = std::fs::read_to_string(dir.join("prices.json")) else { return HashMap::new() };
    let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&s) else { return HashMap::new() };
    m.into_iter()
        .map(|(k, v)| {
            let f = |n: &str| v[n].as_f64().unwrap_or(0.0);
            (k, [f("input"), f("output"), f("cached"), f("write")])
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
    // A relative path that is not on disk must not be walked. `pop` reaches ""
    // and `"".join(".git")` is this process's own repo, so a missing cwd would
    // be stored as an empty project whenever kiln was started inside a git tree.
    let mut dir = match std::fs::canonicalize(cwd) {
        Ok(p) => p,
        Err(_) => {
            let raw = PathBuf::from(cwd);
            if raw.is_absolute() {
                raw
            } else {
                cache.insert(cwd.to_string(), cwd.to_string());
                return cwd.to_string();
            }
        }
    };
    let mut found = None;
    loop {
        if !dir.is_absolute() {
            break;
        }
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
    prices: HashMap<String, [f64; 4]>,
    projects: HashMap<String, String>,
    oc_sessions: HashMap<String, String>,
    pending: HashMap<(i64, String, String, String, String), Row>,
    /// Workspace for the Antigravity CLI transcript currently being read.
    agy_cwd: Option<String>,
}

impl Index {
    pub fn open(dir: &Path) -> rusqlite::Result<Index> {
        let db = Connection::open(dir.join("usage.db"))?;
        // Bump when the way rows are keyed changes; the index rebuilds from the logs.
        const VERSION: i64 = 3;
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
            agy_cwd: None,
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
        self.reprice();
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
        // The Antigravity CLI keeps one transcript per conversation. Chunks and
        // transcript_full.jsonl are copies of it, so only transcript.jsonl counts.
        let cli = home.join(".gemini/antigravity-cli");
        let workspaces = agy_cli_workspaces(&cli);
        let mut brain: Vec<(String, PathBuf)> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(cli.join("brain")) {
            for e in rd.flatten() {
                let id = e.file_name().to_string_lossy().into_owned();
                let f = e.path().join(".system_generated/logs/transcript.jsonl");
                if f.is_file() {
                    brain.push((id, f));
                }
            }
        }
        let mut direct = HashMap::new();
        let mut refs = HashMap::new();
        for (id, f) in &brain {
            let (hint, mentioned) = agy_scan_transcript(f, &mut self.projects);
            if let Some(p) = hint {
                direct.insert(id.clone(), p);
            }
            if let Some(ws) = workspaces.get(id).filter(|s| !s.is_empty()) {
                let project = project_of(ws, &mut self.projects);
                if !project.is_empty() && project != "?" {
                    direct.entry(id.clone()).or_insert(project);
                }
            }
            refs.insert(id.clone(), mentioned);
        }
        let resolved = link_agy_projects(&direct, &refs);
        for (id, f) in &brain {
            self.agy_cwd = resolved.get(id).cloned();
            n += self.file(f, Self::agy_cli_line, agy_cli_wanted) as usize;
            self.agy_cwd = None;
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
        // Grok keeps a rewritten usage.json per session (cumulative turn totals)
        // beside meta.json, which names the workspace.
        for f in files_under(&home.join(".grok/agent-host/sessions"), &["json"]) {
            if f.file_name().and_then(|n| n.to_str()) == Some("usage.json") {
                n += self.json_file(&f, Self::grok_usage) as usize;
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
                // Codex bills output_tokens once. reasoning_output_tokens is a subset
                // of that count (T3 drops a row whose total is not input + output),
                // so adding it prices the thinking twice. Grok is the same: reasoning
                // is already inside outputTokens.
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
                // This event's growth is one request. Its input size picks the long rate.
                let cost = self.cost_of(&model, d[0], d[2], d[1], d[3], d[0]);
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

    /// One step from an Antigravity CLI transcript. Tokens sit on the line
    /// itself (`input_tokens`, `output_tokens`), not under a usage object.
    fn agy_cli_line(&mut self, s: &str, st: &mut Value) {
        // An empty cwd is "not found yet". A file:// link often sits on a line
        // that has no tokens, and the token line itself may only mention the repo later.
        if st["cwd"].as_str().is_none_or(|c| c.is_empty()) {
            if let Some(c) = self.agy_cwd.clone().filter(|c| !c.is_empty()).or_else(|| agy_repo_hint(s, &mut self.projects)) {
                st["cwd"] = Value::String(c);
            }
        }
        let Ok(v) = serde_json::from_str::<Value>(s) else { return };
        let input = v["input_tokens"].as_u64().unwrap_or(0);
        let output = v["output_tokens"].as_u64().unwrap_or(0);
        let cread = v["cache_read_tokens"].as_u64().or(v["cached_read_tokens"].as_u64()).unwrap_or(0);
        if input == 0 && output == 0 && cread == 0 {
            return;
        }
        let ts = v["created_at"].as_str().and_then(|t| day_of(t, self.off))
            .or_else(|| st["mtime"].as_i64().map(|t| (t + self.off).div_euclid(86400)))
            .unwrap_or(0);
        let cwd = st["cwd"].as_str().unwrap_or("?");
        let project = project_of(cwd, &mut self.projects);
        let model = v["model"].as_str().filter(|m| !m.is_empty()).unwrap_or("agy").to_string();
        let cost = self.cost_of(&model, input, output, cread, 0, input);
        self.add(Row {
            day: ts,
            project,
            agent: "agy".into(),
            origin: "agy".into(),
            model,
            input,
            output,
            cread,
            cwrite: 0,
            cost,
        });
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

    /// One Grok session. `turns` are per-turn totals that grow in place, so only
    /// the increase since the last index is counted. `inputTokens` already
    /// includes cache reads; `totalTokens` is input + output.
    fn grok_usage(&mut self, path: &Path, v: &Value, st: &mut Value) {
        let cwd = std::fs::read_to_string(path.with_file_name("meta.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|m| m["workspacePaths"].as_array().and_then(|a| a.first()).and_then(|p| p.as_str()).map(str::to_string))
            .unwrap_or_else(|| "?".into());
        let project = project_of(&cwd, &mut self.projects);
        let turns: Vec<&Value> = match v["turns"].as_array() {
            Some(t) if !t.is_empty() => t.iter().collect(),
            _ if v["session"].is_object() => vec![&v["session"]],
            _ => return,
        };
        if !st["seen"].is_object() {
            st["seen"] = serde_json::json!({});
        }
        for turn in turns {
            let id = turn["turnId"].as_str().map(str::to_string)
                .or_else(|| turn["turnNumber"].as_u64().map(|n| n.to_string()))
                .unwrap_or_else(|| "session".into());
            let now = [
                turn["inputTokens"].as_u64().unwrap_or(0),
                turn["outputTokens"].as_u64().unwrap_or(0),
                turn["cachedReadTokens"].as_u64().unwrap_or(0),
                turn["cacheCreationTokens"].as_u64().unwrap_or(0),
            ];
            let prev: Vec<u64> = (0..4).map(|i| st["seen"][&id][i].as_u64().unwrap_or(0)).collect();
            st["seen"][&id] = serde_json::json!(now);
            let d: Vec<u64> = (0..4).map(|i| if now[i] >= prev[i] { now[i] - prev[i] } else { now[i] }).collect();
            if d.iter().all(|&x| x == 0) {
                continue;
            }
            let ts = turn["endedAt"].as_str().or_else(|| v["updatedAt"].as_str()).unwrap_or("");
            let day = day_of(ts, self.off)
                .or_else(|| st["mtime"].as_i64().map(|t| (t + self.off).div_euclid(86400)))
                .unwrap_or(0);
            let model = turn["primaryModelId"]
                .as_str()
                .or_else(|| v["session"]["primaryModelId"].as_str())
                .unwrap_or("grok")
                .to_string();
            // `now[0]` is this turn's prompt, so a prompt of 200k or more takes the long rate.
            let cost = self.cost_of(&model, d[0], d[1], d[2], d[3], now[0]);
            self.add(Row {
                day,
                project: project.clone(),
                agent: "grok".into(),
                origin: "grok".into(),
                model,
                input: d[0],
                output: d[1],
                cread: d[2],
                cwrite: d[3],
                cost,
            });
        }
    }

    /// Dollar total for one request whose `input` already includes cache reads and writes.
    /// `prompt` is that request's input size and selects the long-context rate. Pass 0
    /// for a stored aggregate; that keeps the short rate.
    fn cost_of(&self, model: &str, input: u64, output: u64, cread: u64, cwrite: u64, prompt: u64) -> f64 {
        let cread = cread.min(input);
        let cwrite = cwrite.min(input - cread);
        let fresh = input - cread - cwrite;
        self.price(model, fresh, output, cread, cwrite, prompt)
    }

    /// Four buckets, same split T3 uses. A `prices.json` entry wins. Cache writes with
    /// no rate of their own are billed as input. Reasoning is already inside `output`.
    fn price(&self, model: &str, fresh: u64, output: u64, cread: u64, cwrite: u64, prompt: u64) -> f64 {
        if let Some(p) = self.prices.get(model) {
            let write = if p[3] > 0.0 { p[3] } else { p[0] };
            return (fresh as f64 * p[0] + output as f64 * p[1] + cread as f64 * p[2] + cwrite as f64 * write) / 1e6;
        }
        if claude_price(model).is_some() {
            return claude_cost(model, fresh, output, cwrite, 0, cread);
        }
        let Some(p) = list_rates(model, prompt) else { return 0.0 };
        (fresh as f64 * p[0] + cread as f64 * p[1] + output as f64 * p[2] + cwrite as f64 * p[3]) / 1e6
    }

    /// Fill in a dollar total for rows indexed before a list price existed.
    /// The row is a day-total, so this stays on the short rate.
    fn reprice(&self) {
        let Ok(mut q) = self.db.prepare(
            "SELECT day,project,agent,origin,model,input,output,cread,cwrite FROM usage WHERE cost = 0 AND input + output > 0",
        ) else {
            return;
        };
        let rows: Vec<(i64, String, String, String, String, i64, i64, i64, i64)> = q
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))
            })
            .map(|it| it.flatten().collect())
            .unwrap_or_default();
        for (day, project, agent, origin, model, input, output, cread, cwrite) in rows {
            let cost = self.cost_of(&model, input as u64, output as u64, cread as u64, cwrite as u64, 0);
            if cost <= 0.0 {
                continue;
            }
            let _ = self.db.execute(
                "UPDATE usage SET cost=?1 WHERE day=?2 AND project=?3 AND agent=?4 AND origin=?5 AND model=?6 AND cost=0",
                params![cost, day, project, agent, origin, model],
            );
        }
    }

    fn estimate_cost(&self, model: &str, uncached_in: u64, output: u64, cread: u64, cwrite: u64) -> f64 {
        let prompt = uncached_in.saturating_add(cread).saturating_add(cwrite);
        self.price(model, uncached_in, output, cread, cwrite, prompt)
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

fn agy_cli_wanted(h: &[u8]) -> bool {
    has(h, b"\"input_tokens\"") || has(h, b"\"output_tokens\"")
}

/// Conversation id to workspace, from the CLI's history and last-conversation map.
fn agy_cli_workspaces(cli: &Path) -> HashMap<String, String> {
    let mut m = HashMap::new();
    if let Ok(bytes) = std::fs::read(cli.join("cache/last_conversations.json")) {
        if let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&bytes) {
            for (ws, id) in obj {
                if let Some(id) = id.as_str().filter(|s| !s.is_empty()) {
                    m.insert(id.to_string(), ws);
                }
            }
        }
    }
    if let Ok(text) = std::fs::read_to_string(cli.join("history.jsonl")) {
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            let (Some(id), Some(ws)) = (v["conversationId"].as_str(), v["workspace"].as_str()) else { continue };
            if !id.is_empty() && !ws.is_empty() {
                m.insert(id.to_string(), ws.to_string());
            }
        }
    }
    m
}

/// First absolute path in a transcript line that belongs to a git repo.
/// Antigravity writes workspace paths as markdown `file://` links. `//` and `//!`
/// are not paths, and a path that is itself the git root still counts.
fn agy_repo_hint(line: &str, projects: &mut HashMap<String, String>) -> Option<String> {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'/' {
            i += 1;
            continue;
        }
        // Keep the index in the original line. Slicing off earlier slashes would
        // drop the `file://` sitting just before this one.
        let file_url = i >= 7 && &b[i - 7..i] == b"file://";
        let prev = i.checked_sub(1).map(|j| b[j]);
        if !file_url && !matches!(prev, Some(b'"' | b' ')) {
            i += 1;
            continue;
        }
        let tail = &line[i..];
        let end = tail.find(['"', '\\', ' ', '\n', '#', ')']).unwrap_or(tail.len());
        let path = &tail[..end];
        i += 1;
        if !agy_path_ok(path) {
            continue;
        }
        let project = project_of(path, projects);
        if project.is_empty() {
            continue;
        }
        if project != path || Path::new(&project).join(".git").exists() {
            return Some(project);
        }
    }
    None
}

fn agy_path_ok(path: &str) -> bool {
    path.len() >= 2
        && path.starts_with('/')
        && path.chars().any(|c| c.is_ascii_alphanumeric())
        && !path.contains("/.gemini/")
        && !path.contains("/antigravity-cli/")
        && !path.contains("/.grok/")
        && !path.contains("/.codex/")
        && !path.contains("/.claude/")
}

/// Project hinted by the transcript itself, plus any `/worktrees/<id>/` it mentions.
fn agy_scan_transcript(path: &Path, projects: &mut HashMap<String, String>) -> (Option<String>, Vec<String>) {
    let Ok(file) = File::open(path) else { return (None, Vec::new()) };
    let mut direct = None;
    let mut refs = Vec::new();
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else { continue };
        agy_worktree_ids(&line, &mut refs);
        if direct.is_none() {
            direct = agy_repo_hint(&line, projects);
        }
    }
    (direct, refs)
}

fn agy_worktree_ids(line: &str, out: &mut Vec<String>) {
    let marker = "/worktrees/";
    let mut start = 0;
    while let Some(rel) = line[start..].find(marker) {
        let at = start + rel + marker.len();
        let bytes = line[at..].as_bytes();
        let mut n = 0;
        while n < bytes.len() && (bytes[n].is_ascii_hexdigit() || bytes[n] == b'-') {
            n += 1;
        }
        if n == 36 && !out.iter().any(|id| id == &line[at..at + n]) {
            out.push(line[at..at + n].to_string());
        }
        start = at;
    }
}

/// A subagent transcript often has no repo path of its own, only
/// `antigravity-cli/worktrees/<parent-id>/...` after that checkout is gone.
fn link_agy_projects(direct: &HashMap<String, String>, refs: &HashMap<String, Vec<String>>) -> HashMap<String, String> {
    let mut out = direct.clone();
    for (id, mentioned) in refs {
        if out.contains_key(id) {
            continue;
        }
        if let Some(project) = mentioned.iter().find_map(|r| direct.get(r).cloned()) {
            out.insert(id.clone(), project);
        }
    }
    out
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
    if project.is_empty() || project == "?" {
        return "unknown".into();
    }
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

    #[test]
    fn grok_sessions_count_turns_once_and_keep_the_project() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let home = tmp.path().join("home");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        let proj_canon = std::fs::canonicalize(&proj).unwrap().to_string_lossy().into_owned();
        let dir = home.join(".grok/agent-host/sessions/s1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("meta.json"), serde_json::json!({"workspacePaths": [proj]}).to_string()).unwrap();
        let usage = serde_json::json!({
            "updatedAt": "2026-12-07T21:00:00Z",
            "session": {"inputTokens": 150, "outputTokens": 40, "cachedReadTokens": 100, "primaryModelId": "grok-4.7"},
            "turns": [
                {"turnId": "t1", "endedAt": "2026-12-07T20:00:00Z", "inputTokens": 100, "outputTokens": 20, "cachedReadTokens": 80, "cacheCreationTokens": 0, "primaryModelId": "grok-4.7"},
                {"turnId": "t2", "endedAt": "2026-12-07T21:00:00Z", "inputTokens": 50, "outputTokens": 20, "cachedReadTokens": 20, "cacheCreationTokens": 0, "primaryModelId": "grok-4.7"}
            ]
        });
        std::fs::write(dir.join("usage.json"), usage.to_string()).unwrap();
        let (rows, _) = scan_in(&data, &home);
        let g: Vec<_> = rows.iter().filter(|r| r.agent == "grok").collect();
        let input: u64 = g.iter().map(|r| r.input).sum();
        let output: u64 = g.iter().map(|r| r.output).sum();
        let cread: u64 = g.iter().map(|r| r.cread).sum();
        assert_eq!((input, output, cread), (150, 40, 100));
        // t1: (20*2 + 80*0.5 + 20*6) / 1e6 = 0.0002. t2: (30*2 + 20*0.5 + 20*6) / 1e6 = 0.00019.
        let cost: f64 = g.iter().map(|r| r.cost).sum();
        assert!((cost - 0.00039).abs() < 1e-9, "{cost}");
        assert!(g.iter().all(|r| r.project == proj_canon && r.model == "grok-4.7"));
        // A second scan of the same file must not add the turns again.
        let (again, _) = scan_in(&data, &home);
        let input2: u64 = again.iter().filter(|r| r.agent == "grok").map(|r| r.input).sum();
        assert_eq!(input2, 150);
        // A turn that grows in place counts only the increase.
        let grown = serde_json::json!({
            "updatedAt": "2026-12-07T22:00:00Z",
            "session": {"inputTokens": 180, "outputTokens": 55, "primaryModelId": "grok-4.7"},
            "turns": [
                {"turnId": "t1", "endedAt": "2026-12-07T20:00:00Z", "inputTokens": 100, "outputTokens": 20, "cachedReadTokens": 80, "primaryModelId": "grok-4.7"},
                {"turnId": "t2", "endedAt": "2026-12-07T22:00:00Z", "inputTokens": 80, "outputTokens": 35, "cachedReadTokens": 30, "primaryModelId": "grok-4.7"}
            ]
        });
        std::fs::write(dir.join("usage.json"), grown.to_string()).unwrap();
        let (rows3, _) = scan_in(&data, &home);
        let input3: u64 = rows3.iter().filter(|r| r.agent == "grok").map(|r| r.input).sum();
        let output3: u64 = rows3.iter().filter(|r| r.agent == "grok").map(|r| r.output).sum();
        assert_eq!((input3, output3), (180, 55));
    }

    #[test]
    fn agy_cli_transcript_counts_tokens_once_and_skips_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let home = tmp.path().join("home");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        std::fs::create_dir_all(proj.join("src")).unwrap();
        std::fs::write(proj.join("src/lib.rs"), "fn main() {}").unwrap();
        let proj_canon = std::fs::canonicalize(&proj).unwrap().to_string_lossy().into_owned();
        let cli = home.join(".gemini/antigravity-cli");
        let logs = cli.join("brain/conv1/.system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(cli.join("cache")).unwrap();
        let src = proj_canon.clone() + "/src/lib.rs";
        let line = format!(
            "{{\"step_index\":1,\"created_at\":\"2026-12-07T21:00:00Z\",\"model\":\"gemini-4-hydrogen\",\"input_tokens\":1000,\"output_tokens\":40,\"cache_read_tokens\":200,\"tool_calls\":[{{\"name\":\"read_file\",\"args\":{{\"Path\":\"{src}\"}}}}]}}\n"
        );
        std::fs::write(logs.join("transcript.jsonl"), &line).unwrap();
        // A duplicate copy must not be added on top.
        std::fs::write(logs.join("transcript_full.jsonl"), line.replace("1000", "99999")).unwrap();
        let (rows, _) = scan_in(&data, &home);
        let agy: Vec<_> = rows.iter().filter(|r| r.agent == "agy").collect();
        let input: u64 = agy.iter().map(|r| r.input).sum();
        let output: u64 = agy.iter().map(|r| r.output).sum();
        let cread: u64 = agy.iter().map(|r| r.cread).sum();
        assert_eq!((input, output, cread), (1000, 40, 200), "{agy:?}");
        // (800*1.50 + 200*0.075 + 40*7.50) / 1e6 = 0.001515
        let cost: f64 = agy.iter().map(|r| r.cost).sum();
        assert!((cost - 0.001515).abs() < 1e-9, "{cost}");
        assert!(agy.iter().all(|r| r.project == proj_canon && r.model == "gemini-4-hydrogen"));
        let (again, _) = scan_in(&data, &home);
        let input2: u64 = again.iter().filter(|r| r.agent == "agy").map(|r| r.input).sum();
        assert_eq!(input2, 1000);
    }

    #[test]
    fn unknown_paths_do_not_become_the_process_repo() {
        let mut cache = std::collections::HashMap::new();
        assert_eq!(project_of("?", &mut cache), "?");
        assert_eq!(project_of("no-such-relative", &mut cache), "no-such-relative");
        let url = "file:///Users/ratnamshah/kiln/src/main.rs";
        assert_eq!(project_of(url, &mut cache), url);
        assert_eq!(short(""), "unknown");
        assert_eq!(short("?"), "unknown");
        let mut projects = std::collections::HashMap::new();
        assert_eq!(agy_repo_hint("//! not a path", &mut projects), None);
        assert_eq!(agy_repo_hint("code // comment", &mut projects), None);
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let got = project_of(root.join("Cargo.toml").to_str().unwrap(), &mut std::collections::HashMap::new());
        assert_eq!(std::path::PathBuf::from(got), std::fs::canonicalize(&root).unwrap());
    }

    #[test]
    fn agy_file_url_sets_the_project_and_comments_do_not() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let home = tmp.path().join("home");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        let proj_canon = std::fs::canonicalize(&proj).unwrap().to_string_lossy().into_owned();
        let cli = home.join(".gemini/antigravity-cli");
        let logs = cli.join("brain/conv-file/.system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let line = format!(
            "{{\"created_at\":\"2026-12-07T21:00:00Z\",\"model\":\"gemini-4-hydrogen\",\"input_tokens\":500,\"output_tokens\":10,\"text\":\"//! see [a](file://{proj_canon}/src/lib.rs#L1)\"}}\n"
        );
        std::fs::write(logs.join("transcript.jsonl"), line).unwrap();
        let (rows, _) = scan_in(&data, &home);
        let agy: Vec<_> = rows.iter().filter(|r| r.agent == "agy").collect();
        assert_eq!(agy.len(), 1, "{agy:?}");
        assert_eq!(agy[0].project, proj_canon);
        assert_eq!((agy[0].input, agy[0].output), (500, 10));
    }

    #[test]
    fn agy_subagent_inherits_the_parent_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let home = tmp.path().join("home");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        let proj_canon = std::fs::canonicalize(&proj).unwrap().to_string_lossy().into_owned();
        let parent = "11111111-2222-3333-4444-555555555555";
        let child = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        for (id, body) in [
            (
                parent,
                format!(
                    "{{\"created_at\":\"2026-12-07T21:00:00Z\",\"model\":\"gemini-4-hydrogen\",\"input_tokens\":10,\"output_tokens\":1,\"text\":\"see [a](file://{proj_canon}/src/lib.rs)\"}}\n"
                ),
            ),
            (
                child,
                format!(
                    "{{\"created_at\":\"2026-12-07T21:00:00Z\",\"model\":\"gemini-4-hydrogen\",\"input_tokens\":40,\"output_tokens\":2,\"text\":\"/Users/x/.gemini/antigravity-cli/worktrees/{parent}/src/lib.rs\"}}\n"
                ),
            ),
        ] {
            let logs = home.join(format!(".gemini/antigravity-cli/brain/{id}/.system_generated/logs"));
            std::fs::create_dir_all(&logs).unwrap();
            std::fs::write(logs.join("transcript.jsonl"), body).unwrap();
        }
        let (rows, _) = scan_in(&data, &home);
        let agy: Vec<_> = rows.iter().filter(|r| r.agent == "agy").collect();
        let input: u64 = agy.iter().map(|r| r.input).sum();
        assert_eq!(input, 50, "{agy:?}");
        assert!(agy.iter().all(|r| r.project == proj_canon), "{agy:?}");
    }

    #[test]
    fn codex_list_price_fills_a_row_that_was_stored_at_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&data).unwrap();
        let sessions = home.join(".codex/sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let log = format!(
            "{}\n{}\n",
            serde_json::json!({"timestamp":"2026-12-07T21:00:00Z","type":"turn_context","payload":{"model":"gpt-6.2-sol","cwd":"/nowhere"}}),
            serde_json::json!({"timestamp":"2026-12-07T21:00:00Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1000000,"cached_input_tokens":0,"output_tokens":1000}}}}),
        );
        std::fs::write(sessions.join("s.jsonl"), log).unwrap();
        let (rows, _) = scan_in(&data, &home);
        let row = rows.iter().find(|r| r.agent == "codex").unwrap();
        // One request of 1,000,000 input is over 272k, so the long rate: 4.0 + 0.015.
        assert!((row.cost - 4.015).abs() < 1e-9, "{}", row.cost);
        let db = rusqlite::Connection::open(data.join("usage.db")).unwrap();
        db.execute("UPDATE usage SET cost = 0", []).unwrap();
        drop(db);
        let (again, _) = scan_in(&data, &home);
        let row = again.iter().find(|r| r.agent == "codex").unwrap();
        assert_eq!((row.input, row.output), (1_000_000, 1000));
        // The stored row is a day-total. Reprice cannot see the request, so it stays short: 2.01.
        assert!((row.cost - 2.01).abs() < 1e-9, "{}", row.cost);
    }

    #[test]
    fn codex_prices_each_request_and_bills_cache_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&data).unwrap();
        let sessions = home.join(".codex/sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let ctx = serde_json::json!({"timestamp":"2026-12-07T21:00:00Z","type":"turn_context","payload":{"model":"gpt-6.2-sol","cwd":"/nowhere"}});
        let count = |i, c, w, o| serde_json::json!({"timestamp":"2026-12-07T21:00:00Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":i,"cached_input_tokens":c,"cache_write_input_tokens":w,"output_tokens":o}}}});
        // Two 200k requests. Each is under 272k, so both stay on the short rate.
        let log = format!("{}\n{}\n{}\n", ctx, count(200_000, 0, 0, 0), count(400_000, 0, 0, 0));
        std::fs::write(sessions.join("short.jsonl"), log).unwrap();
        // One 300k request takes the long rate: 300_000 * $4 / 1e6 = 1.2.
        let long = format!("{}\n{}\n", ctx, count(300_000, 0, 0, 0));
        std::fs::write(sessions.join("long.jsonl"), long).unwrap();
        // 600 fresh at $2 plus 400 cache writes at the 30-minute rate $2.50.
        let writes = format!("{}\n{}\n", ctx, count(1000, 0, 400, 0));
        std::fs::write(sessions.join("write.jsonl"), writes).unwrap();
        let (rows, _) = scan_in(&data, &home);
        let total: f64 = rows.iter().map(|r| r.cost).sum();
        // 0.4 + 0.4 + 1.2 + 0.0022
        assert!((total - 2.0022).abs() < 1e-9, "{total}");
    }

    #[test]
    fn codex_reasoning_tokens_stay_inside_output() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&data).unwrap();
        let sessions = home.join(".codex/sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let log = format!(
            "{}\n{}\n",
            serde_json::json!({"timestamp":"2026-12-07T21:00:00Z","type":"turn_context","payload":{"model":"gpt-6.2-sol","cwd":"/nowhere"}}),
            serde_json::json!({"timestamp":"2026-12-07T21:00:00Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":0,"cached_input_tokens":0,"output_tokens":1000,"reasoning_output_tokens":500}}}}),
        );
        std::fs::write(sessions.join("s.jsonl"), log).unwrap();
        let (rows, _) = scan_in(&data, &home);
        let row = rows.iter().find(|r| r.agent == "codex").unwrap();
        // 1,000 output tokens at $10 / million. The 500 reasoning tokens are already inside that.
        assert_eq!(row.output, 1000);
        assert!((row.cost - 0.01).abs() < 1e-9, "{}", row.cost);
    }
}

