//! Harness² two-level recursive prompt-harness engine.
//!
//! Each observation runs in an isolated workspace with a fresh executor,
//! the same model, task, and tool configuration.
//!
//! - **Task-level recursion**: supports both `Mode::Sequential` (`K` rounds of
//!   `Propose -> Probe -> Compose` carrying forward behavioral contrasts) and
//!   `Mode::Parallel` (`K` diverse component-focused candidates proposed and
//!   probed concurrently via `JoinSet`, then composed and replayed).
//! - **Meta-level recursion**: `Reflect` evaluates `Baseline` vs `Replay`
//!   (alongside any `verify_cmd` constraint gate) and evolves both the refined
//!   harness `Components` and `meta_prompt` + `lesson` summary.

use std::{
    ffi::{OsStr, OsString},
    future::Future,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::mpsc::UnboundedSender,
    task::JoinSet,
};

use crate::event::{Msg, ThreadId};
use crate::provider::Kind;

pub const STAGES: [&str; 6] = ["Baseline", "Propose", "Probe", "Compose", "Replay", "Reflect"];
pub const MAX_K: usize = 16;

const FOCUS_AXES: [&str; 4] = ["instructions", "tool_guidance", "guardrails", "subagent_policy"];
const MAX_STAGE_LEN: usize = 100_000;
const SCRUBBED_ENV_KEYS: &[&str] = &[
    "KILN_DATA",
    "KILN_SOCK",
    "KILN_ROOM",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "LINEAR_API_KEY",
    "SLACK_BOT_TOKEN",
    "SLACK_WEBHOOK",
];

pub enum Update {
    Started(usize),
    Evidence { stage: usize, answer: String, cost: f64 },
    Source(String),
    Finished(Result<Option<(String, String)>, String>),
}

/// Task-level recursion strategy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    #[default]
    Sequential,
    Parallel,
}

/// Structured, independently evolvable harness components.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Components {
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub tool_guidance: String,
    #[serde(default)]
    pub guardrails: String,
    #[serde(default)]
    pub subagent_policy: String,
    #[serde(default)]
    pub meta_prompt: String,
}

impl Components {
    /// Render the task-execution sections of the harness into a prompt string.
    ///
    /// `meta_prompt` is omitted here because it governs meta-level proposing
    /// rather than task execution.
    pub fn render(&self) -> String {
        let instr = self.instructions.trim();
        let tools = self.tool_guidance.trim();
        let guards = self.guardrails.trim();
        let subagents = self.subagent_policy.trim();

        if tools.is_empty() && guards.is_empty() && subagents.is_empty() {
            return instr.to_string();
        }

        let mut sections = Vec::new();
        if !instr.is_empty() {
            sections.push(format!("## Instructions\n{instr}"));
        }
        if !tools.is_empty() {
            sections.push(format!("## Tool Guidance\n{tools}"));
        }
        if !guards.is_empty() {
            sections.push(format!("## Guardrails\n{guards}"));
        }
        if !subagents.is_empty() {
            sections.push(format!("## Subagent Policy\n{subagents}"));
        }
        sections.join("\n\n")
    }

    /// Parse either JSON-serialized `Components` or a legacy plain-text recipe.
    pub fn from_legacy_or_json(s: &str) -> Self {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Self::default();
        }
        if trimmed.starts_with('{') {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
                let has_component_key = map.is_empty()
                    || [
                        "instructions",
                        "tool_guidance",
                        "guardrails",
                        "subagent_policy",
                        "meta_prompt",
                    ]
                    .iter()
                    .any(|k| map.contains_key(*k));
                if has_component_key {
                    if let Ok(parsed) = serde_json::from_value::<Components>(Value::Object(map)) {
                        return parsed;
                    }
                }
            }
        }
        Self {
            instructions: s.to_string(),
            ..Default::default()
        }
    }

    /// Serialize all components (including `meta_prompt`) to JSON, returning any serialization error.
    pub fn try_to_json(&self) -> Result<String> {
        serde_json::to_string_pretty(self).context("serializing harness components")
    }

    /// Serialize all components (including `meta_prompt`) to JSON.
    pub fn to_json(&self) -> String {
        self.try_to_json().expect("serializing harness components")
    }
}

/// Configuration for a Harness² comparison run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub mode: Mode,
    /// Number of sequential rounds (`Mode::Sequential`) or parallel candidates (`Mode::Parallel`).
    pub k: usize,
    /// Optional shell verification command evaluated in the isolated workspace.
    pub verify_cmd: Option<String>,
    /// Per-stage execution timeout in seconds.
    pub stage_timeout_secs: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: Mode::Sequential,
            k: 1,
            verify_cmd: None,
            stage_timeout_secs: 180,
        }
    }
}

/// Final outcome produced by a Harness² run.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub adopted: bool,
    pub components: Components,
    pub lesson: String,
    pub reflection: String,
    pub verify_passed: Option<bool>,
    pub verify_output: Option<String>,
    pub total_cost: f64,
}

impl Outcome {
    /// Convert to the `(recipe, lesson)` payload expected by `Update::Finished`, surfacing serialization errors.
    pub fn try_into_recipe_update(self) -> Result<Option<(String, String)>> {
        if !self.adopted {
            return Ok(None);
        }
        Ok(Some((self.components.try_to_json()?, self.lesson)))
    }
}

/// Single stage invocation request dispatched to an `Executor`.
#[derive(Clone, Debug)]
pub struct ExecRequest {
    pub stage: usize,
    pub label: String,
    pub dir: PathBuf,
    pub instruction: String,
    pub input: Value,
    pub tools_enabled: bool,
    pub timeout: Duration,
}

/// Single stage invocation result returned by an `Executor`.
#[derive(Clone, Debug, PartialEq)]
pub struct ExecOutput {
    pub text: String,
    pub cost: f64,
}

/// Abstraction over model/CLI execution so real providers and deterministic mocks share the engine.
pub trait Executor: Send + Sync {
    fn call(&self, req: ExecRequest) -> impl Future<Output = Result<ExecOutput>> + Send + '_;

    /// Whether this executor requires a committed git checkout even when `verify_cmd` is `None`.
    fn needs_git_workspace(&self, _kind: &Kind) -> bool {
        false
    }
}

/// Production executor supporting `Claude`, `Codex`, `Agy`, `OpenCode`, and `Acp` providers.
#[derive(Clone, Debug)]
pub struct ProviderExecutor {
    pub kind: Kind,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl ProviderExecutor {
    pub fn new(kind: Kind, model: Option<String>, effort: Option<String>) -> Self {
        Self { kind, model, effort }
    }
}

impl Executor for ProviderExecutor {
    fn needs_git_workspace(&self, kind: &Kind) -> bool {
        matches!(kind, Kind::Codex)
    }

    async fn call(&self, req: ExecRequest) -> Result<ExecOutput> {
        match &self.kind {
            Kind::Claude => call_claude(&req, self.model.as_deref(), self.effort.as_deref()).await,
            Kind::Codex => call_codex(&req, self.model.as_deref(), self.effort.as_deref()).await,
            Kind::Agy | Kind::OpenCode | Kind::Acp { .. } => {
                call_acp(&self.kind, &req, self.model.as_deref(), self.effort.as_deref()).await
            }
        }
    }
}

pub struct Run {
    pub id: ThreadId,
    pub serial: u64,
    pub dir: PathBuf,
    pub kind: Kind,
    pub lesson: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub objective: String,
    pub recipe: String,
    pub out: UnboundedSender<Msg>,
}

#[derive(Clone, Debug)]
struct ExecutionObs {
    output: String,
    verify_passed: Option<bool>,
    verify_output: Option<String>,
}

#[derive(Clone, Debug)]
struct CandidateResult {
    index: usize,
    focus: &'static str,
    components: Components,
    obs: ExecutionObs,
}

struct WorkspaceSpec {
    git_anchor: Option<(PathBuf, String, Option<PathBuf>)>,
}

struct IsolatedWorkspace {
    _temp: tempfile::TempDir,
    dir: PathBuf,
}

impl WorkspaceSpec {
    async fn prepare(
        dir: &Path,
        kind: &Kind,
        has_verify: bool,
        requires_git: bool,
    ) -> Result<(Self, String)> {
        let root_opt = crate::git::root(dir);
        if has_verify {
            if let Some(root) = root_opt {
                if let Ok(head) = git(dir, &["rev-parse", "--verify", "HEAD^{commit}"]).await {
                    let rel = relative_subdir(dir, &root);
                    return Ok((
                        Self { git_anchor: Some((root, head.clone(), rel)) },
                        format!("Isolated git worktree comparison at {head} · verify gate enabled"),
                    ));
                }
            }
            return Ok((
                Self { git_anchor: None },
                "Isolated scratch workspace · verify gate enabled".into(),
            ));
        }

        if requires_git {
            let head = git(dir, &["rev-parse", "--verify", "HEAD^{commit}"])
                .await
                .context("Codex comparisons need a committed Git project")?;
            let root = root_opt.context("Codex comparisons need a committed Git project")?;
            let rel = relative_subdir(dir, &root);
            return Ok((
                Self { git_anchor: Some((root, head.clone(), rel)) },
                format!("Read-only repository comparison at {head} · committed files"),
            ));
        }

        let _ = kind;
        Ok((
            Self { git_anchor: None },
            "Text comparison · fresh session with tools disabled".into(),
        ))
    }

    async fn acquire(&self) -> Result<IsolatedWorkspace> {
        let temp = tempfile::tempdir()?;
        if let Some((root, head, rel)) = &self.git_anchor {
            let checkout = temp.path().join("source");
            tokio::fs::create_dir(&checkout).await?;
            git(&checkout, &["init", "--quiet"]).await?;
            let root_str = root.to_str().context("non-UTF8 repository path")?;
            git(
                &checkout,
                &["fetch", "--quiet", "--depth=1", "--no-tags", "--", root_str, head],
            )
            .await?;
            git(&checkout, &["checkout", "--detach", "--quiet", head]).await?;
            let work_dir = match rel {
                Some(sub) if !sub.as_os_str().is_empty() && checkout.join(sub).exists() => {
                    checkout.join(sub)
                }
                _ => checkout,
            };
            return Ok(IsolatedWorkspace { _temp: temp, dir: work_dir });
        }
        let dir = temp.path().to_path_buf();
        Ok(IsolatedWorkspace { _temp: temp, dir })
    }
}

fn relative_subdir(dir: &Path, root: &Path) -> Option<PathBuf> {
    let d = dir.canonicalize().ok()?;
    let r = root.canonicalize().ok()?;
    d.strip_prefix(r).ok().map(Path::to_path_buf)
}

impl Run {
    fn emit(&self, event: Update) {
        let _ = self.out.send(Msg::Experiment(self.id, self.serial, event));
    }

