//! Messages that flow between provider tasks, background jobs and the UI.

use serde_json::Value;

pub type ThreadId = u64;

/// One answer the user can give to an approval request.
#[derive(Clone, Debug)]
pub struct Choice {
    pub key: char,
    pub label: String,
    /// Opaque payload the provider adapter knows how to send back.
    pub value: Value,
}

#[derive(Clone, Debug)]
pub struct ApprovalReq {
    /// Opaque token (usually the JSON-RPC request id) the adapter matches on.
    pub token: Value,
    pub title: String,
    pub detail: String,
    pub choices: Vec<Choice>,
    /// The answer that allows this one request and nothing more, when it is a
    /// permission; `None` when it needs the user (a question, a choice of plan).
    pub allow: Option<Value>,
}

/// One rolling plan-usage window.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Window {
    /// "5h", "7d"...
    pub label: String,
    /// 0.0..=1.0 of the window used.
    pub used: f64,
    /// Unix seconds when it resets.
    pub resets: Option<i64>,
}

/// A model an agent offers, for the picker.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub desc: String,
    /// Reasoning levels the model accepts (empty: no choice).
    #[serde(default)]
    pub efforts: Vec<String>,
    #[serde(default)]
    pub default_effort: Option<String>,
}

impl ModelInfo {
    pub fn bare(id: &str) -> ModelInfo {
        ModelInfo { id: id.into(), label: id.into(), desc: String::new(), efforts: Vec::new(), default_effort: None }
    }
}

/// What a provider reports back to the UI.
#[derive(Clone, Debug)]
pub enum AgentEvent {
    /// Process is up; `session` is the provider-side id used for resume.
    /// `resumable`: the session survives a restart, so an idle process may be reaped.
    Ready { session: String, resumable: bool },
    TextDelta(String),
    /// A new assistant message begins: start a new paragraph if text came before.
    Break,
    ThinkingDelta(String),
    ToolStart { id: String, title: String, detail: String },
    ToolEnd { id: String, ok: bool, output: String },
    Approval(ApprovalReq),
    /// The agent itself resolved or withdrew an approval (e.g. turn interrupted).
    ApprovalGone,
    TurnDone { usage: Option<String> },
    /// Spend: `cost` is dollars added since the last report (API-equivalent);
    /// `tokens` is the thread's running token total, when the agent keeps one.
    Spend { cost: f64, tokens: Option<u64> },
    /// Rate-limit / quota line for the status bar.
    Quota(String),
    /// Plan usage windows (the subscription's rolling limits), account-wide.
    Limits(Vec<Window>),
    /// Context window fill, when the agent reports it.
    Context { used: u64, size: u64 },
    /// Models the agent says it can switch to.
    Models(Vec<ModelInfo>),
    Notice(String),
    Error(String),
    Exited(String),
    /// A subagent began. `key` names it in later `Lane`/`LaneDone` events; `tool` is the
    /// parent's tool call that launched it, so its block can open the lane.
    LaneStart { key: String, title: String, agent: String, prompt: String },
    /// Something a subagent did (text, tool start/end, notice, error).
    Lane { key: String, ev: Box<AgentEvent> },
    LaneDone { key: String, ok: bool, summary: String },
    /// The whole turn's diff, when the agent reports one itself (codex).
    TurnDiff,
    /// The agent's own checklist: (step, 0 pending | 1 doing | 2 done).
    Plan(Vec<(String, u8)>),
    /// A command the agent left running in the background. `key` stops it.
    ProcStart { key: String, command: String },
    ProcDone { key: String },
}

