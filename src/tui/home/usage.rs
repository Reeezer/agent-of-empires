//! Local session cost snapshots for the sidebar.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::{Local, NaiveDate};
use serde::Deserialize;

use crate::session::Instance;
use crate::tui::components::{rendered_width, truncate_to_width};
use crate::tui::worker::Worker;

const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const COST_INTERVAL: Duration = Duration::from_secs(15);
const DOWNLOAD_INTERVAL: Duration = Duration::from_secs(300);
const TRANSCRIPT_TAIL_BYTES: u64 = 1 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
    id: String,
    native_id: String,
    agent: String,
    tool: String,
    profile: String,
    store: Option<PathBuf>,
    sandboxed: bool,
    trashed: bool,
}

impl Request {
    fn for_instance(instance: &Instance) -> Option<Self> {
        let native_id = instance.agent_session_id.as_deref()?;
        if !crate::session::capture::is_valid_session_id(native_id) {
            return None;
        }
        let execution = instance
            .agent_session_binding
            .as_ref()
            .filter(|binding| binding.session_id == native_id)
            .and_then(|binding| binding.execution.as_ref());
        let agent = execution.map_or(instance.tool.as_str(), |source| source.agent.as_str());
        if !matches!(agent, "claude" | "codex") {
            return None;
        }
        let store = if instance.is_sandboxed() {
            instance.capture_store_dir()
        } else {
            execution
                .filter(|source| source.filesystem == "host")
                .and_then(|source| source.stores.first().cloned())
        };
        Some(Self {
            id: instance.id.clone(),
            native_id: native_id.into(),
            agent: agent.into(),
            tool: instance.tool.clone(),
            profile: instance.effective_profile(),
            store,
            sandboxed: instance.is_sandboxed(),
            trashed: instance.trashed_at.is_some(),
        })
    }

    fn store(&self) -> Option<PathBuf> {
        if let Some(store) = &self.store {
            return Some(store.clone());
        }
        if self.sandboxed {
            return None;
        }
        let home = dirs::home_dir()?;
        let config = crate::session::resolve_config_or_warn(&self.profile);
        config
            .session
            .agent_config_dir_for(&self.tool, &home)
            .or_else(|| {
                std::env::var_os(if self.agent == "claude" {
                    "CLAUDE_CONFIG_DIR"
                } else {
                    "CODEX_HOME"
                })
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
            })
            .or_else(|| Some(home.join(format!(".{}", self.agent))))
    }
}

#[derive(Default, Clone)]
struct Context {
    percent: Option<u64>,
    model: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Cost {
    total: f64,
    /// Spent since local midnight; unset when the cost before it could not be read.
    today: Option<f64>,
}

type Snapshots = HashMap<String, (Request, Option<Cost>, Context)>;

pub(super) struct UsagePoller {
    worker: Worker<Vec<Request>, Snapshots>,
    snapshots: Snapshots,
    last_refresh: Option<Instant>,
    pending: bool,
}

impl UsagePoller {
    pub(super) fn new() -> Self {
        Self {
            worker: Worker::spawn("session-usage", collector()),
            snapshots: HashMap::new(),
            last_refresh: None,
            pending: false,
        }
    }

    pub(super) fn refresh(&mut self, instances: impl Iterator<Item = Instance>) {
        if let Ok(snapshots) = self.worker.try_recv() {
            self.snapshots = snapshots;
            self.pending = false;
            self.last_refresh = Some(Instant::now());
        }
        if self.pending
            || self
                .last_refresh
                .is_some_and(|at| at.elapsed() < REFRESH_INTERVAL)
        {
            return;
        }
        let requests: Vec<_> = instances
            .filter_map(|instance| Request::for_instance(&instance))
            .collect();
        if requests.is_empty() {
            return;
        }
        self.worker.request(requests);
        self.pending = true;
    }

    pub(super) fn label(&self, instance: &Instance, width: usize) -> Option<String> {
        let request = Request::for_instance(instance)?;
        let snapshot = self
            .snapshots
            .get(&instance.id)
            .filter(|(original, ..)| &request == original);
        let cost = snapshot.and_then(|(_, cost, _)| *cost);
        let percent = snapshot.and_then(|(.., context)| context.percent);
        let tag = snapshot
            .and_then(|(.., context)| model_tag(&request.agent, context.model.as_deref()?))
            .map(|tag| format!(" {tag}"))
            .filter(|tag| rendered_width(tag) < width)
            .unwrap_or_default();
        let width = width - rendered_width(&tag);
        let today = cost
            .and_then(|cost| cost.today)
            .map(|today| format!(" (+${today:.2})"))
            .unwrap_or_default();
        let cost = cost.map_or_else(|| "cost ?".into(), |cost| format!("${:.2}", cost.total));
        let label = [
            percent.map(|percent| format!("{cost}{today} {percent:02}%")),
            Some(format!("{cost}{today}")),
            percent.map(|percent| format!("{cost} {percent:02}%")),
        ]
        .into_iter()
        .flatten()
        .find(|label| rendered_width(label) <= width)
        .unwrap_or(cost);
        Some(truncate_to_width(&label, width) + &tag)
    }

