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

/// Days since epoch for an RFC 3339 UTC timestamp, shifted to local time.
fn day_of(ts: &str, off: i64) -> Option<i64> {
    let b = ts.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| ts.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let secs = days_from_civil(y, mo, d) * 86400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?;
    Some((secs + off).div_euclid(86400))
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
    db: Connection,
    off: i64,
    prices: HashMap<String, [f64; 3]>,
    projects: HashMap<String, String>,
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
        Ok(Index { db, off: utc_offset(), prices: user_prices(dir), projects: HashMap::new(), pending: HashMap::new() })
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

    /// Index everything new. Returns how many files had new data.
    pub fn refresh(&mut self) -> usize {
        let home = dirs::home_dir().unwrap_or_default();
        let mut n = 0;
        for f in jsonl_under(&home.join(".claude/projects")) {
            n += self.file(&f, Self::claude_line, claude_wanted) as usize;
        }
        for f in jsonl_under(&home.join(".codex/sessions")) {
            n += self.file(&f, Self::codex_line, codex_wanted) as usize;
        }
        n += self.opencode(&home.join(".local/share/opencode/opencode.db")) as usize;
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

fn jsonl_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(p),
                Ok(t) if t.is_file() && p.extension().is_some_and(|x| x == "jsonl") => out.push(p),
                _ => {}
            }
        }
    }
    out
}

/// Index and summarize; runs on a blocking thread.
pub fn scan(dir: &Path) -> (Vec<Row>, i64) {
    match Index::open(dir) {
        Ok(mut ix) => {
            ix.refresh();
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
}