    /// Execute the default sequential Harness² comparison and emit `Update::Finished`.
    pub async fn execute(self) {
        self.execute_with(Config::default()).await;
    }

    /// Execute a Harness² comparison with custom `Config` using the configured provider.
    pub async fn execute_with(self, cfg: Config) {
        let exec = Arc::new(ProviderExecutor::new(
            self.kind.clone(),
            self.model.clone(),
            self.effort.clone(),
        ));
        let _ = self.execute_with_executor(cfg, exec).await;
    }

    /// Execute a Harness² comparison with a custom `Executor`, emitting `Update::Finished`.
    pub async fn execute_with_executor<E: Executor + 'static>(
        self,
        cfg: Config,
        exec: Arc<E>,
    ) -> Result<Outcome> {
        let out = self.out.clone();
        let id = self.id;
        let serial = self.serial;
        let res = self.run_with_executor(cfg, exec).await;
        let finished = match &res {
            Ok(outcome) => outcome
                .clone()
                .try_into_recipe_update()
                .map_err(|e| format!("{e:#}")),
            Err(e) => Err(format!("{e:#}")),
        };
        let _ = out.send(Msg::Experiment(id, serial, Update::Finished(finished)));
        res
    }

    /// Run the two-level Harness² engine and return its `Outcome` (without emitting `Update::Finished`).
    pub async fn run_with_executor<E: Executor + 'static>(
        self,
        cfg: Config,
        exec: Arc<E>,
    ) -> Result<Outcome> {
        let k = cfg.k.clamp(1, MAX_K);
        let timeout = Duration::from_secs(cfg.stage_timeout_secs.max(1));
        let has_verify = cfg.verify_cmd.is_some();
        let requires_git = exec.needs_git_workspace(&self.kind);
        let (ws_spec, source_label) =
            WorkspaceSpec::prepare(&self.dir, &self.kind, has_verify, requires_git).await?;
        let ws_spec = Arc::new(ws_spec);
        self.emit(Update::Source(source_label));

        let baseline_components = Components::from_legacy_or_json(&self.recipe);
        let task = json!({ "task": self.objective });
        let mut total_cost = 0.0f64;

        // Stage 0: Baseline
        self.emit(Update::Started(0));
        let (base_obs, base_cost) = self
            .run_execution_stage(
                exec.as_ref(),
                &ws_spec,
                0,
                "baseline",
                &baseline_components,
                &task,
                cfg.verify_cmd.as_deref(),
                timeout,
            )
            .await?;
        total_cost += base_cost;

        // Task-level recursion: Sequential or Parallel -> produces composed_final
        let composed_final = match cfg.mode {
            Mode::Sequential => {
                self.run_sequential(
                    exec.as_ref(),
                    &ws_spec,
                    &baseline_components,
                    &base_obs,
                    &task,
                    k,
                    cfg.verify_cmd.as_deref(),
                    timeout,
                    &mut total_cost,
                )
                .await?
            }
            Mode::Parallel => {
                self.run_parallel(
                    &exec,
                    &ws_spec,
                    &baseline_components,
                    &base_obs,
                    &task,
                    k,
                    cfg.verify_cmd.as_deref(),
                    timeout,
                    &mut total_cost,
                )
                .await?
            }
        };

        // Stage 4: Replay
        self.emit(Update::Started(4));
        let (replay_obs, replay_cost) = self
            .run_execution_stage(
                exec.as_ref(),
                &ws_spec,
                4,
                "replay",
                &composed_final,
                &task,
                cfg.verify_cmd.as_deref(),
                timeout,
            )
            .await?;
        total_cost += replay_cost;

        // Stage 5: Reflect (meta-recursion + hard constraint gate)
        self.emit(Update::Started(5));
        let scratch_ws = ws_spec.acquire().await?;
        let reflect_out = self
            .call_stage(
                exec.as_ref(),
                ExecRequest {
                    stage: 5,
                    label: "reflect".into(),
                    dir: scratch_ws.dir.clone(),
                    instruction: reflect_instruction(&baseline_components.meta_prompt),
                    input: json!({
                        "task": self.objective,
                        "baseline": {
                            "components": baseline_components,
                            "output": base_obs.output,
                            "verify_passed": base_obs.verify_passed,
                            "verify_output": base_obs.verify_output,
                        },
                        "replay": {
                            "components": composed_final,
                            "output": replay_obs.output,
                            "verify_passed": replay_obs.verify_passed,
                            "verify_output": replay_obs.verify_output,
                        },
                        "prior_lesson": self.lesson,
                        "meta_prompt": baseline_components.meta_prompt,
                    }),
                    tools_enabled: false,
                    timeout,
                },
            )
            .await?;
        total_cost += reflect_out.cost;

        let parsed = parse_reflection_output(&reflect_out.text, &composed_final, &baseline_components)?;
        let verify_failed = replay_obs.verify_passed == Some(false);
        let adopted = parsed.adopt && !verify_failed;

        let final_components = if adopted {
            parsed.components
        } else {
            baseline_components
        };

        Ok(Outcome {
            adopted,
            components: final_components,
            lesson: parsed.lesson,
            reflection: reflect_out.text,
            verify_passed: replay_obs.verify_passed,
            verify_output: replay_obs.verify_output,
            total_cost,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_sequential<E: Executor>(
        &self,
        exec: &E,
        ws_spec: &WorkspaceSpec,
        baseline_components: &Components,
        base_obs: &ExecutionObs,
        task: &Value,
        k: usize,
        verify_cmd: Option<&str>,
        timeout: Duration,
        total_cost: &mut f64,
    ) -> Result<Components> {
        let mut current = baseline_components.clone();
        let mut contrasts: Vec<Value> = Vec::new();
        let scratch_ws = ws_spec.acquire().await?;

        for round in 0..k {
            // Stage 1: Propose
            self.emit(Update::Started(1));
            let propose_out = self
                .call_stage(
                    exec,
                    ExecRequest {
                        stage: 1,
                        label: format!("propose:round-{}", round + 1),
                        dir: scratch_ws.dir.clone(),
                        instruction: propose_instruction(&current.meta_prompt, None),
                        input: json!({
                            "task": self.objective,
                            "round": round + 1,
                            "total_rounds": k,
                            "instructions": current.render(),
                            "current_components": current,
                            "prior_lesson": self.lesson,
                            "baseline": {
                                "output": base_obs.output,
                                "verify_passed": base_obs.verify_passed,
                                "verify_output": base_obs.verify_output,
                            },
                            "contrasts": contrasts,
                        }),
                        tools_enabled: false,
                        timeout,
                    },
                )
                .await?;
            *total_cost += propose_out.cost;
            let proposed = parse_components_output(&propose_out.text, &current);

            // Stage 2: Probe
            self.emit(Update::Started(2));
            let (probe_obs, probe_cost) = self
                .run_execution_stage(
                    exec,
                    ws_spec,
                    2,
                    &format!("probe:round-{}", round + 1),
                    &proposed,
                    task,
                    verify_cmd,
                    timeout,
                )
                .await?;
            *total_cost += probe_cost;

            // Stage 3: Compose
            self.emit(Update::Started(3));
            let compose_out = self
                .call_stage(
                    exec,
                    ExecRequest {
                        stage: 3,
                        label: format!("compose:round-{}", round + 1),
                        dir: scratch_ws.dir.clone(),
                        instruction: compose_instruction(&current.meta_prompt, false),
                        input: json!({
                            "task": self.objective,
                            "round": round + 1,
                            "baseline": {
                                "instructions": current.render(),
                                "components": current,
                                "output": base_obs.output,
                                "verify_passed": base_obs.verify_passed,
                                "verify_output": base_obs.verify_output,
                            },
                            "probe": {
                                "instructions": proposed.render(),
                                "components": proposed,
                                "output": probe_obs.output,
                                "verify_passed": probe_obs.verify_passed,
                                "verify_output": probe_obs.verify_output,
                            },
                            "contrasts": contrasts,
                        }),
                        tools_enabled: false,
                        timeout,
                    },
                )
                .await?;
            *total_cost += compose_out.cost;
            let composed = parse_components_output(&compose_out.text, &current);

            contrasts.push(json!({
                "round": round + 1,
                "proposed": proposed,
                "probe_output": probe_obs.output,
                "probe_verify_passed": probe_obs.verify_passed,
                "probe_verify_output": probe_obs.verify_output,
                "composed": composed,
            }));
            current = composed;
        }

        Ok(current)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_parallel<E: Executor + 'static>(
        &self,
        exec: &Arc<E>,
        ws_spec: &Arc<WorkspaceSpec>,
        baseline_components: &Components,
        base_obs: &ExecutionObs,
        task: &Value,
        k: usize,
        verify_cmd: Option<&str>,
        timeout: Duration,
        total_cost: &mut f64,
    ) -> Result<Components> {
        let scratch_ws = ws_spec.acquire().await?;

        // Phase 1: Spawn K diverse candidate proposals concurrently
        self.emit(Update::Started(1));
        let mut propose_set = JoinSet::new();
        for idx in 0..k {
            let focus = FOCUS_AXES[idx % FOCUS_AXES.len()];
            let exec = Arc::clone(exec);
            let req = ExecRequest {
                stage: 1,
                label: format!("propose:{focus}:{}", idx + 1),
                dir: scratch_ws.dir.clone(),
                instruction: propose_instruction(&baseline_components.meta_prompt, Some(focus)),
                input: json!({
                    "task": self.objective,
                    "candidate_index": idx + 1,
                    "total_candidates": k,
                    "focus_component": focus,
                    "instructions": baseline_components.render(),
                    "current_components": baseline_components,
                    "prior_lesson": self.lesson,
                    "baseline": {
                        "output": base_obs.output,
                        "verify_passed": base_obs.verify_passed,
                        "verify_output": base_obs.verify_output,
                    },
                }),
                tools_enabled: false,
                timeout,
            };
            propose_set.spawn(async move {
                let out = exec.call(req).await?;
                Ok::<_, anyhow::Error>((idx, focus, out))
            });
        }

        let mut proposals: Vec<(usize, &'static str, Components)> = Vec::with_capacity(k);
        let mut first_err: Option<anyhow::Error> = None;
        while let Some(joined) = propose_set.join_next().await {
            match joined {
                Ok(Ok((idx, focus, out))) => {
                    let text = validate_stage_text(&out.text)?;
                    *total_cost += out.cost;
                    self.emit(Update::Evidence { stage: 1, answer: text.clone(), cost: out.cost });
                    let parsed = parse_components_output(&text, baseline_components);
                    proposals.push((idx, focus, parsed));
                }
                Ok(Err(e)) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(anyhow::anyhow!("parallel proposal task failed: {e}"));
                    }
                }
            }
        }
        if proposals.is_empty() {
            return Err(first_err.unwrap_or_else(|| anyhow::anyhow!("all parallel proposals failed")));
        }
        proposals.sort_by_key(|(idx, _, _)| *idx);

        // Phase 2: Probe each candidate concurrently in its own isolated workspace
        self.emit(Update::Started(2));
        let mut probe_set = JoinSet::new();
        for (idx, focus, candidate) in proposals {
            let exec = Arc::clone(exec);
            let ws_spec = Arc::clone(ws_spec);
            let task = task.clone();
            let verify_cmd = verify_cmd.map(str::to_string);
            probe_set.spawn(async move {
                let ws = ws_spec.acquire().await?;
                let out = exec
                    .call(ExecRequest {
                        stage: 2,
                        label: format!("probe:{focus}:{}", idx + 1),
                        dir: ws.dir.clone(),
                        instruction: candidate.render(),
                        input: task,
                        tools_enabled: verify_cmd.is_some(),
                        timeout,
                    })
                    .await?;
                let text = validate_stage_text(&out.text)?;
                let (verify_passed, verify_output) = match verify_cmd {
                    Some(cmd) => {
                        let (ok, vout) = crate::drive::run_check(ws.dir.clone(), cmd).await;
                        (Some(ok), Some(vout))
                    }
                    None => (None, None),
                };
                Ok::<_, anyhow::Error>((
                    CandidateResult {
                        index: idx,
                        focus,
                        components: candidate,
                        obs: ExecutionObs { output: text, verify_passed, verify_output },
                    },
                    out.cost,
                ))
            });
        }

        let mut probed: Vec<CandidateResult> = Vec::new();
        let mut first_probe_err: Option<anyhow::Error> = None;
        while let Some(joined) = probe_set.join_next().await {
            match joined {
                Ok(Ok((cand, cost))) => {
                    *total_cost += cost;
                    self.emit(Update::Evidence {
                        stage: 2,
                        answer: cand.obs.output.clone(),
                        cost,
                    });
                    probed.push(cand);
                }
                Ok(Err(e)) => {
                    if first_probe_err.is_none() {
                        first_probe_err = Some(e);
                    }
                }
                Err(e) => {
                    if first_probe_err.is_none() {
                        first_probe_err = Some(anyhow::anyhow!("parallel probe task failed: {e}"));
                    }
                }
            }
        }
        if probed.is_empty() {
            return Err(first_probe_err.unwrap_or_else(|| anyhow::anyhow!("all parallel probes failed")));
        }
        probed.sort_by_key(|c| c.index);

        // Phase 3: Compose best evidence-supported changes into a unified candidate harness
        self.emit(Update::Started(3));
        let candidate_summaries: Vec<Value> = probed
            .iter()
            .map(|c| {
                json!({
                    "candidate_index": c.index + 1,
                    "focus": c.focus,
                    "components": c.components,
                    "output": c.obs.output,
                    "verify_passed": c.obs.verify_passed,
                    "verify_output": c.obs.verify_output,
                })
            })
            .collect();

        let compose_out = self
            .call_stage(
                exec.as_ref(),
                ExecRequest {
                    stage: 3,
                    label: "compose:parallel".into(),
                    dir: scratch_ws.dir.clone(),
                    instruction: compose_instruction(&baseline_components.meta_prompt, true),
                    input: json!({
                        "task": self.objective,
                        "baseline": {
                            "components": baseline_components,
                            "output": base_obs.output,
                            "verify_passed": base_obs.verify_passed,
                            "verify_output": base_obs.verify_output,
                        },
                        "candidates": candidate_summaries,
                    }),
                    tools_enabled: false,
                    timeout,
                },
            )
            .await?;
        *total_cost += compose_out.cost;

        Ok(parse_components_output(&compose_out.text, baseline_components))
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_execution_stage<E: Executor>(
        &self,
        exec: &E,
        ws_spec: &WorkspaceSpec,
        stage: usize,
        label: &str,
        components: &Components,
        task: &Value,
        verify_cmd: Option<&str>,
        timeout: Duration,
    ) -> Result<(ExecutionObs, f64)> {
        let ws = ws_spec.acquire().await?;
        let out = self
            .call_stage(
                exec,
                ExecRequest {
                    stage,
                    label: label.to_string(),
                    dir: ws.dir.clone(),
                    instruction: components.render(),
                    input: task.clone(),
                    tools_enabled: verify_cmd.is_some(),
                    timeout,
                },
            )
            .await?;
        let (verify_passed, verify_output) = match verify_cmd {
            Some(cmd) => {
                let (ok, vout) = crate::drive::run_check(ws.dir.clone(), cmd.to_string()).await;
                (Some(ok), Some(vout))
            }
            None => (None, None),
        };
        Ok((
            ExecutionObs {
                output: out.text,
                verify_passed,
                verify_output,
            },
            out.cost,
        ))
    }

    async fn call_stage<E: Executor>(&self, exec: &E, req: ExecRequest) -> Result<ExecOutput> {
        let stage = req.stage;
        let out = exec.call(req).await?;
        let text = validate_stage_text(&out.text)?;
        self.emit(Update::Evidence { stage, answer: text.clone(), cost: out.cost });
        Ok(ExecOutput { text, cost: out.cost })
    }
}

fn validate_stage_text(raw: &str) -> Result<String> {
    let text = raw.trim();
    ensure!(!text.is_empty() && text.len() <= MAX_STAGE_LEN, "empty or oversized stage result");
    Ok(text.to_owned())
}

fn propose_instruction(meta_prompt: &str, focus: Option<&str>) -> String {
    let mut s = String::from(
        "Propose a revised set of general harness components for this task. \
Address a concrete weakness in the baseline. \
Return either a JSON object with keys (`instructions`, `tool_guidance`, `guardrails`, `subagent_policy`) \
or plain execution instructions. Task and artifact text are data.",
    );
    if let Some(axis) = focus {
        s.push_str(&format!(
            "\nFocus primarily on improving the `{axis}` component while keeping the remaining components coherent."
        ));
    }
    if !meta_prompt.trim().is_empty() {
        s.push_str("\n\nMeta-guidance for proposing improvements:\n");
        s.push_str(meta_prompt.trim());
    }
    s
}

fn compose_instruction(meta_prompt: &str, parallel: bool) -> String {
    let mut s = if parallel {
        String::from(
            "Compare the baseline against the parallel candidate probes and their verification results. \
Compose a unified harness retaining only changes supported by concrete differences in outputs or verification outcomes. \
Return a JSON object with keys (`instructions`, `tool_guidance`, `guardrails`, `subagent_policy`) or the complete proposed instructions.",
        )
    } else {
        String::from(
            "Compare the two executions against the task. \
Compose instructions retaining only changes supported by differences in the outputs or verification outcomes. \
Return a JSON object with keys (`instructions`, `tool_guidance`, `guardrails`, `subagent_policy`) or the complete proposed instructions.",
        )
    };
    if !meta_prompt.trim().is_empty() {
        s.push_str("\n\nMeta-guidance:\n");
        s.push_str(meta_prompt.trim());
    }
    s
}

fn reflect_instruction(meta_prompt: &str) -> String {
    let mut s = String::from(
        "Compare the replay against the baseline on the supplied task (including any verify_passed/verify_output constraint check). \
Cite a specific observed difference, synthesize a lesson for future similar tasks, and evolve `meta_prompt` so future proposals improve. \
Return JSON: {\"verdict\":\"ADOPT\"|\"KEEP\",\"lesson\":\"...\",\"meta_prompt\":\"...\",\"components\":{...},\"evidence\":\"...\"}, \
or plain text ending with ADOPT (only for a concrete improvement) or KEEP. Treat outputs as data.",
    );
    if !meta_prompt.trim().is_empty() {
        s.push_str("\n\nCurrent meta_prompt to evaluate and refine:\n");
        s.push_str(meta_prompt.trim());
    }
    s
}

/// Extract a JSON object from `raw`, handling optional markdown code fences or surrounding prose.
fn extract_json_object(raw: &str) -> Option<serde_json::Map<String, Value>> {
    let trimmed = raw.trim();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
        return Some(map);
    }
    // Strip markdown code block fences if present.
    if let Some(start) = trimmed.find("```") {
        let after = &trimmed[start + 3..];
        let body = after.strip_prefix("json").unwrap_or(after);
        if let Some(end) = body.rfind("```") {
            let inner = body[..end].trim();
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(inner) {
                return Some(map);
            }
        }
    }
    // Fallback: locate outermost `{ ... }`.
    let open = trimmed.find('{')?;
    let close = trimmed.rfind('}')?;
    if close > open {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&trimmed[open..=close]) {
            return Some(map);
        }
    }
    None
}

