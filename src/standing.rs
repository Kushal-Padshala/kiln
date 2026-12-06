//! Standing agents: rooms that wake on a schedule, check on something, and bring
//! the person one card only when there is a decision to make. Between runs the
//! room's process is reaped like any other, so a standing agent costs nothing
//! while it waits. Cards never approve tool calls; they are questions.

use serde::{Deserialize, Serialize};

/// A room's standing job.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Standing {
    pub brief: String,
    /// Seconds between runs.
    pub every: i64,
    /// Runs allowed per local day.
    pub budget: u32,
    pub runs_today: u32,
    /// Local day (days since epoch, local offset) that `runs_today` counts.
    pub day: i64,
    /// Next run (unix seconds).
    pub next: i64,
    /// Last run started (unix seconds; 0 = never).
    pub last: i64,
    pub paused: bool,
    /// What the last run came to, one line ("nothing new", "posted a card").
    #[serde(default)]
    pub note: String,
    /// Set only by the person (never by an agent): file issues, edit its own
    /// worktree, run checks and open kiln/* pull requests without asking.
    #[serde(default)]
    pub autopilot: bool,
    /// The repo is public, so filing is shown to the person first even on autopilot.
    #[serde(default)]
    pub public: bool,
}

impl Standing {
    pub fn new(brief: String, every: i64, now: i64) -> Standing {
        Standing { brief, every: every.max(60), budget: 12, runs_today: 0, day: -1, next: now, last: 0, paused: false, note: String::new(), autopilot: false, public: false }
    }

    /// Start a run now if the budget allows: counts it and schedules the next one.
    /// `Err` carries why it can't run (and pauses it).
    pub fn start(&mut self, now: i64, off: i64) -> Result<(), String> {
        let day = (now + off).div_euclid(86_400);
        if day != self.day {
            self.day = day;
            self.runs_today = 0;
        }
        self.next = now + self.every;
        if self.runs_today >= self.budget {
            self.paused = true;
            return Err(format!("used its {} runs for today; paused", self.budget));
        }
        self.runs_today += 1;
        self.last = now;
        Ok(())
    }
}

/// "30m", "2h", "1d", "45s", "90" (minutes).
pub fn parse_every(s: &str) -> Option<i64> {
    let s = s.trim().to_lowercase();
    let s = s.strip_prefix("every").unwrap_or(&s).trim();
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: i64 = n.parse().ok()?;
    let mul = match unit.trim() {
        "" | "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "s" | "sec" | "secs" => 1,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
        "d" | "day" | "days" => 86_400,
        _ => return None,
    };
    (n > 0).then_some(n * mul)
}

pub fn span(secs: i64) -> String {
    let s = secs.max(0);
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86_400 {
        let (h, m) = (s / 3600, s % 3600 / 60);
        if m == 0 { format!("{h}h") } else { format!("{h}h{m:02}") }
    } else {
        format!("{}d", s / 86_400)
    }
}

/// What a scheduled run asks the agent.
pub fn prompt(st: &Standing, now: i64, changes: Option<String>, waiting: Option<&str>) -> String {
    let mut p = String::from("(kiln) Scheduled check for your standing job.\n\nJob: ");
    p.push_str(st.brief.trim());
    p.push('\n');
    if st.last > 0 {
        p.push_str(&format!("Last check: {} ago.\n", span(now - st.last)));
    } else {
        p.push_str("This is the first check.\n");
    }
    if let Some(c) = changes.filter(|c| !c.trim().is_empty()) {
        p.push_str(&format!("\nCommits since then:\n{}\n", c.trim()));
    }
    if let Some(q) = waiting {
        p.push_str(&format!("\nYour card is still waiting for the user: \"{q}\". Don't post it again; post a new card only if something changed (it replaces the old one).\n"));
    }
    p.push_str(
        "\nDo the job now. You run again on schedule, so keep notes in this conversation of what you've already reported. \
         If something needs the user's decision, post it with the card tool: one short yes/no question, up to four short facts, and what you recommend; \
         then end your turn (their answer comes back as a message). Don't ask in plain text. \
         If nothing needs the user, reply with exactly NOTHING and nothing else.",
    );
    p
}

/// A question an agent put to the person.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub id: i64,
    pub room: u64,
    pub question: String,
    pub bullets: Vec<String>,
    pub recommend: String,
    pub at: i64,
    /// "yes", "no", or the person's own words.
    pub answer: Option<String>,
    /// Hidden until then ("later").
    pub snooze: Option<i64>,
    /// The agent has the answer.
    pub delivered: bool,
}

impl Card {
    pub fn open(&self, now: i64) -> bool {
        self.answer.is_none() && self.snooze.is_none_or(|s| s <= now)
    }
}

/// Nothing to report: the reply is the bare marker.
pub fn says_nothing(reply: &str) -> bool {
    let r = reply.trim().trim_matches(|c: char| c == '.' || c == '*' || c == '`').trim();
    r.eq_ignore_ascii_case("nothing")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_counts_per_day_and_pauses() {
        let mut s = Standing::new("x".into(), 60, 1000);
        s.budget = 2;
        assert!(s.start(1000, 0).is_ok());
        assert!(s.start(1060, 0).is_ok());
        assert!(s.start(1120, 0).is_err());
        assert!(s.paused);
        assert_eq!(s.next, 1180);
        // A new day resets the count.
        s.paused = false;
        assert!(s.start(86_400 + 10, 0).is_ok());
        assert_eq!(s.runs_today, 1);
    }

    #[test]
    fn catch_up_runs_once() {
        // Kiln was closed for hours: the overdue run fires once and the next is a full period away.
        let mut s = Standing::new("x".into(), 600, 0);
        s.start(0, 0).unwrap();
        let now = 5 * 3600;
        assert!(s.next <= now);
        s.start(now, 0).unwrap();
        assert_eq!(s.next, now + 600);
        assert!(s.next > now);
    }

    #[test]
    fn parses_and_reads() {
        assert_eq!(parse_every("30m"), Some(1800));
        assert_eq!(parse_every("every 2h"), Some(7200));
        assert_eq!(parse_every("15"), Some(900));
        assert_eq!(parse_every("soon"), None);
        assert!(says_nothing(" NOTHING.\n"));
        assert!(says_nothing("**Nothing**"));
        assert!(!says_nothing("Nothing changed, but tests fail"));
        assert_eq!(span(5400), "1h30");
    }
}