    #[cfg(test)]
    pub(super) fn seed_for_test(&mut self, instance: &Instance, cost: f64, context: Option<u64>) {
        self.snapshots.insert(
            instance.id.clone(),
            (
                Request::for_instance(instance).unwrap(),
                Some(Cost {
                    total: cost,
                    today: None,
                }),
                Context {
                    percent: context,
                    model: None,
                },
            ),
        );
    }
}

#[derive(Deserialize)]
struct Report {
    session: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    agent: String,
    period: String,
    total_cost: Option<f64>,
    #[serde(default)]
    model_breakdowns: Vec<Pricing>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pricing {
    #[serde(default)]
    missing_pricing: bool,
}

impl Entry {
    fn native_id(&self) -> Option<&str> {
        if self.agent == "codex" {
            let id = self.period.get(self.period.len().checked_sub(36)?..)?;
            uuid::Uuid::parse_str(id).ok()?;
            Some(id)
        } else {
            Some(&self.period)
        }
    }

    fn cost(&self) -> Option<f64> {
        self.total_cost.filter(|cost| {
            cost.is_finite()
                && *cost >= 0.0
                && !self
                    .model_breakdowns
                    .iter()
                    .any(|model| model.missing_pricing)
        })
    }
}

fn report(store: &Path, agent: &str) -> anyhow::Result<Report> {
    Ok(serde_json::from_slice(&ccusage(
        store,
        agent,
        &["session"],
    )?)?)
}

fn ccusage(store: &Path, agent: &str, subcommand: &[&str]) -> anyhow::Result<Vec<u8>> {
    ccusage_with(
        |offline| npx(store, agent, subcommand, offline),
        download_due,
    )
}

/// Runs offline. A first run, a cleared npm cache or a new pin after an update finds the helper
/// missing: download it once, and the offline runs work again.
fn ccusage_with(
    mut run: impl FnMut(bool) -> anyhow::Result<Output>,
    download_due: impl FnOnce() -> bool,
) -> anyhow::Result<Vec<u8>> {
    let mut output = run(true)?;
    if !output.status.success()
        && String::from_utf8_lossy(&output.stderr).contains("ENOTCACHED")
        && download_due()
    {
        output = run(false)?;
    }
    anyhow::ensure!(
        output.status.success(),
        "ccusage exited with {}: {}",
        output.status,
        first_lines(&output.stderr)
    );
    Ok(output.stdout)
}

/// Whether a download may start, at most once per `DOWNLOAD_INTERVAL`, so a machine without
/// network does not try again on every pass.
fn download_due() -> bool {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    claim_download(&mut LAST.lock().unwrap_or_else(PoisonError::into_inner))
}

fn claim_download(last: &mut Option<Instant>) -> bool {
    let due = last.is_none_or(|at| at.elapsed() >= DOWNLOAD_INTERVAL);
    if due {
        *last = Some(Instant::now());
    }
    due
}

/// The first two lines npm or ccusage printed, which name the cause.
fn first_lines(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(2)
        .collect::<Vec<_>>()
        .join("; ")
}

/// The folders a Node install usually puts `npx` in. The dashboard often runs in a tmux server
/// started without the shell's PATH, and nvm, fnm and Volta add theirs in `.zshrc` only.
fn node_folders(home: &Path, nvm_dir: Option<PathBuf>) -> Vec<PathBuf> {
    // Newest first, by version number: as text, v9 would sort after v22.
    let versioned = |root: PathBuf, tail: &str| {
        let mut found: Vec<_> = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let mut parts = name.strip_prefix('v')?.splitn(3, '.');
                let mut number = || parts.next()?.parse::<u32>().ok();
                Some(((number()?, number()?, number()?), entry.path().join(tail)))
            })
            .collect();
        found.sort_by_key(|(version, _)| std::cmp::Reverse(*version));
        found.into_iter().map(|(_, dir)| dir)
    };
    let nvm = nvm_dir.unwrap_or_else(|| home.join(".nvm"));
    [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        home.join(".volta/bin"),
    ]
    .into_iter()
    .chain(versioned(nvm.join("versions/node"), "bin"))
    .chain(versioned(
        home.join("Library/Application Support/fnm/node-versions"),
        "installation/bin",
    ))
    .chain(versioned(
        home.join(".local/share/fnm/node-versions"),
        "installation/bin",
    ))
    .collect()
}

fn find_npx(path: &OsStr, folders: Vec<PathBuf>) -> Option<PathBuf> {
    let dirs = std::env::split_paths(path).chain(folders);
    which::which_in("npx", std::env::join_paths(dirs).ok(), "/").ok()
}

/// Offline unless downloading: npx asks the registry on every call otherwise, even for a cached pin.
fn npx(store: &Path, agent: &str, subcommand: &[&str], offline: bool) -> anyhow::Result<Output> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let npx = dirs::home_dir()
        .and_then(|home| {
            let folders = node_folders(&home, std::env::var_os("NVM_DIR").map(PathBuf::from));
            find_npx(&path, folders)
        })
        .ok_or_else(|| {
            anyhow::anyhow!(
                "cannot find npx on PATH or in the usual Node folders, is Node.js installed?"
            )
        })?;
    let mut command = Command::new(&npx);
    // npx starts `node` through PATH, so the folder it was found in must be on it.
    let with_its_dir = npx
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .chain(std::env::split_paths(&path));
    if let Ok(joined) = std::env::join_paths(with_its_dir) {
        command.env("PATH", joined);
    }
    command
        .args(offline.then_some("--offline"))
        .args(["--yes", "ccusage@20.0.40"])
        .args(subcommand)
        .args(["--json", "--offline"]);
    command.env(
        if agent == "claude" {
            "CLAUDE_CONFIG_DIR"
        } else {
            "CODEX_HOME"
        },
        store,
    );
    crate::process::run_with_timeout_process_group(&mut command, Duration::from_secs(30))
        .map_err(|error| anyhow::anyhow!("cannot run npx, is Node.js installed? {error}"))?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "ccusage timed out{}",
                if offline { "" } else { " while downloading" }
            )
        })
}