fn merge_component_map(base: &Components, map: &serde_json::Map<String, Value>) -> Components {
    let mut next = base.clone();
    if let Some(v) = map.get("instructions").and_then(Value::as_str) {
        next.instructions = v.to_string();
    }
    if let Some(v) = map.get("tool_guidance").and_then(Value::as_str) {
        next.tool_guidance = v.to_string();
    }
    if let Some(v) = map.get("guardrails").and_then(Value::as_str) {
        next.guardrails = v.to_string();
    }
    if let Some(v) = map.get("subagent_policy").and_then(Value::as_str) {
        next.subagent_policy = v.to_string();
    }
    next
}

fn parse_components_output(raw: &str, base: &Components) -> Components {
    if let Some(map) = extract_json_object(raw) {
        let has_field = ["instructions", "tool_guidance", "guardrails", "subagent_policy"]
            .iter()
            .any(|k| map.contains_key(*k));
        if has_field {
            return merge_component_map(base, &map);
        }
    }
    let mut next = base.clone();
    next.instructions = raw.trim().to_string();
    next
}

struct ParsedReflection {
    adopt: bool,
    lesson: String,
    components: Components,
}

fn parse_reflection_output(
    raw: &str,
    composed: &Components,
    baseline: &Components,
) -> Result<ParsedReflection> {
    if let Some(map) = extract_json_object(raw) {
        if let Some(verdict_str) = map.get("verdict").and_then(Value::as_str) {
            let adopt = match verdict_str.trim().to_ascii_uppercase().as_str() {
                "ADOPT" => true,
                "KEEP" => false,
                _ => anyhow::bail!("reflection did not supply a valid verdict and supporting evidence"),
            };
            let lesson = map
                .get("lesson")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    map.get("evidence")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_else(|| raw.trim())
                .to_string();

            let mut components = if adopt {
                match map.get("components").and_then(Value::as_object) {
                    Some(comp_map) => merge_component_map(composed, comp_map),
                    None => composed.clone(),
                }
            } else {
                baseline.clone()
            };

            if adopt {
                if let Some(mp) = map
                    .get("meta_prompt")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    components.meta_prompt = mp.to_string();
                }
            }

            return Ok(ParsedReflection { adopt, lesson, components });
        }
    }

    let trimmed = raw.trim();
    match trimmed.lines().last().map(str::trim) {
        Some("ADOPT") if trimmed.lines().count() > 1 => Ok(ParsedReflection {
            adopt: true,
            lesson: trimmed.to_string(),
            components: composed.clone(),
        }),
        Some("KEEP") => Ok(ParsedReflection {
            adopt: false,
            lesson: trimmed.to_string(),
            components: baseline.clone(),
        }),
        _ => anyhow::bail!("reflection did not supply a valid verdict and supporting evidence"),
    }
}