/// What the UI asks a provider to do.
#[derive(Clone, Debug)]
pub enum Cmd {
    /// Text plus local image paths. Starts a turn, or waits until the current one ends.
    Prompt { text: String, images: Vec<String> },
    /// Text plus local image paths delivered into the turn that is already running.
    /// Codex uses `turn/steer`. Claude takes a user message in the same turn.
    /// ACP agents (agy, opencode, and the rest) take another `session/prompt`.
    Steer { text: String, images: Vec<String> },
    Interrupt,
    SetModel(String),
    /// Reasoning effort for the next turn and after.
    SetEffort(String),
    Answer { token: Value, value: Value },
    /// Stop a background command by the key from `ProcStart`.
    StopProc(String),
    /// Stop a running subagent lane by the key from `LaneStart`.
    StopLane(String),
}

/// Everything the main loop can receive besides terminal input.
pub enum Msg {
    Explorer(crate::explorer::Update),
    FileTransfer(crate::file_transfer::Update),
    Attachment(anyhow::Result<crate::attachment::Input>),
    Connection(u64, String, crate::connect::Status),
    Routed(ThreadId, u64, AgentEvent),
    Catalog(String, Vec<ModelInfo>),
    Experiment(ThreadId, u64, crate::harness::Update),
    /// Background auto-evolve reflection finished for a room.
    EvolveProposal {
        room: ThreadId,
        serial: u64,
        project: String,
        expected_rev: i64,
        result: Result<Option<(crate::store::HarnessBundle, String)>, String>,
    },
    Agent(ThreadId, AgentEvent),
    /// A fresh turn baseline (a tree id) for a room.
    Base(ThreadId, String),
    /// A diff for a room under the requested diff mode.
    Live(ThreadId, crate::app::DiffMode, String),
    Usage(Vec<crate::usage::Row>, i64),
    Imports(Vec<crate::import::Found>),
    /// Documents found under a folder, for the Docs panel.
    DocList(std::path::PathBuf, Vec<crate::doc::Entry>),
    /// A document loading into the Docs panel (serial of that open).
    Doc(u64, crate::doc::Load),
    Worktrees(Result<Vec<crate::git::Worktree>, String>),
    WorktreeDone { removed: Option<std::path::PathBuf>, res: Result<String, String> },
    GitGraph {
        repo: std::path::PathBuf,
        all_branches: bool,
        hidden: std::collections::BTreeSet<String>,
        res: Result<(Vec<crate::git::GraphCommit>, Vec<crate::git::GraphRow>, Vec<crate::git::GraphRef>), String>,
    },
    GitGraphDetail {
        repo: std::path::PathBuf,
        hash: String,
        res: Result<crate::git::CommitDetail, String>,
    },
    GitBranchDone {
        repo: std::path::PathBuf,
        renamed: Option<(String, String)>,
        res: Result<String, String>,
    },
    GitDone(ThreadId, Result<String, String>),
    /// A goal's check command finished: passed, last lines of output.
    Check(ThreadId, u64, bool, String),
    /// A request from `kiln mcp` over the room socket (agent_start / agent_status).
    Delegate(serde_json::Value, tokio::sync::oneshot::Sender<serde_json::Value>),
    /// Live stdout/stderr chunk from a running `kiln` bash tool call.
    ToolChunk { room: ThreadId, key: String, detail: String, chunk: String },
    /// A running `kiln` bash tool call finished.
    ToolDone { room: ThreadId, key: String },
    /// A line for the person from background work (connection checks).
    Note(String),
    /// A fresh snapshot of GitHub / Linear / Slack / MCP connections.
    Linked(crate::integrations::Linked),
    /// Off-thread transcript search results from SQLite.
    SearchResults { id: u64, query: String, epoch: u64, hits: Vec<crate::store::SearchHit> },
    /// Background update check found a newer release.
    UpdateAvailable(crate::update::ReleaseInfo),
    /// In-app upgrade progress stage update.
    UpdateStage(crate::update::Stage),
    Weather { query: Option<String>, result: Result<crate::weather::LiveWeather, String> },
    FileContents(Result<String, String>),
    SideFile(u64, Result<crate::explorer::Preview, String>),
    SideFilePdfPage { serial: u64, page: usize, result: Result<crate::explorer::Picture, String> },
}