#[derive(Deserialize)]
struct Daily {
    daily: Vec<Day>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Day {
    date: String,
    #[serde(alias = "costUSD")]
    total_cost: Option<f64>,
}

impl Daily {
    fn spent_before(&self, day: NaiveDate) -> f64 {
        let day = day.to_string();
        self.daily
            .iter()
            .filter(|row| row.date < day)
            .filter_map(|row| row.total_cost.filter(|cost| cost.is_finite()))
            .sum()
    }
}

/// The conversation's transcripts, including Claude's subagent ones, which carry part of its cost.
fn transcripts(store: &Path, agent: &str, native_id: &str) -> Vec<PathBuf> {
    if agent == "codex" {
        return codex_rollout(store, native_id).into_iter().collect();
    }
    let Some(main) = claude_transcript(store, native_id) else {
        return Vec::new();
    };
    let mut files = jsonl_files(&main.with_extension(""));
    files.push(main);
    files
}

fn jsonl_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .flat_map(|path| {
            if path.is_dir() {
                jsonl_files(&path)
            } else if path.extension().is_some_and(|ext| ext == "jsonl") {
                vec![path]
            } else {
                Vec::new()
            }
        })
        .collect()
}

/// What the conversation cost before `day`. ccusage only splits a session's cost by day over
/// a store of its own, so this copies the conversation's transcripts into one.
fn cost_before(request: &Request, day: NaiveDate) -> anyhow::Result<f64> {
    let store = request
        .store()
        .ok_or_else(|| anyhow::anyhow!("no transcript store"))?;
    let copy = tempfile::tempdir()?;
    for file in transcripts(&store, &request.agent, &request.native_id) {
        let target = copy.path().join(file.strip_prefix(&store)?);
        std::fs::create_dir_all(target.parent().unwrap_or(copy.path()))?;
        std::fs::copy(&file, target)?;
    }
    let daily: Daily = serde_json::from_slice(&ccusage(
        copy.path(),
        &request.agent,
        &[&request.agent, "daily"],
    )?)?;
    Ok(daily.spent_before(day))
}

/// Sets each cost's `today`, except in the trash. The cost before midnight never changes, so it
/// is read once per conversation and day, a few ccusage runs at a time.
fn add_today(
    snapshots: &mut Snapshots,
    day: NaiveDate,
    before: &mut HashMap<(String, NaiveDate), Option<f64>>,
    read_before: impl Fn(&Request, NaiveDate) -> anyhow::Result<f64> + Sync,
) {
    before.retain(|(_, cached), _| *cached == day);
    let missing: Vec<&Request> = snapshots
        .values()
        .filter(|(request, cost, _)| {
            cost.is_some()
                && !request.trashed
                && !before.contains_key(&(request.native_id.clone(), day))
        })
        .map(|(request, ..)| request)
        .collect();
    let parallel = std::thread::available_parallelism().map_or(1, usize::from);
    let mut read = Vec::new();
    for chunk in missing.chunks(parallel) {
        std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|request| scope.spawn(|| read_before(request, day)))
                .collect();
            for (request, handle) in chunk.iter().zip(handles) {
                let spent = handle.join().ok().and_then(|spent| {
                    spent
                        .inspect_err(|error| {
                            tracing::warn!(target: "tui.usage", %error, "Cannot read the cost before today");
                        })
                        .ok()
                });
                read.push(((request.native_id.clone(), day), spent));
            }
        });
    }
    before.extend(read);
    for (request, cost, _) in snapshots.values_mut() {
        if let Some(cost) = cost {
            cost.today = before
                .get(&(request.native_id.clone(), day))
                .copied()
                .flatten()
                .map(|before| (cost.total - before).max(0.0));
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptLine {
    #[serde(default)]
    is_sidechain: bool,
    message: Option<TranscriptMessage>,
    compact_metadata: Option<CompactMetadata>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompactMetadata {
    post_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct TranscriptMessage {
    model: Option<String>,
    usage: Option<TokenUsage>,
    content: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct TokenUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
}

fn transcript_tail(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TRANSCRIPT_TAIL_BYTES)))
        .ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    Some(String::from_utf8_lossy(&tail).into_owned())
}

/// The model in use and the share of the window the latest main-thread reply read, in percent.
/// A `/model` newer than that reply sets the model, and a compaction newer than it sets the
/// size, at what Claude Code recorded for it.
fn claude_transcript(store: &Path, native_id: &str) -> Option<PathBuf> {
    std::fs::read_dir(store.join("projects"))
        .ok()?
        .filter_map(Result::ok)
        .map(|project| project.path().join(format!("{native_id}.jsonl")))
        .find(|path| path.is_file())
}

fn claude_context(store: &Path, native_id: &str) -> Option<Context> {
    let transcript = claude_transcript(store, native_id)?;
    let mut compacted = None;
    let mut switched = None;
    let (model, tokens) = transcript_tail(&transcript)?
        .lines()
        .rev()
        .find_map(|line| {
            let line: TranscriptLine = serde_json::from_str(line).ok()?;
            if let Some(post_tokens) = line.compact_metadata.and_then(|meta| meta.post_tokens) {
                compacted.get_or_insert(post_tokens);
                return None;
            }
            let message = line.message.filter(|_| !line.is_sidechain)?;
            if let Some(name) = message.content.as_ref().and_then(switched_model) {
                switched.get_or_insert(name);
                return None;
            }
            let usage = message.usage?;
            let tokens = usage.input_tokens
                + usage.cache_creation_input_tokens
                + usage.cache_read_input_tokens;
            (tokens > 0).then_some((message.model, tokens))
        })?;
    let tokens = compacted.unwrap_or(tokens);
    let window = context_window(model.as_deref().unwrap_or_default());
    Some(Context {
        percent: Some((tokens * 100 + window / 2) / window),
        model: switched.or(model),
    })
}

/// The display name that `/model` printed, such as `Opus 5.5`. Only a plain-text user line counts,
/// so a tool result that quotes the output does not.
fn switched_model(content: &serde_json::Value) -> Option<String> {
    let output = content
        .as_str()?
        .strip_prefix("<local-command-stdout>Set model to `")?;
    Some(output.split_once('`')?.0.into())
}

fn codex_rollout(store: &Path, native_id: &str) -> Option<PathBuf> {
    let suffix = format!("-{native_id}.jsonl");
    let mut paths = vec![store.join("sessions")];
    // Rollouts live in sessions/YYYY/MM/DD/.
    for _ in 0..4 {
        paths = paths
            .iter()
            .filter_map(|path| std::fs::read_dir(path).ok())
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
    }
    paths.into_iter().find(|path| {
        path.is_file()
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(&suffix))
    })
}