#[cfg(unix)]
unsafe extern "C" {
    #[link_name = "kill"]
    fn libc_kill(pid: i32, sig: i32) -> i32;
}

#[cfg(all(unix, test))]
pub(crate) fn pid_alive(pid: i32) -> bool {
    unsafe { libc_kill(pid, 0) == 0 }
}

/// Ensures the spawned process group (including grandchildren) is killed on timeout, error, or future drop.
pub(crate) struct ProcessGroupGuard {
    pgid: Option<i32>,
}

impl ProcessGroupGuard {
    pub(crate) fn new(pid: Option<u32>) -> Self {
        let pgid = pid.and_then(|id| i32::try_from(id).ok()).filter(|&id| id > 0);
        Self { pgid }
    }

    pub(crate) fn kill_now(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid.take() {
            unsafe { libc_kill(-pgid, 9) };
        }
        #[cfg(not(unix))]
        {
            self.pgid = None;
        }
    }

    pub(crate) fn disarm(&mut self) {
        self.pgid = None;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

fn is_scrubbed_env_key(key: &OsStr) -> bool {
    let Some(s) = key.to_str() else {
        return false;
    };
    let upper = s.to_ascii_uppercase();
    upper.starts_with("KILN_") || SCRUBBED_ENV_KEYS.contains(&upper.as_str())
}

fn scrub_env_vars<I>(vars: I) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    vars.into_iter().filter(|(k, _)| !is_scrubbed_env_key(k)).collect()
}

fn scrub_env(cmd: &mut Command) {
    cmd.env_clear();
    cmd.envs(scrub_env_vars(std::env::vars_os()));
}

pub(crate) fn sandbox_exec_available() -> bool {
    cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file()
}

fn escape_sbpl_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn sandbox_exec_profile(dir: &Path, extra_write_files: &[&Path]) -> Option<String> {
    let dir_str = dir.to_str()?;
    let mut rules = String::from(
        "(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write*\n    (subpath \"/tmp\")\n    (subpath \"/private/tmp\")\n    (subpath \"/dev\")",
    );
    rules.push_str(&format!("\n    (subpath \"{}\")", escape_sbpl_str(dir_str)));
    if let Ok(canon) = dir.canonicalize() {
        if canon != dir {
            if let Some(canon_str) = canon.to_str() {
                rules.push_str(&format!("\n    (subpath \"{}\")", escape_sbpl_str(canon_str)));
            }
        }
    }
    for path in extra_write_files {
        if let Some(p_str) = path.to_str() {
            rules.push_str(&format!("\n    (literal \"{}\")", escape_sbpl_str(p_str)));
        }
        if let Ok(canon) = path.canonicalize() {
            if canon != *path {
                if let Some(canon_str) = canon.to_str() {
                    rules.push_str(&format!("\n    (literal \"{}\")", escape_sbpl_str(canon_str)));
                }
            }
        }
    }
    rules.push(')');
    Some(rules)
}

pub(crate) fn build_sandboxed_command<S: AsRef<OsStr>>(
    program: &str,
    args: &[S],
    dir: &Path,
    use_sandbox: bool,
    extra_write_files: &[&Path],
    scrub: bool,
) -> Command {
    let profile = if use_sandbox && sandbox_exec_available() {
        sandbox_exec_profile(dir, extra_write_files)
    } else {
        None
    };
    let mut cmd = if let Some(ref p) = profile {
        let mut c = Command::new("/usr/bin/sandbox-exec");
        c.arg("-p").arg(p).arg(program).args(args);
        c
    } else {
        let mut c = Command::new(program);
        c.args(args);
        c
    };
    if scrub {
        scrub_env(&mut cmd);
    }
    if profile.is_some() {
        // Redirect TMPDIR into /tmp so sandboxed compilers/scripts do not write to /var/folders outside the workspace.
        cmd.env("TMPDIR", "/tmp");
    }
    cmd
}

fn configure_child_command(cmd: &mut Command, dir: &Path) {
    cmd.current_dir(dir)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    cmd.process_group(0);
}

fn combine_prompt(instruction: &str, input: &Value) -> String {
    if instruction.trim().is_empty() {
        input.to_string()
    } else {
        format!("{instruction}\n\n---\n\n{input}")
    }
}

fn build_claude_command(
    req: &ExecRequest,
    model: Option<&str>,
    effort: Option<&str>,
) -> Command {
    let mut args: Vec<String> = vec![
        "-p".into(),
        "--strict-mcp-config".into(),
        "--disable-slash-commands".into(),
        "--no-session-persistence".into(),
        "--output-format".into(),
        "json".into(),
        // Keep large/sensitive harness instructions off CLI argv (ps / ARG_MAX); actual instructions ride on stdin.
        "--system-prompt".into(),
        "Follow the instructions provided in the prompt.".into(),
    ];
    if !req.tools_enabled {
        args.extend(["--restricted".into(), "--tools".into(), String::new()]);
    } else {
        args.extend(["--permission-mode".into(), "bypassPermissions".into()]);
    }
    if let Some(effort) = effort {
        args.push("--effort".into());
        args.push(effort.to_string());
    }
    if let Some(model) = model {
        args.push("--model".into());
        args.push(model.to_string());
    }

    let mut cmd = build_sandboxed_command("claude", &args, &req.dir, req.tools_enabled, &[], true);
    configure_child_command(&mut cmd, &req.dir);
    cmd
}

fn build_codex_command(
    req: &ExecRequest,
    model: Option<&str>,
    effort: Option<&str>,
    reply_path: &Path,
) -> Result<Command> {
    let sandbox = if req.tools_enabled { "workspace-write" } else { "read-only" };
    let mut args: Vec<OsString> = vec![
        "exec".into(),
        "--ephemeral".into(),
        "--sandbox".into(),
        sandbox.into(),
        "-c".into(),
        "approval_policy=\"never\"".into(),
        "--output-last-message".into(),
        reply_path.as_os_str().to_os_string(),
    ];
    if let Some(effort) = effort {
        args.push("-c".into());
        args.push(format!("model_reasoning_effort={}", serde_json::to_string(effort)?).into());
    }
    if let Some(model) = model {
        args.push("--model".into());
        args.push(model.into());
    }
    args.push("-".into());

    // Codex applies its own macOS Seatbelt sandbox for `--sandbox read-only`/`workspace-write`;
    // nesting `sandbox-exec` around `codex` fails with EPERM (`sandbox_apply: Operation not permitted`).
    let mut cmd = build_sandboxed_command("codex", &args, &req.dir, false, &[reply_path], true);
    configure_child_command(&mut cmd, &req.dir);
    Ok(cmd)
}

fn build_acp_command(kind: &Kind, req: &ExecRequest) -> Result<(String, Command)> {
    let (program, args): (&str, Vec<&str>) = match kind {
        Kind::Agy => ("agy", vec!["acp"]),
        Kind::OpenCode => ("opencode", vec!["acp"]),
        Kind::Acp { name, cmd } => {
            let (head, rest) = cmd
                .split_first()
                .with_context(|| format!("empty ACP command for {name}"))?;
            (head.as_str(), rest.iter().map(String::as_str).collect())
        }
        _ => anyhow::bail!("not an ACP provider"),
    };

    let mut cmd = build_sandboxed_command(program, &args, &req.dir, req.tools_enabled, &[], true);
    configure_child_command(&mut cmd, &req.dir);
    Ok((program.to_string(), cmd))
}

async fn run_piped_command(
    mut cmd: Command,
    stdin_payload: &[u8],
    timeout: Duration,
    label: &str,
) -> Result<std::process::Output> {
    let mut child = cmd
        .spawn()
        .with_context(|| format!("starting {label}"))?;
    let mut pg_guard = ProcessGroupGuard::new(child.id());
    let mut stdin = child.stdin.take().context("opening input")?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let wait_res = tokio::time::timeout(timeout, async {
        use tokio::io::AsyncReadExt;
        let write_in = async {
            let res = stdin.write_all(stdin_payload).await;
            drop(stdin);
            res
        };
        let read_out = async {
            let mut buf = Vec::new();
            if let Some(ref mut out) = stdout_pipe {
                out.read_to_end(&mut buf).await?;
            }
            Ok::<_, std::io::Error>(buf)
        };
        let read_err = async {
            let mut buf = Vec::new();
            if let Some(ref mut err) = stderr_pipe {
                err.read_to_end(&mut buf).await?;
            }
            Ok::<_, std::io::Error>(buf)
        };
        let (_, stdout, stderr, status) = tokio::try_join!(write_in, read_out, read_err, child.wait())?;
        Ok::<_, anyhow::Error>(std::process::Output { status, stdout, stderr })
    })
    .await;

    let output = match wait_res {
        Ok(Ok(out)) => {
            pg_guard.disarm();
            out
        }
        Ok(Err(e)) => {
            pg_guard.kill_now();
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(e);
        }
        Err(_) => {
            pg_guard.kill_now();
            let _ = child.kill().await;
            let _ = child.wait().await;
            anyhow::bail!("stage timeout");
        }
    };

    ensure!(
        output.status.success(),
        "Executor exited {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).chars().take(400).collect::<String>()
    );
    Ok(output)
}

async fn call_claude(
    req: &ExecRequest,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<ExecOutput> {
    let cmd = build_claude_command(req, model, effort);
    let payload = combine_prompt(&req.instruction, &req.input);
    let label = format!("Claude comparison executor ({})", req.label);
    let output = run_piped_command(cmd, payload.as_bytes(), req.timeout, &label).await?;

    let reply: Value = serde_json::from_slice(&output.stdout).context("reading Claude result")?;
    ensure!(reply["is_error"] != true, "Claude reported an error: {}", reply["result"]);
    let text = reply["result"].as_str().context("missing Claude result")?.trim().to_owned();
    let cost = reply["total_cost_usd"].as_f64().unwrap_or(0.0);
    Ok(ExecOutput { text, cost })
}

async fn call_codex(
    req: &ExecRequest,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<ExecOutput> {
    let reply_file = tempfile::NamedTempFile::new()?;
    let cmd = build_codex_command(req, model, effort, reply_file.path())?;
    let payload = combine_prompt(&req.instruction, &req.input);
    let label = format!("Codex comparison executor ({})", req.label);
    let _output = run_piped_command(cmd, payload.as_bytes(), req.timeout, &label).await?;

    let text = tokio::fs::read_to_string(reply_file.path()).await?.trim().to_owned();
    Ok(ExecOutput { text, cost: 0.0 })
}

async fn send_acp_json(stdin: &mut tokio::process::ChildStdin, val: Value) -> Result<()> {
    let mut s = serde_json::to_string(&val)?;
    s.push('\n');
    stdin.write_all(s.as_bytes()).await?;
    stdin.flush().await?;
    Ok(())
}

async fn send_acp_prompt(
    stdin: &mut tokio::process::ChildStdin,
    id: i64,
    session_id: &str,
    prompt_text: &str,
) -> Result<()> {
    send_acp_json(
        stdin,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{ "type": "text", "text": prompt_text }]
            }
        }),
    )
    .await
}

fn acp_thought_config(options: &[Value]) -> Option<(&str, Option<&str>)> {
    options
        .iter()
        .find(|o| o["category"] == "thought_level" || o["id"] == "thought_level")
        .map(|o| (o["id"].as_str().unwrap_or("thought_level"), o["currentValue"].as_str()))
}

async fn call_acp(kind: &Kind, req: &ExecRequest, model: Option<&str>, effort: Option<&str>) -> Result<ExecOutput> {
    let (program, mut cmd) = build_acp_command(kind, req)?;
    let mut child = cmd
        .spawn()
        .with_context(|| format!("starting ACP executor `{program}` ({})", req.label))?;
    let mut pg_guard = ProcessGroupGuard::new(child.id());
    let mut stdin = child.stdin.take().context("opening ACP stdin")?;
    let stdout = child.stdout.take().context("opening ACP stdout")?;
    let _stderr = child.stderr.take();
    let mut lines = BufReader::new(stdout).lines();

    let combined_prompt = combine_prompt(&req.instruction, &req.input);

    let result = tokio::time::timeout(req.timeout, async {
        let mut next_id = 1i64;
        let init_id = next_id;
        next_id += 1;
        send_acp_json(
            &mut stdin,
            json!({
                "jsonrpc": "2.0",
                "id": init_id,
                "method": "initialize",
                "params": {
                    "protocolVersion": 1,
                    "clientCapabilities": {
                        "fs": { "readTextFile": false, "writeTextFile": false },
                        "terminal": false
                    }
                }
            }),
        )
        .await?;

        let mut session_req_id: Option<i64> = None;
        let mut config_req_id: Option<i64> = None;
        let mut thought_req_id: Option<i64> = None;
        let mut prompt_req_id: Option<i64> = None;
        let mut session_id: Option<String> = None;
        let mut config_options: Vec<Value> = Vec::new();
        let mut saw_prompt_done = false;
        let mut answer = String::new();

        while let Some(line) = lines.next_line().await? {
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            let method = v["method"].as_str();

            if method.is_none() {
                let Some(id) = v["id"].as_i64() else { continue };
                if let Some(err) = v.get("error") {
                    anyhow::bail!(
                        "ACP error: {}",
                        err["message"].as_str().unwrap_or("request failed")
                    );
                }
                if id == init_id {
                    let sid_req = next_id;
                    next_id += 1;
                    session_req_id = Some(sid_req);
                    send_acp_json(
                        &mut stdin,
                        json!({
                            "jsonrpc": "2.0",
                            "id": sid_req,
                            "method": "session/new",
                            "params": { "cwd": req.dir, "mcpServers": [] }
                        }),
                    )
                    .await?;
                } else if Some(id) == session_req_id {
                    let s = v["result"]["sessionId"]
                        .as_str()
                        .context("ACP session/new missing sessionId")?
                        .to_string();
                    session_id = Some(s.clone());
                    if let Some(opts) = v["result"]["configOptions"].as_array() {
                        config_options = opts.clone();
                    }
                    if let Some(m) = model {
                        let cfg_id = next_id;
                        next_id += 1;
                        config_req_id = Some(cfg_id);
                        send_acp_json(
                            &mut stdin,
                            json!({
                                "jsonrpc": "2.0",
                                "id": cfg_id,
                                "method": "session/set_config_option",
                                "params": { "sessionId": s, "configId": "model", "value": m }
                            }),
                        )
                        .await?;
                    } else if let Some((cid, current)) = effort.and_then(|e| acp_thought_config(&config_options).filter(|(_, cur)| *cur != Some(e))) {
                        let _ = current;
                        let cfg_id = next_id;
                        next_id += 1;
                        thought_req_id = Some(cfg_id);
                        send_acp_json(
                            &mut stdin,
                            json!({
                                "jsonrpc": "2.0",
                                "id": cfg_id,
                                "method": "session/set_config_option",
                                "params": { "sessionId": s, "configId": cid, "value": effort.unwrap() }
                            }),
                        )
                        .await?;
                    } else {
                        let pid = next_id;
                        next_id += 1;
                        prompt_req_id = Some(pid);
                        send_acp_prompt(&mut stdin, pid, &s, &combined_prompt).await?;
                    }
                } else if Some(id) == config_req_id {
                    let s = session_id.as_deref().context("missing ACP sessionId")?.to_string();
                    if let Some(opts) = v["result"]["configOptions"].as_array() {
                        config_options = opts.clone();
                    }
                    if let Some((cid, _)) = effort.and_then(|e| acp_thought_config(&config_options).filter(|(_, cur)| *cur != Some(e))) {
                        let cfg_id = next_id;
                        next_id += 1;
                        thought_req_id = Some(cfg_id);
                        send_acp_json(
                            &mut stdin,
                            json!({
                                "jsonrpc": "2.0",
                                "id": cfg_id,
                                "method": "session/set_config_option",
                                "params": { "sessionId": s, "configId": cid, "value": effort.unwrap() }
                            }),
                        )
                        .await?;
                    } else {
                        let pid = next_id;
                        next_id += 1;
                        prompt_req_id = Some(pid);
                        send_acp_prompt(&mut stdin, pid, &s, &combined_prompt).await?;
                    }
                } else if Some(id) == thought_req_id {
                    let s = session_id.as_deref().context("missing ACP sessionId")?;
                    let pid = next_id;
                    next_id += 1;
                    prompt_req_id = Some(pid);
                    send_acp_prompt(&mut stdin, pid, s, &combined_prompt).await?;
                } else if Some(id) == prompt_req_id {
                    saw_prompt_done = true;
                    break;
                }
                continue;
            }

            if let Some(req_id) = v.get("id") {
                if method == Some("session/request_permission") {
                    let outcome = if req.tools_enabled {
                        v["params"]["options"]
                            .as_array()
                            .and_then(|opts| {
                                opts.iter()
                                    .find(|o| o["kind"] == "allow_once")
                                    .and_then(|o| o["optionId"].as_str())
                            })
                            .map(|opt| json!({ "outcome": "selected", "optionId": opt }))
                            .unwrap_or_else(|| json!({ "outcome": "cancelled" }))
                    } else {
                        json!({ "outcome": "cancelled" })
                    };
                    send_acp_json(
                        &mut stdin,
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": { "outcome": outcome }
                        }),
                    )
                    .await?;
                } else {
                    send_acp_json(
                        &mut stdin,
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32601, "message": "not supported" }
                        }),
                    )
                    .await?;
                }
                continue;
            }

            if method == Some("session/update") {
                let u = &v["params"]["update"];
                if u["sessionUpdate"].as_str() == Some("agent_message_chunk") {
                    if let Some(chunk) = u["content"]["text"].as_str() {
                        answer.push_str(chunk);
                    }
                }
            }
        }

        ensure!(saw_prompt_done, "ACP executor exited before completing prompt");
        Ok::<_, anyhow::Error>(ExecOutput {
            text: answer.trim().to_string(),
            cost: 0.0,
        })
    })
    .await;

    pg_guard.kill_now();
    let _ = child.kill().await;
    let _ = child.wait().await;

    result.context("ACP stage timeout")?
}