/// The conversation's current model, from the latest turn or settings change, and the share of the
/// window Codex last reported it read, in percent.
fn codex_context(store: &Path, native_id: &str) -> Option<Context> {
    let tail = transcript_tail(&codex_rollout(store, native_id)?)?;
    let lines: Vec<serde_json::Value> = tail
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let percent = lines.iter().find_map(|line| {
        let info = line.pointer("/payload/info")?;
        let tokens = info.pointer("/last_token_usage/input_tokens")?.as_u64()?;
        let window = info.get("model_context_window")?.as_u64()?;
        (window > 0).then(|| (tokens * 100 + window / 2) / window)
    });
    // Codex records `/model` as a settings event at once, before the next turn's context.
    let model = lines.iter().find_map(|line| {
        let model = match line.get("type")?.as_str()? {
            "turn_context" => line.pointer("/payload/model"),
            "event_msg" => line.pointer("/payload/thread_settings/model"),
            _ => None,
        };
        model?.as_str().map(String::from)
    });
    Some(Context { percent, model })
}

const CLASS_GLYPHS: [char; 4] = ['↑', '↗', '→', '↘'];

/// Provider letter and class glyph (major, strong, medium, low) for a model, or None when unrecognised.
fn model_tag(agent: &str, model: &str) -> Option<String> {
    let (provider, families) = if agent == "claude" {
        ('A', ["fable", "opus", "sonnet", "haiku"])
    } else {
        ('O', ["astra", "sol", "terra", "luna"])
    };
    let class = model
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find_map(|part| {
            families
                .iter()
                .position(|family| family.eq_ignore_ascii_case(part))
        })?;
    Some(format!("{provider}{}", CLASS_GLYPHS[class]))
}

// shortcut: 5.x models get 1M and older ones 200k, as ccusage assumes; a model with another window needs its own rule.
fn context_window(model: &str) -> u64 {
    let mut parts = model.split('-').skip(1);
    let major = match (parts.next(), parts.next()) {
        (Some(family), Some(major)) if family.parse::<u32>().is_err() => major.parse::<u32>().ok(),
        _ => None,
    };
    if major.is_some_and(|major| major >= 5) {
        1_000_000
    } else {
        200_000
    }
}

/// Reads the transcripts on every pass, but runs the heavy cost report only every `COST_INTERVAL`.
fn collector() -> impl FnMut(Vec<Request>) -> Snapshots {
    let mut previous = Snapshots::new();
    let mut costed_at: Option<Instant> = None;
    let mut before_today = HashMap::new();
    move |requests| {
        let reuse_costs = costed_at.is_some_and(|at| at.elapsed() < COST_INTERVAL);
        let mut snapshots = collect_with(requests, report, reuse_costs.then_some(&previous));
        add_today(
            &mut snapshots,
            Local::now().date_naive(),
            &mut before_today,
            cost_before,
        );
        if !reuse_costs {
            costed_at = Some(Instant::now());
        }
        previous.clone_from(&snapshots);
        snapshots
    }
}

fn collect_with(
    requests: Vec<Request>,
    read_report: impl Fn(&Path, &str) -> anyhow::Result<Report>,
    reuse_costs: Option<&Snapshots>,
) -> Snapshots {
    let mut groups: HashMap<(PathBuf, String), Vec<Request>> = HashMap::new();
    let mut snapshots = HashMap::new();
    for request in requests {
        if let Some(store) = request.store().and_then(|store| store.canonicalize().ok()) {
            groups
                .entry((store, request.agent.clone()))
                .or_default()
                .push(request);
        }
    }
    for ((store, agent), requests) in groups {
        let entries = if reuse_costs.is_some() {
            Vec::new()
        } else {
            match read_report(&store, &agent) {
                Ok(report) => report.session,
                Err(error) => {
                    tracing::warn!(target: "tui.usage", %error, "Cannot refresh session costs");
                    Vec::new()
                }
            }
        };
        for request in requests {
            let cost = match reuse_costs {
                Some(previous) => previous
                    .get(&request.id)
                    .filter(|(old, ..)| *old == request)
                    .and_then(|(_, cost, _)| *cost),
                None => entries
                    .iter()
                    .find(|entry| {
                        entry.agent == agent && entry.native_id() == Some(&request.native_id)
                    })
                    .and_then(Entry::cost)
                    .map(|total| Cost { total, today: None }),
            };
            let context = match agent.as_str() {
                "claude" => claude_context(&store, &request.native_id),
                "codex" => codex_context(&store, &request.native_id),
                _ => None,
            }
            .unwrap_or_default();
            snapshots.insert(request.id.clone(), (request, cost, context));
        }
    }
    snapshots
}