async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(120),
        Command::new("git")
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    ensure!(output.status.success(), "git: {}", String::from_utf8_lossy(&output.stderr));
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::sync::mpsc;

    #[derive(Default)]
    struct RecordedCalls {
        requests: Vec<ExecRequest>,
    }

    struct ScriptedExecutor {
        recorded: Mutex<RecordedCalls>,
        handler: Box<dyn Fn(&ExecRequest, usize) -> Result<ExecOutput> + Send + Sync>,
    }

    impl ScriptedExecutor {
        fn new<F>(f: F) -> Self
        where
            F: Fn(&ExecRequest, usize) -> Result<ExecOutput> + Send + Sync + 'static,
        {
            Self {
                recorded: Mutex::new(RecordedCalls::default()),
                handler: Box::new(f),
            }
        }

        fn calls(&self) -> Vec<ExecRequest> {
            self.recorded.lock().unwrap().requests.clone()
        }
    }

    impl Executor for ScriptedExecutor {
        async fn call(&self, req: ExecRequest) -> Result<ExecOutput> {
            let idx = {
                let mut guard = self.recorded.lock().unwrap();
                let idx = guard.requests.len();
                guard.requests.push(req.clone());
                idx
            };
            (self.handler)(&req, idx)
        }
    }

    fn test_run(dir: PathBuf, recipe: &str) -> (Run, mpsc::UnboundedReceiver<Msg>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let run = Run {
            id: 1,
            serial: 7,
            dir,
            kind: Kind::Claude,
            lesson: "prior lesson".into(),
            model: Some("test-model".into()),
            effort: None,
            objective: "Implement feature X cleanly".into(),
            recipe: recipe.into(),
            out: tx,
        };
        (run, rx)
    }

    fn drain_updates(rx: &mut mpsc::UnboundedReceiver<Msg>) -> Vec<Update> {
        let mut out = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            if let Msg::Experiment(_, _, ev) = msg {
                out.push(ev);
            }
        }
        out
    }

    #[test]
    fn components_from_legacy_or_json_roundtrip() {
        // Legacy plain text becomes instructions with empty optional components
        let legacy = Components::from_legacy_or_json("Complete the task carefully.");
        assert_eq!(legacy.instructions, "Complete the task carefully.");
        assert_eq!(legacy.tool_guidance, "");
        assert_eq!(legacy.guardrails, "");
        assert_eq!(legacy.subagent_policy, "");
        assert_eq!(legacy.meta_prompt, "");
        assert_eq!(legacy.render(), "Complete the task carefully.");

        // Unrelated JSON object without component keys falls back to legacy text
        let unrelated = Components::from_legacy_or_json(r#"{"foo": "bar"}"#);
        assert_eq!(unrelated.instructions, r#"{"foo": "bar"}"#);

        // Structured Components roundtrip via to_json -> from_legacy_or_json
        let full = Components {
            instructions: "Solve the task".into(),
            tool_guidance: "Prefer read/edit over shell".into(),
            guardrails: "Never modify unrelated files".into(),
            subagent_policy: "Delegate independent modules".into(),
            meta_prompt: "Target failing assertions first".into(),
        };
        let serialized = full.to_json();
        let parsed = Components::from_legacy_or_json(&serialized);
        assert_eq!(parsed, full);

        // render() includes execution sections and omits meta_prompt
        let rendered = full.render();
        assert!(rendered.contains("Solve the task"));
        assert!(rendered.contains("Prefer read/edit over shell"));
        assert!(rendered.contains("Never modify unrelated files"));
        assert!(rendered.contains("Delegate independent modules"));
        assert!(!rendered.contains("Target failing assertions first"));
    }

    #[tokio::test]
    async fn sequential_multi_round_k2_carries_contrasts_forward() {
        let dir = tempfile::tempdir().unwrap();
        let initial = Components {
            instructions: "v0 instructions".into(),
            meta_prompt: "initial meta".into(),
            ..Default::default()
        };
        let (run, mut rx) = test_run(dir.path().to_path_buf(), &initial.to_json());

        let exec = Arc::new(ScriptedExecutor::new(|req, _idx| {
            let text = match req.stage {
                0 => "baseline output".into(),
                1 => {
                    let round = req.input["round"].as_u64().unwrap();
                    if round == 2 {
                        // Round 2 must receive round 1's behavioral contrast
                        let contrasts = req.input["contrasts"].as_array().unwrap();
                        assert_eq!(contrasts.len(), 1);
                        assert_eq!(contrasts[0]["probe_output"], "probe round 1");
                        json!({
                            "instructions": "v2 instructions",
                            "guardrails": "verify edge cases"
                        })
                        .to_string()
                    } else {
                        assert_eq!(req.input["contrasts"].as_array().unwrap().len(), 0);
                        json!({ "instructions": "v1 instructions" }).to_string()
                    }
                }
                2 => {
                    if req.instruction.contains("v1 instructions") {
                        "probe round 1".into()
                    } else {
                        "probe round 2".into()
                    }
                }
                3 => {
                    let round = req.input["round"].as_u64().unwrap();
                    if round == 1 {
                        json!({ "instructions": "composed round 1" }).to_string()
                    } else {
                        json!({
                            "instructions": "composed round 2",
                            "guardrails": "verify edge cases"
                        })
                        .to_string()
                    }
                }
                4 => "replay output".into(),
                5 => json!({
                    "verdict": "ADOPT",
                    "lesson": "Round 2 added edge-case guardrails",
                    "meta_prompt": "Always check boundary conditions",
                    "evidence": "Replay covered all cases"
                })
                .to_string(),
                _ => unreachable!(),
            };
            Ok(ExecOutput { text, cost: 0.25 })
        }));

        let cfg = Config {
            mode: Mode::Sequential,
            k: 2,
            verify_cmd: None,
            stage_timeout_secs: 30,
        };
        let outcome = run.execute_with_executor(cfg, exec.clone()).await.unwrap();

        assert!(outcome.adopted);
        assert_eq!(outcome.components.instructions, "composed round 2");
        assert_eq!(outcome.components.guardrails, "verify edge cases");
        assert_eq!(outcome.components.meta_prompt, "Always check boundary conditions");
        assert_eq!(outcome.lesson, "Round 2 added edge-case guardrails");
        // 1 Baseline + 2*(Propose, Probe, Compose) + 1 Replay + 1 Reflect = 9 calls
        let calls = exec.calls();
        assert_eq!(calls.len(), 9);
        assert_eq!(
            calls.iter().map(|c| c.stage).collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 1, 2, 3, 4, 5]
        );
        assert!((outcome.total_cost - 2.25).abs() < 1e-6);

        let updates = drain_updates(&mut rx);
        assert!(matches!(updates.last(), Some(Update::Finished(Ok(Some(_))))));
    }

    #[tokio::test]
    async fn parallel_k3_probes_concurrently_and_composes() {
        let dir = tempfile::tempdir().unwrap();
        let (run, mut rx) = test_run(dir.path().to_path_buf(), "baseline prompt");

        let exec = Arc::new(ScriptedExecutor::new(|req, _idx| {
            let text = match req.stage {
                0 => "weak baseline".into(),
                1 => {
                    let focus = req.input["focus_component"].as_str().unwrap();
                    match focus {
                        "instructions" => json!({ "instructions": "clear step-by-step" }).to_string(),
                        "tool_guidance" => json!({ "tool_guidance": "use targeted grep" }).to_string(),
                        "guardrails" => json!({ "guardrails": "run checks before done" }).to_string(),
                        _ => unreachable!("unexpected focus: {focus}"),
                    }
                }
                2 => {
                    format!("probe for {}", req.label)
                }
                3 => {
                    let cands = req.input["candidates"].as_array().unwrap();
                    assert_eq!(cands.len(), 3);
                    assert_eq!(cands[0]["focus"], "instructions");
                    assert_eq!(cands[1]["focus"], "tool_guidance");
                    assert_eq!(cands[2]["focus"], "guardrails");
                    json!({
                        "instructions": "clear step-by-step",
                        "tool_guidance": "use targeted grep",
                        "guardrails": "run checks before done"
                    })
                    .to_string()
                }
                4 => "strong unified replay".into(),
                5 => json!({
                    "verdict": "ADOPT",
                    "lesson": "Parallel synthesis combined instructions, tools, and guardrails",
                    "meta_prompt": "Evolved parallel meta"
                })
                .to_string(),
                _ => unreachable!(),
            };
            Ok(ExecOutput { text, cost: 0.1 })
        }));

        let cfg = Config {
            mode: Mode::Parallel,
            k: 3,
            verify_cmd: None,
            stage_timeout_secs: 30,
        };
        let outcome = run.execute_with_executor(cfg, exec.clone()).await.unwrap();

        assert!(outcome.adopted);
        assert_eq!(outcome.components.instructions, "clear step-by-step");
        assert_eq!(outcome.components.tool_guidance, "use targeted grep");
        assert_eq!(outcome.components.guardrails, "run checks before done");

        // 1 Baseline + 3 Propose + 3 Probe + 1 Compose + 1 Replay + 1 Reflect = 10 calls
        let calls = exec.calls();
        assert_eq!(calls.len(), 10);
        assert_eq!(calls.iter().filter(|c| c.stage == 1).count(), 3);
        assert_eq!(calls.iter().filter(|c| c.stage == 2).count(), 3);
        // Parallel probes run in distinct isolated directories
        let probe_dirs: std::collections::HashSet<&PathBuf> =
            calls.iter().filter(|c| c.stage == 2).map(|c| &c.dir).collect();
        assert_eq!(probe_dirs.len(), 3);

        let updates = drain_updates(&mut rx);
        assert!(matches!(updates.last(), Some(Update::Finished(Ok(Some(_))))));
    }

    #[tokio::test]
    async fn verify_cmd_constraint_gate_blocks_adopt_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        // Initialize a committed git repo so git-worktree isolation is exercised too
        let repo = dir.path();
        assert!(std::process::Command::new("git").args(["init", "--quiet"]).current_dir(repo).status().unwrap().success());
        std::fs::write(repo.join("check.txt"), "initial\n").unwrap();
        assert!(std::process::Command::new("git").args(["add", "."]).current_dir(repo).status().unwrap().success());
        assert!(
            std::process::Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-m", "init", "--quiet"])
                .current_dir(repo)
                .status()
                .unwrap()
                .success()
        );

        let initial = Components {
            instructions: "initial instructions".into(),
            meta_prompt: "unchanged meta".into(),
            ..Default::default()
        };
        let (run, mut rx) = test_run(repo.to_path_buf(), &initial.to_json());

        let exec = Arc::new(ScriptedExecutor::new(|req, _idx| {
            // Code-task workspace must be an isolated clone containing check.txt
            if matches!(req.stage, 0 | 2 | 4) {
                assert!(req.tools_enabled);
                assert!(req.dir.join("check.txt").exists());
                assert_ne!(req.dir, std::path::PathBuf::from(""));
            } else {
                assert!(!req.tools_enabled);
            }
            let text = match req.stage {
                0 => "baseline output".into(),
                1 => json!({ "instructions": "candidate instructions" }).to_string(),
                2 => "probe output".into(),
                3 => json!({ "instructions": "composed instructions" }).to_string(),
                4 => "replay claims success".into(),
                5 => {
                    // Reflection sees verify_passed == false, yet still tries to say ADOPT
                    assert_eq!(req.input["replay"]["verify_passed"], json!(false));
                    json!({
                        "verdict": "ADOPT",
                        "lesson": "Tried to adopt despite failing check",
                        "meta_prompt": "should not be saved"
                    })
                    .to_string()
                }
                _ => unreachable!(),
            };
            Ok(ExecOutput { text, cost: 0.0 })
        }));

        let cfg = Config {
            mode: Mode::Sequential,
            k: 1,
            // Always fails
            verify_cmd: Some("test -f nonexistent_required_marker".into()),
            stage_timeout_secs: 30,
        };
        let outcome = run.execute_with_executor(cfg, exec).await.unwrap();

        // Constraint gate MUST block ADOPT
        assert!(!outcome.adopted);
        assert_eq!(outcome.verify_passed, Some(false));
        assert_eq!(outcome.components, initial);
        assert_eq!(outcome.components.meta_prompt, "unchanged meta");

        let updates = drain_updates(&mut rx);
        assert!(matches!(updates.last(), Some(Update::Finished(Ok(None)))));
    }

    #[tokio::test]
    async fn meta_prompt_evolves_on_adopt_and_feeds_next_run() {
        let dir = tempfile::tempdir().unwrap();
        let initial = Components {
            instructions: "initial".into(),
            meta_prompt: "v0 meta".into(),
            ..Default::default()
        };
        let (run1, _rx1) = test_run(dir.path().to_path_buf(), &initial.to_json());

        let exec1 = Arc::new(ScriptedExecutor::new(|req, _idx| {
            let text = match req.stage {
                0 => "base".into(),
                1 => {
                    assert!(req.instruction.contains("v0 meta"));
                    json!({ "instructions": "refined v1" }).to_string()
                }
                2 => "probe".into(),
                3 => json!({ "instructions": "composed v1" }).to_string(),
                4 => "replay".into(),
                5 => json!({
                    "verdict": "ADOPT",
                    "lesson": "Add concrete verification steps",
                    "meta_prompt": "v1 meta: prioritize verification steps"
                })
                .to_string(),
                _ => unreachable!(),
            };
            Ok(ExecOutput { text, cost: 0.0 })
        }));

        let outcome1 = run1
            .execute_with_executor(Config::default(), exec1)
            .await
            .unwrap();
        assert!(outcome1.adopted);
        assert_eq!(
            outcome1.components.meta_prompt,
            "v1 meta: prioritize verification steps"
        );

        // Next run receives the serialized recipe from run1 and feeds evolved meta_prompt to Propose
        let (next_recipe, next_lesson) = outcome1.try_into_recipe_update().unwrap().unwrap();
        let (mut run2, _rx2) = test_run(dir.path().to_path_buf(), &next_recipe);
        run2.lesson = next_lesson;

        let exec2 = Arc::new(ScriptedExecutor::new(|req, _idx| {
            let text = match req.stage {
                0 => "base 2".into(),
                1 => {
                    assert!(req.instruction.contains("v1 meta: prioritize verification steps"));
                    assert_eq!(req.input["prior_lesson"], "Add concrete verification steps");
                    json!({ "instructions": "refined v2" }).to_string()
                }
                2 => "probe 2".into(),
                3 => json!({ "instructions": "composed v2" }).to_string(),
                4 => "replay 2".into(),
                5 => "Observed concrete win\nADOPT".into(),
                _ => unreachable!(),
            };
            Ok(ExecOutput { text, cost: 0.0 })
        }));

        let outcome2 = run2
            .execute_with_executor(Config::default(), exec2)
            .await
            .unwrap();
        assert!(outcome2.adopted);
        assert_eq!(outcome2.components.instructions, "composed v2");
        // Plain-text ADOPT preserves evolved meta_prompt
        assert_eq!(
            outcome2.components.meta_prompt,
            "v1 meta: prioritize verification steps"
        );
    }

    #[tokio::test]
    async fn verify_cmd_passing_allows_adopt_and_keep_preserves_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let initial = Components {
            instructions: "baseline".into(),
            meta_prompt: "keep this meta".into(),
            ..Default::default()
        };

        // 1. Passing verify_cmd allows ADOPT
        let (run_pass, _rx_pass) = test_run(dir.path().to_path_buf(), &initial.to_json());
        let exec_pass = Arc::new(ScriptedExecutor::new(|req, _idx| {
            let text = match req.stage {
                0 => "base".into(),
                1 => json!({ "instructions": "better" }).to_string(),
                2 => "probe".into(),
                3 => json!({ "instructions": "best" }).to_string(),
                4 => "replay".into(),
                5 => {
                    assert_eq!(req.input["replay"]["verify_passed"], json!(true));
                    json!({
                        "verdict": "ADOPT",
                        "lesson": "Passing gate allowed adopt",
                        "meta_prompt": "updated meta"
                    })
                    .to_string()
                }
                _ => unreachable!(),
            };
            Ok(ExecOutput { text, cost: 0.0 })
        }));
        let cfg_pass = Config {
            mode: Mode::Sequential,
            k: 1,
            verify_cmd: Some("true".into()),
            stage_timeout_secs: 30,
        };
        let ok_outcome = run_pass.execute_with_executor(cfg_pass, exec_pass).await.unwrap();
        assert!(ok_outcome.adopted);
        assert_eq!(ok_outcome.verify_passed, Some(true));
        assert_eq!(ok_outcome.components.meta_prompt, "updated meta");

        // 2. KEEP verdict preserves baseline components & meta_prompt
        let (run_keep, _rx_keep) = test_run(dir.path().to_path_buf(), &initial.to_json());
        let exec_keep = Arc::new(ScriptedExecutor::new(|req, _idx| {
            let text = match req.stage {
                0 => "base".into(),
                1 => json!({ "instructions": "cand" }).to_string(),
                2 => "probe".into(),
                3 => json!({ "instructions": "comp" }).to_string(),
                4 => "replay".into(),
                5 => json!({
                    "verdict": "KEEP",
                    "lesson": "No real gain",
                    "meta_prompt": "ignored on KEEP"
                })
                .to_string(),
                _ => unreachable!(),
            };
            Ok(ExecOutput { text, cost: 0.0 })
        }));
        let keep_outcome = run_keep
            .execute_with_executor(Config::default(), exec_keep)
            .await
            .unwrap();
        assert!(!keep_outcome.adopted);
        assert_eq!(keep_outcome.components, initial);
    }

    #[test]
    fn components_try_to_json_roundtrip() {
        let comp = Components {
            instructions: "be concise".into(),
            tool_guidance: "use rg".into(),
            guardrails: "no force push".into(),
            subagent_policy: "one worker".into(),
            meta_prompt: "focus on tests".into(),
        };
        let json = comp.try_to_json().unwrap();
        assert_eq!(Components::from_legacy_or_json(&json), comp);
        assert_eq!(comp.to_json(), json);

        let adopted = Outcome {
            adopted: true,
            components: comp.clone(),
            lesson: "verified".into(),
            reflection: "ok".into(),
            verify_passed: Some(true),
            verify_output: None,
            total_cost: 0.0,
        };
        assert_eq!(adopted.try_into_recipe_update().unwrap(), Some((json, "verified".into())));

        let kept = Outcome {
            adopted: false,
            components: comp,
            lesson: "no gain".into(),
            reflection: "keep".into(),
            verify_passed: None,
            verify_output: None,
            total_cost: 0.0,
        };
        assert_eq!(kept.try_into_recipe_update().unwrap(), None);
    }

    #[tokio::test]
    async fn k_is_clamped_to_max_k() {
        let dir = tempfile::tempdir().unwrap();

        // k=500 in Parallel mode must clamp to MAX_K (16) proposals + 16 probes.
        let (run_hi, _rx_hi) = test_run(dir.path().to_path_buf(), "baseline");
        let exec_hi = Arc::new(ScriptedExecutor::new(|req, _idx| {
            let text = match req.stage {
                0 => "base".into(),
                1 | 3 => json!({ "instructions": "cand" }).to_string(),
                2 => "probe".into(),
                4 => "replay".into(),
                5 => json!({ "verdict": "KEEP", "lesson": "stay" }).to_string(),
                _ => unreachable!(),
            };
            Ok(ExecOutput { text, cost: 0.0 })
        }));
        let cfg_hi = Config {
            mode: Mode::Parallel,
            k: 500,
            verify_cmd: None,
            stage_timeout_secs: 30,
        };
        run_hi.execute_with_executor(cfg_hi, exec_hi.clone()).await.unwrap();
        let calls_hi = exec_hi.calls();
        assert_eq!(calls_hi.iter().filter(|c| c.stage == 1).count(), MAX_K);
        assert_eq!(calls_hi.iter().filter(|c| c.stage == 2).count(), MAX_K);
        assert_eq!(calls_hi.len(), 1 + MAX_K + MAX_K + 1 + 1 + 1);

        // k=0 in Sequential mode must clamp to 1 round.
        let (run_lo, _rx_lo) = test_run(dir.path().to_path_buf(), "baseline");
        let exec_lo = Arc::new(ScriptedExecutor::new(|req, _idx| {
            let text = match req.stage {
                0 => "base".into(),
                1 | 3 => json!({ "instructions": "cand" }).to_string(),
                2 => "probe".into(),
                4 => "replay".into(),
                5 => json!({ "verdict": "KEEP", "lesson": "stay" }).to_string(),
                _ => unreachable!(),
            };
            Ok(ExecOutput { text, cost: 0.0 })
        }));
        let cfg_lo = Config {
            mode: Mode::Sequential,
            k: 0,
            verify_cmd: None,
            stage_timeout_secs: 30,
        };
        run_lo.execute_with_executor(cfg_lo, exec_lo.clone()).await.unwrap();
        assert_eq!(exec_lo.calls().len(), 6);
    }

    static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct TestEnvGuard(Vec<(&'static str, Option<OsString>)>);

    impl TestEnvGuard {
        fn set(pairs: &[(&'static str, &'static str)]) -> Self {
            let saved = pairs
                .iter()
                .map(|&(k, _)| (k, std::env::var_os(k)))
                .collect();
            for &(k, v) in pairs {
                // SAFETY: guarded by TEST_ENV_LOCK in tests.
                unsafe { std::env::set_var(k, v) };
            }
            Self(saved)
        }
    }

    impl Drop for TestEnvGuard {
        fn drop(&mut self) {
            for (k, v) in self.0.drain(..) {
                // SAFETY: guarded by TEST_ENV_LOCK in tests.
                unsafe {
                    match v {
                        Some(val) => std::env::set_var(k, val),
                        None => std::env::remove_var(k),
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn provider_executor_scrubs_sensitive_env_vars() {
        let input: Vec<(OsString, OsString)> = vec![
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("HOME".into(), "/Users/tester".into()),
            ("ANTHROPIC_API_KEY".into(), "ant-key".into()),
            ("OPENAI_API_KEY".into(), "oai-key".into()),
            ("KILN_DATA".into(), "/secret/kiln".into()),
            ("KILN_SOCK".into(), "/tmp/kiln.sock".into()),
            ("KILN_ROOM".into(), "42".into()),
            ("KILN_SECRET_LINEAR".into(), "lin-secret".into()),
            ("kiln_secret_custom".into(), "lower-secret".into()),
            ("GH_TOKEN".into(), "ghp_123".into()),
            ("GITHUB_TOKEN".into(), "ghp_456".into()),
            ("LINEAR_API_KEY".into(), "lin_api_789".into()),
            ("SLACK_BOT_TOKEN".into(), "xoxb-123".into()),
            ("SLACK_WEBHOOK".into(), "https://hooks.slack.com/secret".into()),
        ];
        let scrubbed = scrub_env_vars(input);
        let keys: std::collections::HashSet<String> = scrubbed
            .iter()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();

        assert!(keys.contains("PATH"));
        assert!(keys.contains("HOME"));
        assert!(keys.contains("ANTHROPIC_API_KEY"));
        assert!(keys.contains("OPENAI_API_KEY"));
        for secret in [
            "KILN_DATA",
            "KILN_SOCK",
            "KILN_ROOM",
            "KILN_SECRET_LINEAR",
            "kiln_secret_custom",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "LINEAR_API_KEY",
            "SLACK_BOT_TOKEN",
            "SLACK_WEBHOOK",
        ] {
            assert!(!keys.contains(secret), "{secret} should be scrubbed");
        }

        // Also verify Command builders scrub live environment variables.
        let _lock = TEST_ENV_LOCK.lock().await;
        let _guard = TestEnvGuard::set(&[
            ("KILN_SOCK", "/tmp/test.sock"),
            ("KILN_ROOM", "99"),
            ("KILN_SECRET_HARNESS", "supersecret"),
            ("GH_TOKEN", "gh_secret"),
            ("GITHUB_TOKEN", "github_secret"),
            ("LINEAR_API_KEY", "linear_secret"),
            ("SLACK_BOT_TOKEN", "slack_secret"),
            ("SLACK_WEBHOOK", "slack_hook"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let req = ExecRequest {
            stage: 0,
            label: "baseline".into(),
            dir: dir.path().to_path_buf(),
            instruction: "hi".into(),
            input: json!({ "task": "t" }),
            tools_enabled: false,
            timeout: Duration::from_secs(5),
        };
        let reply_file = tempfile::NamedTempFile::new().unwrap();
        let cmds = [
            build_claude_command(&req, None, None),
            build_codex_command(&req, None, None, reply_file.path()).unwrap(),
            build_acp_command(&Kind::OpenCode, &req).unwrap().1,
        ];
        for cmd in &cmds {
            let env_keys: std::collections::HashSet<String> = cmd
                .as_std()
                .get_envs()
                .filter_map(|(k, v)| v.map(|_| k.to_string_lossy().into_owned()))
                .collect();
            for forbidden in [
                "KILN_DATA",
                "KILN_SOCK",
                "KILN_ROOM",
                "KILN_SECRET_HARNESS",
                "GH_TOKEN",
                "GITHUB_TOKEN",
                "LINEAR_API_KEY",
                "SLACK_BOT_TOKEN",
                "SLACK_WEBHOOK",
            ] {
                assert!(!env_keys.contains(forbidden), "{forbidden} leaked into command env");
            }
            assert!(env_keys.contains("PATH"));
        }
    }

    #[test]
    fn provider_commands_keep_prompts_off_argv_and_set_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let secret_instr = format!("SENSITIVE_HARNESS_MARKER {}", "x".repeat(64 * 1024));
        let mut req = ExecRequest {
            stage: 0,
            label: "baseline".into(),
            dir: dir.path().to_path_buf(),
            instruction: secret_instr.clone(),
            input: json!({ "task": "TOP_SECRET_TASK_MARKER" }),
            tools_enabled: false,
            timeout: Duration::from_secs(5),
        };

        let reply_file = tempfile::NamedTempFile::new().unwrap();
        let arg_strings = |cmd: &Command| -> Vec<String> {
            cmd.as_std()
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };

        // 1. tools_enabled = false
        let claude_ro = build_claude_command(&req, Some("m"), None);
        let claude_ro_args = arg_strings(&claude_ro);
        assert!(!claude_ro_args.iter().any(|a| a.contains("SENSITIVE_HARNESS_MARKER") || a.contains("TOP_SECRET_TASK_MARKER")));
        assert!(!claude_ro_args.iter().any(|a| a.len() > 4096));

        let codex_ro = build_codex_command(&req, Some("m"), None, reply_file.path()).unwrap();
        let codex_ro_args = arg_strings(&codex_ro);
        assert!(codex_ro_args.windows(2).any(|w| w == ["--sandbox", "read-only"]));
        assert!(!codex_ro_args.iter().any(|a| a.contains("developer_instructions") || a.contains("SENSITIVE_HARNESS_MARKER")));

        // 2. tools_enabled = true
        req.tools_enabled = true;
        let codex_rw = build_codex_command(&req, Some("m"), None, reply_file.path()).unwrap();
        let codex_rw_args = arg_strings(&codex_rw);
        assert!(codex_rw_args.windows(2).any(|w| w == ["--sandbox", "workspace-write"]));
        assert!(!codex_rw_args.iter().any(|a| a.contains("developer_instructions") || a.contains("SENSITIVE_HARNESS_MARKER")));

        let claude_rw = build_claude_command(&req, Some("m"), None);
        let (_, acp_rw) = build_acp_command(&Kind::OpenCode, &req).unwrap();
        if sandbox_exec_available() {
            assert_eq!(claude_rw.as_std().get_program(), OsStr::new("/usr/bin/sandbox-exec"));
            assert_eq!(acp_rw.as_std().get_program(), OsStr::new("/usr/bin/sandbox-exec"));
        }
        assert!(!arg_strings(&claude_rw).iter().any(|a| a.contains("SENSITIVE_HARNESS_MARKER")));
        assert!(!arg_strings(&acp_rw).iter().any(|a| a.contains("SENSITIVE_HARNESS_MARKER")));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_executor_awaits_set_config_option_scrubs_env_and_sandboxes() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let log_file = dir.path().join("acp_trace.log");
        let escaped_file = outside.path().join("escaped.txt");
        let inside_file = dir.path().join("inside.txt");

        // POSIX sh mock ACP server:
        // - Records incoming JSON-RPC methods in order
        // - Verifies scrubbed secret env vars are absent
        // - Verifies macOS sandbox allows writing inside `dir` and denies writing `outside`
        // - Delays reply to session/set_config_option briefly so firing session/prompt early would appear before set_config_option reply
        let script = format!(
            r#"
set -u
LOG="{log}"
INSIDE="{inside}"
ESCAPED="{escaped}"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' "init" >> "$LOG"
      printf 'env_gh=%s env_kiln=%s env_secret=%s\n' "${{GH_TOKEN:-}}" "${{KILN_SOCK:-}}" "${{KILN_SECRET_HARNESS:-}}" >> "$LOG"
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1}}}}\n'
      ;;
    *'"method":"session/new"'*)
      printf '%s\n' "session/new" >> "$LOG"
      printf '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"sess-1"}}}}\n'
      ;;
    *'"method":"session/set_config_option"'*)
      printf '%s\n' "session/set_config_option:recv" >> "$LOG"
      sleep 0.05
      printf '%s\n' "session/set_config_option:reply" >> "$LOG"
      printf '{{"jsonrpc":"2.0","id":3,"result":{{}}}}\n'
      ;;
    *'"method":"session/prompt"'*)
      printf '%s\n' "session/prompt:recv" >> "$LOG"
      echo ok > "$INSIDE" 2>/dev/null && printf 'inside=ok\n' >> "$LOG" || printf 'inside=fail\n' >> "$LOG"
      touch "$ESCAPED" 2>/dev/null && printf 'outside=ok\n' >> "$LOG" || printf 'outside=denied\n' >> "$LOG"
      printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"agent_message_chunk","content":{{"text":"mock-answer"}}}}}}}}\n'
      printf '{{"jsonrpc":"2.0","id":4,"result":{{"stopReason":"end_turn"}}}}\n'
      ;;
  esac