#[cfg(test)]
mod tests {
    use super::*;

    fn executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn npx_is_found_on_path_or_in_the_folders_nvm_and_fnm_use() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        for version in ["v9.11.2", "v22.20.0", "v20.5.1"] {
            executable(&home.join(format!(".nvm/versions/node/{version}/bin/npx")));
        }
        executable(&home.join(".local/share/fnm/node-versions/v24.1.0/installation/bin/npx"));
        let folders = node_folders(home, None);
        let mine: Vec<_> = folders.iter().filter(|dir| dir.starts_with(home)).collect();
        assert_eq!(
            mine,
            [
                home.join(".volta/bin"),
                home.join(".nvm/versions/node/v22.20.0/bin"),
                home.join(".nvm/versions/node/v20.5.1/bin"),
                home.join(".nvm/versions/node/v9.11.2/bin"),
                home.join(".local/share/fnm/node-versions/v24.1.0/installation/bin"),
            ]
            .iter()
            .collect::<Vec<_>>(),
            "newest by number, nvm before fnm"
        );

        let nowhere = OsStr::new("/nonexistent");
        assert_eq!(find_npx(nowhere, Vec::new()), None, "no Node at all");
        assert_eq!(
            find_npx(nowhere, mine.into_iter().cloned().collect()),
            Some(home.join(".nvm/versions/node/v22.20.0/bin/npx")),
            "an nvm Node that PATH lacks"
        );
        let on_path = home.join("bin");
        executable(&on_path.join("npx"));
        assert_eq!(
            find_npx(on_path.as_os_str(), folders),
            Some(on_path.join("npx")),
            "PATH comes first"
        );
    }

    const SID: &str = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";

    fn instance(root: &Path, agent: &str) -> Instance {
        let mut instance = Instance::new("fix-login", "/tmp/project");
        instance.source_profile = "test".into();
        instance.tool = agent.into();
        instance.agent_session_id = Some(SID.into());
        instance.agent_session_binding = Some(crate::session::ConversationBinding {
            session_id: SID.into(),
            execution: Some(crate::session::ExecutionBinding {
                agent: agent.into(),
                stores: vec![root.into()],
                configuration: Vec::new(),
                cwd: "/tmp/project".into(),
                cwd_filesystem: "host".into(),
                filesystem: "host".into(),
                exported_default_store: None,
            }),
            provenance: crate::session::ConversationProvenance::Observed,
            transcript_path: None,
        });
        instance
    }

    fn entry(agent: &str) -> Entry {
        Entry {
            agent: agent.into(),
            period: if agent == "codex" {
                format!("2026/10/22/rollout-2026-10-22T09-00-00-{SID}")
            } else {
                SID.into()
            },
            total_cost: Some(4.32),
            model_breakdowns: Vec::new(),
        }
    }

    #[test]
    fn cost_follows_the_conversation_and_its_store() {
        for agent in ["claude", "codex"] {
            let root = tempfile::tempdir().unwrap();
            let mut instance = instance(root.path(), agent);
            let request = Request::for_instance(&instance).unwrap();
            let mut poller = UsagePoller::new();
            for cost in [4.32, 5.67] {
                poller.snapshots = collect_with(
                    vec![request.clone()],
                    |store, reported_agent| {
                        assert_eq!(store, root.path().canonicalize().unwrap());
                        assert_eq!(reported_agent, agent);
                        let mut current = entry(agent);
                        current.total_cost = Some(cost);
                        Ok(Report {
                            session: vec![current],
                        })
                    },
                    None,
                );
                let expected = format!("${cost:.2}");
                assert_eq!(poller.label(&instance, 80).unwrap(), expected);
                assert_eq!(poller.label(&instance, expected.len()).unwrap(), expected);
                assert!(rendered_width(&poller.label(&instance, 3).unwrap()) <= 3);
            }
            instance.agent_session_id = Some("new-conversation".into());
            assert_eq!(poller.label(&instance, 80).unwrap(), "cost ?");
            instance.agent_session_id = Some(SID.into());
            instance
                .agent_session_binding
                .as_mut()
                .unwrap()
                .execution
                .as_mut()
                .unwrap()
                .stores = vec!["/another-account".into()];
            assert_eq!(poller.label(&instance, 80).unwrap(), "cost ?");
        }
    }

    #[test]
    fn report_distinguishes_missing_prices_from_zero_cost() {
        let report: Report = serde_json::from_value(serde_json::json!({"session":[
            {"agent":"claude","period":SID,"totalCost":0,"modelBreakdowns":[]},
            {"agent":"claude","period":SID,"totalCost":0,"modelBreakdowns":[{"missingPricing":true}]},
            {"agent":"claude","period":SID,"totalCost":-1},
            {"agent":"claude","period":SID}
        ]})).unwrap();
        assert_eq!(
            report.session.iter().map(Entry::cost).collect::<Vec<_>>(),
            vec![Some(0.0), None, None, None]
        );
        assert_eq!(entry("codex").native_id(), Some(SID));
        let mut invalid = entry("codex");
        invalid.period = "not-a-session-id".into();
        assert_eq!(invalid.native_id(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_helper_is_downloaded_when_due_and_other_failures_name_their_cause() {
        use std::os::unix::process::ExitStatusExt;
        let output = |code: i32, stdout: &str, stderr: &str| Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.into(),
            stderr: stderr.into(),
        };
        let uncached = || {
            output(
                1,
                "",
                "npm error code ENOTCACHED\nnpm error no cached response",
            )
        };
        // Each case: the runs' outputs in order, whether a download is due, the result, and the
        // `offline` flag of every run.
        let cases = [
            (vec![output(0, "costs", "")], true, Ok("costs"), vec![true]),
            (
                vec![uncached(), output(0, "costs", "")],
                true,
                Ok("costs"),
                vec![true, false],
            ),
            (vec![uncached()], false, Err("ENOTCACHED"), vec![true]),
            (vec![output(1, "", "boom")], true, Err("boom"), vec![true]),
            (
                vec![uncached(), output(1, "", "npm error code ECONNREFUSED")],
                true,
                Err("ECONNREFUSED"),
                vec![true, false],
            ),
        ];
        for (outputs, allowed, expected, expected_runs) in cases {
            let mut outputs = outputs.into_iter();
            let mut runs = Vec::new();
            let result = ccusage_with(
                |offline| {
                    runs.push(offline);
                    Ok(outputs.next().unwrap())
                },
                || allowed,
            );
            match expected {
                Ok(stdout) => assert_eq!(result.unwrap(), stdout.as_bytes()),
                Err(cause) => assert!(result.unwrap_err().to_string().contains(cause)),
            }
            assert_eq!(runs, expected_runs);
        }

        let mut last = None;
        assert!(claim_download(&mut last));
        assert!(!claim_download(&mut last));
    }

    #[test]
    fn context_follows_the_latest_main_reply_and_yields_to_the_cost() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("projects/-tmp-project");
        std::fs::create_dir_all(&project).unwrap();
        let reply = |model: &str, sidechain: bool, input: u64, created: u64, read: u64| {
            serde_json::json!({"type": "assistant", "isSidechain": sidechain, "message": {
                "model": model,
                "usage": {
                    "input_tokens": input,
                    "cache_creation_input_tokens": created,
                    "cache_read_input_tokens": read
                }
            }})
            .to_string()
        };
        let lines = [
            reply("claude-sonnet-5-5", false, 2, 100, 900_000),
            reply("claude-sonnet-5-5", false, 2, 356, 458_739),
            reply("claude-sonnet-5-5", true, 2, 0, 900_000),
            reply("<synthetic>", false, 0, 0, 0),
            r#"{"type":"user","message":{"role":"user","content":"hi"}}"#.into(),
        ];
        std::fs::write(project.join(format!("{SID}.jsonl")), lines.join("\n")).unwrap();
        let context = claude_context(root.path(), SID).unwrap();
        assert_eq!(context.percent, Some(46));
        assert_eq!(context.model.as_deref(), Some("claude-sonnet-5-5"));
        assert!(claude_context(root.path(), "other-conversation").is_none());

        let instance = instance(root.path(), "claude");
        let mut poller = UsagePoller::new();
        poller.snapshots = collect_with(
            vec![Request::for_instance(&instance).unwrap()],
            |_, _| {
                Ok(Report {
                    session: vec![entry("claude")],
                })
            },
            None,
        );
        assert_eq!(poller.label(&instance, 80).unwrap(), "$4.32 46% A→");
        assert_eq!(poller.label(&instance, 8).unwrap(), "$4.32 A→");
        assert_eq!(poller.label(&instance, 3).unwrap(), "$4…");
        poller.seed_for_test(&instance, 4.32, Some(2));
        assert_eq!(poller.label(&instance, 80).unwrap(), "$4.32 02%");
    }

    #[test]
    fn context_follows_a_compaction_until_the_next_reply() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("projects/-tmp-project");
        std::fs::create_dir_all(&project).unwrap();
        let reply = |read: u64| {
            serde_json::json!({"type": "assistant", "isSidechain": false, "message": {
                "model": "claude-sonnet-5-5",
                "usage": {"input_tokens": 2, "cache_read_input_tokens": read}
            }})
            .to_string()
        };
        let compaction = serde_json::json!({"type": "system", "subtype": "compact_boundary",
            "compactMetadata": {"trigger": "manual", "preTokens": 654_579, "postTokens": 20_489}})
        .to_string();
        let summary = r#"{"type":"user","isCompactSummary":true,"message":{"role":"user","content":"summary"}}"#;
        let percent = |lines: &[String]| {
            std::fs::write(project.join(format!("{SID}.jsonl")), lines.join("\n")).unwrap();
            claude_context(root.path(), SID).unwrap().percent
        };
        let before = [reply(100_000), reply(654_577)];
        assert_eq!(percent(&before), Some(65));
        let compacted = [before[1].clone(), compaction.clone(), summary.into()];
        assert_eq!(percent(&compacted), Some(2));
        let next = [compaction, summary.into(), reply(50_000)];
        assert_eq!(percent(&next), Some(5));
    }

    #[test]
    fn codex_context_follows_the_latest_reported_window() {
        let root = tempfile::tempdir().unwrap();
        let day = root.path().join("sessions/2026/10/22");
        std::fs::create_dir_all(&day).unwrap();
        let tokens = |input: u64, window: u64| {
            serde_json::json!({"type": "event_msg", "payload": {"type": "token_count", "info": {
                "last_token_usage": {"input_tokens": input, "cached_input_tokens": input - 1},
                "model_context_window": window
            }}})
            .to_string()
        };
        let lines = [
            tokens(900_000, 1_000_000),
            tokens(223_329, 828_400),
            r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#.into(),
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant"}}"#.into(),
            r#"{"type":"turn_context","payload":{"model":"gpt-6.1-sol"}}"#.into(),
        ];
        std::fs::write(
            day.join(format!("rollout-2026-10-22T09-00-00-{SID}.jsonl")),
            lines.join("\n"),
        )
        .unwrap();
        let context = codex_context(root.path(), SID).unwrap();
        assert_eq!(context.percent, Some(27));
        assert_eq!(context.model.as_deref(), Some("gpt-6.1-sol"));
        assert!(codex_context(root.path(), "other-conversation").is_none());

        let instance = instance(root.path(), "codex");
        let mut poller = UsagePoller::new();
        poller.snapshots = collect_with(
            vec![Request::for_instance(&instance).unwrap()],
            |_, _| {
                Ok(Report {
                    session: vec![entry("codex")],
                })
            },
            None,
        );
        assert_eq!(poller.label(&instance, 80).unwrap(), "$4.32 27% O↗");
    }

    #[test]
    fn codex_model_follows_a_settings_change_before_the_next_turn() {
        let root = tempfile::tempdir().unwrap();
        let day = root.path().join("sessions/2026/10/22");
        std::fs::create_dir_all(&day).unwrap();
        let rollout = day.join(format!("rollout-2026-10-22T09-00-00-{SID}.jsonl"));
        let turn = r#"{"type":"turn_context","payload":{"model":"gpt-6.1-sol"}}"#;
        let settings = |model: &str| {
            serde_json::json!({"type": "event_msg", "payload": {
                "type": "thread_settings_applied", "thread_settings": {"model": model}
            }})
            .to_string()
        };
        let other_event = r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#;
        for (lines, model) in [
            (vec![turn.into(), other_event.into()], "gpt-6.1-sol"),
            (vec![turn.into(), settings("gpt-6-astra")], "gpt-6-astra"),
            (
                vec![settings("gpt-6-astra"), turn.into(), other_event.into()],
                "gpt-6.1-sol",
            ),
        ] {
            std::fs::write(&rollout, lines.join("\n")).unwrap();
            let context = codex_context(root.path(), SID).unwrap();
            assert_eq!(context.model.as_deref(), Some(model));
        }
    }

    #[test]
    fn claude_model_follows_a_model_command_until_the_next_reply() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("projects/-tmp-project");
        std::fs::create_dir_all(&project).unwrap();
        let reply = |model: &str| {
            serde_json::json!({"type": "assistant", "isSidechain": false, "message": {
                "model": model,
                "usage": {"input_tokens": 2, "cache_read_input_tokens": 100_000}
            }})
            .to_string()
        };
        let user = |content: serde_json::Value| {
            serde_json::json!({"type": "user", "message": {"role": "user", "content": content}})
                .to_string()
        };
        let output = "<local-command-stdout>Set model to `Opus 5.5` and saved as your default for new sessions</local-command-stdout>";
        let quoted = serde_json::json!([{"type": "tool_result", "content": output}]);
        let tag = |lines: &[String]| {
            std::fs::write(project.join(format!("{SID}.jsonl")), lines.join("\n")).unwrap();
            let context = claude_context(root.path(), SID).unwrap();
            assert_eq!(context.percent, Some(10));
            model_tag("claude", &context.model.unwrap())
        };
        let before = reply("claude-sonnet-5-5");
        assert_eq!(tag(&[before.clone()]).as_deref(), Some("A→"));
        assert_eq!(
            tag(&[before.clone(), user(output.into())]).as_deref(),
            Some("A↗")
        );
        assert_eq!(tag(&[before.clone(), user(quoted)]).as_deref(), Some("A→"));
        assert_eq!(
            tag(&[before, user(output.into()), reply("claude-haiku-5-5")]).as_deref(),
            Some("A↘")
        );
    }

    #[test]
    fn cheap_pass_keeps_the_last_cost_but_reads_the_context_again() {
        let root = tempfile::tempdir().unwrap();
        let instance = instance(root.path(), "claude");
        let request = Request::for_instance(&instance).unwrap();
        let first = collect_with(
            vec![request.clone()],
            |_, _| {
                Ok(Report {
                    session: vec![entry("claude")],
                })
            },
            None,
        );
        let unreachable_report = |_: &Path, _: &str| -> anyhow::Result<Report> {
            panic!("a cheap pass must not run the cost report")
        };
        let cheap = collect_with(vec![request.clone()], unreachable_report, Some(&first));
        assert_eq!(cheap[&request.id].1.map(|cost| cost.total), Some(4.32));

        let other = Request {
            native_id: "another-conversation".into(),
            ..request.clone()
        };
        let cheap = collect_with(vec![other], unreachable_report, Some(&first));
        assert_eq!(cheap[&request.id].1, None);
    }

    fn first_pass(instance: &Instance) -> Snapshots {
        collect_with(
            vec![Request::for_instance(instance).unwrap()],
            |_, _| {
                Ok(Report {
                    session: vec![entry("claude")],
                })
            },
            None,
        )
    }

    #[test]
    fn today_is_what_the_conversation_cost_since_midnight_and_read_once_a_day() {
        let root = tempfile::tempdir().unwrap();
        let instance = instance(root.path(), "claude");
        let id = instance.id.clone();
        let monday = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let mut before = HashMap::new();
        let mut today = |day, spent: anyhow::Result<f64>| {
            let spent = std::sync::Mutex::new(Some(spent));
            let mut snapshots = first_pass(&instance);
            add_today(&mut snapshots, day, &mut before, |_, _| {
                reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                spent.lock().unwrap().take().unwrap()
            });
            snapshots[&id]
                .1
                .unwrap()
                .today
                .map(|cents| (cents * 100.0).round())
        };
        let tuesday = monday.succ_opt().unwrap();
        let reads_after = |count| {
            assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), count);
        };
        assert_eq!(today(monday, Ok(1.5)), Some(282.0));
        reads_after(1);
        assert_eq!(today(monday, Ok(9.0)), Some(282.0));
        reads_after(1);
        assert_eq!(today(tuesday, Ok(4.0)), Some(32.0));
        reads_after(2);
        // Begun today: all of it is today's. Unreadable: unknown. Neither is read again.
        for (offset, (spent, expected)) in [
            (Ok(0.0), Some(432.0)),
            (Err(anyhow::anyhow!("ccusage failed")), None),
        ]
        .into_iter()
        .enumerate()
        {
            let day = tuesday + chrono::Days::new(offset as u64 + 1);
            assert_eq!(today(day, spent), expected);
            assert_eq!(today(day, Ok(1.0)), expected);
        }
        reads_after(4);
        let mut trashed = instance.clone();
        trashed.trash();
        let mut snapshots = first_pass(&trashed);
        add_today(
            &mut snapshots,
            tuesday + chrono::Days::new(9),
            &mut before,
            |_, _| panic!("a trashed row needs no split"),
        );
        assert_eq!(snapshots[&id].1.unwrap().today, None);
    }

    #[test]
    fn label_shows_today_beside_the_total_and_drops_the_percent_first() {
        let root = tempfile::tempdir().unwrap();
        let instance = instance(root.path(), "claude");
        let mut poller = UsagePoller::new();
        poller.snapshots = first_pass(&instance);
        let (_, cost, context) = poller.snapshots.get_mut(&instance.id).unwrap();
        cost.as_mut().unwrap().today = Some(1.25);
        context.percent = Some(46);
        for (width, label) in [
            (80, "$4.32 (+$1.25) 46%"),
            (17, "$4.32 (+$1.25)"),
            (13, "$4.32 46%"),
            (8, "$4.32"),
        ] {
            assert_eq!(poller.label(&instance, width).unwrap(), label, "{width}");
        }
    }

    #[test]
    fn daily_report_sums_the_days_before_a_day_for_both_agents() {
        let daily: Daily = serde_json::from_value(serde_json::json!({"daily":[
            {"date":"2026-11-21","totalCost":1.5},
            {"date":"2026-11-22","costUSD":2.0},
            {"date":"2026-11-23","totalCost":30.0},
            {"date":"2026-11-20"}
        ]}))
        .unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();
        assert_eq!(daily.spent_before(day), 3.5);
        assert_eq!(daily.spent_before(day.pred_opt().unwrap()), 1.5);
    }

    #[test]
    fn transcripts_include_claude_subagents_and_the_codex_rollout() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("projects/-tmp-project");
        let subagents = project.join(SID).join("subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        std::fs::create_dir_all(project.join(SID).join("tool-results")).unwrap();
        for file in [
            project.join(format!("{SID}.jsonl")),
            subagents.join("agent-1.jsonl"),
            project.join(SID).join("tool-results/output.txt"),
            project.join("another-conversation.jsonl"),
        ] {
            std::fs::write(file, "").unwrap();
        }
        let mut found = transcripts(root.path(), "claude", SID);
        let mut expected = vec![
            subagents.join("agent-1.jsonl"),
            project.join(format!("{SID}.jsonl")),
        ];
        found.sort();
        expected.sort();
        assert_eq!(found, expected);
        assert!(transcripts(root.path(), "claude", "other-conversation").is_empty());

        let day = root.path().join("sessions/2026/10/22");
        std::fs::create_dir_all(&day).unwrap();
        let rollout = day.join(format!("rollout-2026-10-22T09-00-00-{SID}.jsonl"));
        std::fs::write(&rollout, "").unwrap();
        assert_eq!(transcripts(root.path(), "codex", SID), [rollout]);
    }

    #[test]
    fn model_tag_names_the_provider_and_class() {
        for (agent, model, tag) in [
            ("claude", "claude-fable-5-1", Some("A↑")),
            ("claude", "claude-opus-5-5", Some("A↗")),
            ("claude", "claude-sonnet-5", Some("A→")),
            ("claude", "claude-haiku-5-5", Some("A↘")),
            ("claude", "opus", Some("A↗")),
            ("claude", "Sonnet 5.5", Some("A→")),
            ("claude", "Opus 5.5 (default)", Some("A↗")),
            ("claude", "<synthetic>", None),
            ("claude", "inherit", None),
            ("codex", "gpt-6-astra", Some("O↑")),
            ("codex", "gpt-6.1-sol", Some("O↗")),
            ("codex", "gpt-5.6-terra", Some("O→")),
            ("codex", "gpt-6-luna", Some("O↘")),
            ("codex", "gpt-reserve", None),
        ] {
            assert_eq!(model_tag(agent, model).as_deref(), tag, "{model}");
        }
    }

    #[test]
    fn context_window_follows_the_model_generation() {
        for (model, window) in [
            ("claude-sonnet-5-5", 1_000_000),
            ("claude-fable-5-1", 1_000_000),
            ("claude-sonnet-4-5", 200_000),
            ("claude-3-5-sonnet-20241022", 200_000),
            ("", 200_000),
        ] {
            assert_eq!(context_window(model), window, "{model}");
        }
    }
}