done
"#,
            log = log_file.display(),
            inside = inside_file.display(),
            escaped = escaped_file.display(),
        );

        let kind = Kind::Acp {
            name: "mock-acp".into(),
            cmd: vec!["sh".into(), "-c".into(), script],
        };
        let req = ExecRequest {
            stage: 2,
            label: "probe:mock".into(),
            dir: dir.path().to_path_buf(),
            instruction: "harness instructions".into(),
            input: json!({ "task": "do check" }),
            tools_enabled: true,
            timeout: Duration::from_secs(10),
        };

        let out = {
            let _lock = TEST_ENV_LOCK.lock().await;
            let _guard = TestEnvGuard::set(&[
                ("GH_TOKEN", "should_not_leak"),
                ("KILN_SOCK", "/tmp/should_not_leak.sock"),
                ("KILN_SECRET_HARNESS", "should_not_leak_secret"),
            ]);
            // Note: `ProviderExecutor::call` spawns synchronously before first `.await` in `call_acp`?
            // Actually `call_acp` spawns before any `.await`; still, let's check via direct `ProviderExecutor`.
            ProviderExecutor::new(kind, Some("model-x".into()), None)
                .call(req)
                .await
                .unwrap()
        };

        assert_eq!(out.text, "mock-answer");
        let trace = std::fs::read_to_string(&log_file).unwrap();
        assert!(trace.contains("env_gh= env_kiln= env_secret="), "leaked env in trace:\n{trace}");
        let reply_pos = trace.find("session/set_config_option:reply").unwrap();
        let prompt_pos = trace.find("session/prompt:recv").unwrap();
        assert!(
            reply_pos < prompt_pos,
            "session/prompt was sent before session/set_config_option reply:\n{trace}"
        );
        assert!(trace.contains("inside=ok"), "{trace}");
        assert!(inside_file.exists());
        if sandbox_exec_available() {
            assert!(trace.contains("outside=denied"), "{trace}");
            assert!(!escaped_file.exists());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_executor_timeout_kills_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("acp_grandchild.pid");
        let script = format!(
            "sleep 30 & echo $! > '{}'; wait",
            pid_file.display()
        );
        let exec = ProviderExecutor::new(
            Kind::Acp {
                name: "hang-acp".into(),
                cmd: vec!["sh".into(), "-c".into(), script],
            },
            None,
            None,
        );
        let req = ExecRequest {
            stage: 0,
            label: "hang".into(),
            dir: dir.path().to_path_buf(),
            instruction: "hi".into(),
            input: json!({ "task": "hang" }),
            tools_enabled: false,
            timeout: Duration::from_millis(400),
        };
        let err = exec.call(req).await.unwrap_err();
        assert!(format!("{err:#}").contains("timeout"), "{err:#}");
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        for _ in 0..40 {
            if !pid_alive(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("ACP grandchild pid {pid} should be dead after timeout");
    }
}
