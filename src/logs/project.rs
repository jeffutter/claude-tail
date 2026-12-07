use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use serde::Deserialize;

use super::types::Agent;

#[derive(Debug, Clone)]
pub struct Project {
    pub name: String,
    pub path: PathBuf,
    pub encoded_path: String,
    pub original_path: PathBuf,
    pub last_modified: SystemTime,
    /// Whether the working directory is under a system temp directory
    pub is_temp: bool,
    /// Repository name, when the working directory is inside a git worktree
    pub worktree_of: Option<String>,
    /// Trailing parent folders, set only when another project would otherwise
    /// be listed identically
    pub qualifier: Option<String>,
}

impl Project {
    /// Returns an abbreviated path like `~/s/c/my-project`
    pub fn abbreviated_path(&self) -> String {
        let relative =
            match dirs::home_dir().and_then(|home| self.original_path.strip_prefix(home).ok()) {
                Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
                Some(rest) => format!("~/{}", rest.to_string_lossy()),
                None => self.original_path.to_string_lossy().into_owned(),
            };

        let parts: Vec<&str> = relative.split('/').collect();
        let last = parts.len() - 1;
        parts
            .iter()
            .enumerate()
            .map(|(i, part)| {
                if i == 0 || i == last {
                    part.to_string()
                } else {
                    // `.herdr` stays recognisable as `.h` rather than `.`
                    let keep = if part.starts_with('.') { 2 } else { 1 };
                    part.chars().take(keep).collect()
                }
            })
            .collect::<Vec<_>>()
            .join("/")
    }
}

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub project_path: PathBuf,
    pub log_path: PathBuf,
    pub summary: Option<String>,
    pub last_modified: std::time::SystemTime,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionsIndex {
    #[serde(default)]
    entries: Vec<SessionIndexEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionIndexEntry {
    session_id: String,
    #[serde(default)]
    summary: Option<String>,
}

pub fn get_claude_projects_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".claude").join("projects"))
}

/// Returns the newest line of a JSONL file that `matching` accepts.
///
/// Only the tail is read, so a match more than 2 MB before the end is missed.
/// A single entry can be far larger than the first window, so the window grows
/// until a line matches. The line cut off at the start of a window is passed to
/// `matching` too, which must reject it (as parsing it as JSON does).
fn find_newest_line<T>(path: &Path, matching: impl Fn(&[u8]) -> Option<T>) -> Option<T> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    for window in [8 * 1024, 128 * 1024, 2 * 1024 * 1024] {
        file.seek(SeekFrom::Start(len.saturating_sub(window)))
            .ok()?;
        let mut tail = Vec::new();
        (&mut file).take(window).read_to_end(&mut tail).ok()?;

        let found = tail.rsplit(|b| *b == b'\n').find_map(&matching);
        if found.is_some() {
            return found;
        }
        if window >= len {
            break;
        }
    }
    None
}

/// Time of the newest timestamped entry in a JSONL file, falling back to the
/// file's modification time. Many trailing entries carry no timestamp.
fn get_last_jsonl_timestamp(path: &Path) -> SystemTime {
    #[derive(Deserialize)]
    struct TimestampOnly {
        timestamp: Option<DateTime<Utc>>,
    }

    find_newest_line(path, |line| {
        serde_json::from_slice::<TimestampOnly>(line)
            .ok()?
            .timestamp
    })
    .map(SystemTime::from)
    .unwrap_or_else(|| {
        std::fs::metadata(path)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH)
    })
}

/// The newest title Claude Code generated for a session. It re-appends the title
/// as the session goes on, which keeps it near the end of the log.
fn read_ai_title(path: &Path) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct TitleEntry {
        r#type: String,
        ai_title: String,
    }

    find_newest_line(path, |line| {
        let entry: TitleEntry = serde_json::from_slice(line).ok()?;
        if entry.r#type != "ai-title" {
            return None;
        }
        // The title is written to the terminal as is
        let title: String = entry.ai_title.chars().filter(|c| !c.is_control()).collect();
        (!title.is_empty()).then_some(title)
    })
}

/// The `agent-{id}.jsonl` logs directly in `dir`, each with its id.
fn agent_logs(dir: &Path) -> impl Iterator<Item = (PathBuf, String)> + use<> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()? != "jsonl" {
                return None;
            }
            let id = path.file_stem()?.to_str()?.strip_prefix("agent-")?;
            let id = id.to_string();
            Some((path, id))
        })
}

/// The directories under `subagents/workflows/`, one per workflow run.
fn workflow_runs(subagents_dir: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(subagents_dir.join("workflows"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|run| run.path())
}

/// When a session last did anything, in its main log or in a sub-agent.
///
/// The main log is read for its newest timestamp, because its modification time
/// can be much later than its last entry. Sub-agent logs are only stat'ed: a
/// session can have well over a hundred, and the lists are rebuilt every few
/// seconds.
fn session_last_modified(log_path: &Path) -> SystemTime {
    let subagents_dir = log_path.with_extension("").join("subagents");
    std::iter::once(subagents_dir.clone())
        .chain(workflow_runs(&subagents_dir))
        .flat_map(|dir| agent_logs(&dir))
        .filter_map(|(path, _)| std::fs::metadata(path).ok()?.modified().ok())
        .fold(get_last_jsonl_timestamp(log_path), SystemTime::max)
}

/// The last activity of a project's newest session. Falls back to the project
/// directory's mtime if no sessions exist.
fn compute_project_last_modified(project_path: &Path) -> SystemTime {
    let mut max_modified = SystemTime::UNIX_EPOCH;

    // Scan for JSONL files in the project directory
    if let Ok(entries) = std::fs::read_dir(project_path) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                let modified = session_last_modified(&path);
                if modified > max_modified {
                    max_modified = modified;
                }
            }
        }
    }

    // If no sessions found, use the project directory's mtime
    if max_modified == SystemTime::UNIX_EPOCH
        && let Ok(metadata) = std::fs::metadata(project_path)
        && let Ok(modified) = metadata.modified()
    {
        return modified;
    }

    max_modified
}

pub fn discover_projects() -> Result<Vec<Project>> {
    let projects_dir = get_claude_projects_dir()
        .ok_or_else(|| anyhow::anyhow!("Could not find home directory"))?;

    if !projects_dir.exists() {
        return Ok(Vec::new());
    }

    let mut projects = Vec::new();

    for entry in std::fs::read_dir(&projects_dir)? {
        let entry = entry?;
        let path = entry.path();

        if path.is_dir() {
            let encoded_path = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();

            // The directory name is lossy (`/`, `.`, `_` and `-` all become `-`),
            // so decoding it is only the last resort.
            let original_path = read_original_path(&path, &encoded_path)
                .unwrap_or_else(|| PathBuf::from(encoded_path.replace('-', "/")));

            let name = original_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&encoded_path)
                .to_string();

            // Compute last_modified from session JSONL files
            let last_modified = compute_project_last_modified(&path);

            projects.push(Project {
                name,
                path,
                encoded_path,
                is_temp: is_temp_path(&original_path),
                worktree_of: worktree_of(&original_path),
                qualifier: None,
                original_path,
                last_modified,
            });
        }
    }

    // Sort by last modified, newest first
    projects.sort_by_key(|p| std::cmp::Reverse(p.last_modified));
    assign_qualifiers(&mut projects, dirs::home_dir().as_deref());
    Ok(projects)
}

fn is_temp_path(path: &Path) -> bool {
    ["/tmp", "/private/tmp", "/private/var/folders"]
        .iter()
        .any(|temp| path.starts_with(temp))
}

/// The repository a working directory belongs to, if it is in a linked git
/// worktree.
///
/// A worktree has a `.git` *file* pointing at `{repo}/worktrees/{name}`. A
/// submodule has one too, but it points into `modules/`.
fn worktree_of(path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return None;
    }
    let root = path.ancestors().find(|dir| dir.join(".git").exists())?;
    // Reading fails for the `.git` directory of an ordinary checkout
    let pointer = std::fs::read_to_string(root.join(".git")).ok()?;
    let git_dir = root.join(pointer.strip_prefix("gitdir:")?.trim());

    let worktrees = git_dir.parent()?;
    if worktrees.file_name()? != "worktrees" {
        return None;
    }
    // A relative pointer leaves `..` in the path, which has no file name
    let common = worktrees.parent()?;
    let common = common.canonicalize().unwrap_or_else(|_| common.into());

    // `repo/.git` and `repo/.bare` are named after `repo`, `repo.git` after itself
    let name = common.file_name()?.to_str()?;
    if name.starts_with('.') {
        Some(common.parent()?.file_name()?.to_str()?.to_string())
    } else {
        Some(name.strip_suffix(".git").unwrap_or(name).to_string())
    }
}

/// Gives projects that would be listed identically the fewest trailing parent
/// folders that tell them apart.
fn assign_qualifiers(projects: &mut [Project], home: Option<&Path>) {
    let parents: Vec<PathBuf> = projects
        .iter()
        .map(|p| {
            let parent = p.original_path.parent().unwrap_or(Path::new(""));
            match home.and_then(|home| parent.strip_prefix(home).ok()) {
                Some(rest) => Path::new("~").join(rest),
                None => parent.to_path_buf(),
            }
        })
        .collect();
    // The last `n` folders, or all of them if there are fewer
    let tail = |i: usize, n: usize| -> PathBuf {
        let parts: Vec<_> = parents[i].components().collect();
        parts[parts.len().saturating_sub(n)..].iter().collect()
    };

    let mut alike: HashMap<(bool, &str, Option<&str>), Vec<usize>> = HashMap::new();
    for (i, p) in projects.iter().enumerate() {
        alike
            .entry((p.is_temp, &p.name, p.worktree_of.as_deref()))
            .or_default()
            .push(i);
    }

    let mut qualifiers = Vec::new();
    for group in alike.values().filter(|group| group.len() > 1) {
        for &i in group {
            // Two log directories can report the same working directory, which
            // no number of parents separates
            let others: Vec<usize> = group
                .iter()
                .copied()
                .filter(|&j| parents[j] != parents[i])
                .collect();
            if others.is_empty() {
                continue;
            }
            let depth = parents[i].components().count();
            let n = (1..depth)
                .find(|&n| others.iter().all(|&j| tail(j, n) != tail(i, n)))
                .unwrap_or(depth);
            qualifiers.push((i, tail(i, n).to_string_lossy().into_owned()));
        }
    }

    for (i, qualifier) in qualifiers {
        projects[i].qualifier = Some(qualifier);
    }
}

/// How Claude Code derives a project directory name from a working directory.
fn encode_project_path(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Reads the working directory recorded in the project's logs.
///
/// A session can change directory part way through, so prefer a `cwd` that
/// encodes to this project's directory name over whichever comes first.
fn read_original_path(project_dir: &Path, encoded: &str) -> Option<PathBuf> {
    const SCAN_LIMIT: u64 = 2 * 1024 * 1024;

    #[derive(Deserialize)]
    struct CwdOnly {
        cwd: Option<String>,
    }

    let mut first = None;
    for entry in std::fs::read_dir(project_dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(file) = File::open(&path) else {
            continue;
        };
        for line in BufReader::new(file.take(SCAN_LIMIT))
            .lines()
            .map_while(Result::ok)
        {
            if !line.contains("\"cwd\"") {
                continue;
            }
            let Some(cwd) = serde_json::from_str::<CwdOnly>(&line)
                .ok()
                .and_then(|l| l.cwd)
            else {
                continue;
            };
            if encode_project_path(&cwd) == encoded {
                return Some(cwd.into());
            }
            first.get_or_insert_with(|| PathBuf::from(cwd));
        }
    }
    first
}

pub fn discover_sessions(project: &Project) -> Result<Vec<Session>> {
    let sessions_index_path = project.path.join("sessions-index.json");
    let mut sessions = Vec::new();

    // Load session summaries if available
    let summaries = load_session_summaries(&sessions_index_path);

    // Find all JSONL files in the project directory
    for entry in std::fs::read_dir(&project.path)? {
        let entry = entry?;
        let path = entry.path();

        if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            let session_id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();

            let last_modified = session_last_modified(&path);

            let summary =
                read_ai_title(&path).or_else(|| summaries.get(&session_id).cloned().flatten());

            sessions.push(Session {
                id: session_id,
                project_path: project.path.clone(),
                log_path: path,
                summary,
                last_modified,
            });
        }
    }

    // Sort by last modified, newest first
    sessions.sort_by_key(|s| std::cmp::Reverse(s.last_modified));
    Ok(sessions)
}

fn load_session_summaries(path: &Path) -> HashMap<String, Option<String>> {
    let mut summaries = HashMap::new();

    if let Ok(content) = std::fs::read_to_string(path)
        && let Ok(index) = serde_json::from_str::<SessionsIndex>(&content)
    {
        for entry in index.entries {
            summaries.insert(entry.session_id, entry.summary);
        }
    }

    summaries
}

impl Session {
    /// Returns the timestamp formatted as HH:MM:SS
    pub fn timestamp_str(&self) -> String {
        let datetime: DateTime<Local> = self.last_modified.into();
        datetime.format("%H:%M:%S").to_string()
    }

    /// Returns the session ID (possibly truncated)
    pub fn short_id(&self) -> String {
        if self.id.len() > 8 {
            format!("{}...", &self.id[..8])
        } else {
            self.id.clone()
        }
    }

    /// Returns display name without timestamp: "summary" or "id..."
    pub fn display_name_without_timestamp(&self) -> String {
        if let Some(ref summary) = self.summary {
            // Truncate long summaries (respecting char boundaries)
            if summary.len() > 40 {
                let truncate_at = summary
                    .char_indices()
                    .take_while(|(i, _)| *i < 37)
                    .last()
                    .map(|(i, c)| i + c.len_utf8())
                    .unwrap_or(summary.len());
                format!("{}...", &summary[..truncate_at])
            } else {
                summary.clone()
            }
        } else {
            self.short_id()
        }
    }

    /// Returns display name with timestamp: "summary (HH:MM:SS)" or "id... (HH:MM:SS)"
    pub fn display_name(&self) -> String {
        format!(
            "{} ({})",
            self.display_name_without_timestamp(),
            self.timestamp_str()
        )
    }
}

/// Discovers all agents for a session: the main log, directly spawned
/// sub-agents (`{session}/subagents/`) and dynamic workflow agents
/// (`{session}/subagents/workflows/{run}/`).
///
/// "Main" comes first, then everything else by most recent activity.
pub fn discover_agents(session: &Session) -> Result<Vec<Agent>> {
    let mut agents = vec![Agent {
        id: "main".to_string(),
        display_name: "Main".to_string(),
        log_path: session.log_path.clone(),
        last_modified: get_last_jsonl_timestamp(&session.log_path),
        is_main: true,
    }];

    let session_dir = session.project_path.join(&session.id);
    let subagents_dir = session_dir.join("subagents");
    collect_agents(&subagents_dir, None, &mut agents);

    let scripts = script_names(&session_dir.join("workflows").join("scripts"));
    for run in workflow_runs(&subagents_dir) {
        let run_id = run.file_name().unwrap_or_default().to_string_lossy();
        // Scripts are saved as `{workflow name}-{run id}.js`
        let suffix = format!("-{run_id}.js");
        let workflow = scripts
            .iter()
            .find_map(|s| s.strip_suffix(&suffix))
            .unwrap_or(&run_id);
        collect_agents(&run, Some(workflow), &mut agents);
    }

    agents[1..].sort_by_key(|a| std::cmp::Reverse(a.last_modified));
    Ok(agents)
}

fn script_names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

/// The `agent-{id}.meta.json` Claude Code writes next to an agent's log.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentMeta {
    agent_type: Option<String>,
    description: Option<String>,
    workflow_phase: Option<String>,
}

/// Appends the `agent-*.jsonl` logs found directly in `dir`.
fn collect_agents(dir: &Path, workflow: Option<&str>, agents: &mut Vec<Agent>) {
    let found: Vec<(PathBuf, String, AgentMeta)> = agent_logs(dir)
        .map(|(path, id)| {
            let meta = std::fs::read(path.with_extension("meta.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
            (path, id, meta)
        })
        .collect();

    // Workflows that don't label their agents get the start of the prompt as a
    // description, identical across agents. Only show ones that tell them apart.
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for (_, _, meta) in &found {
        if let Some(description) = &meta.description {
            *uses.entry(description).or_default() += 1;
        }
    }

    for (path, id, meta) in &found {
        let description = meta.description.as_deref();
        let display_name = match workflow {
            Some(workflow) => {
                let phase = meta.workflow_phase.as_deref().unwrap_or("agent");
                match description.filter(|d| uses[d] == 1) {
                    Some(description) => format!("{workflow}/{phase}: {description}"),
                    None => format!("{workflow}/{phase}"),
                }
            }
            None => match (description, &meta.agent_type) {
                (Some(description), _) => description.to_string(),
                (None, Some(agent_type)) => {
                    format!("{agent_type} {}", id.chars().take(7).collect::<String>())
                }
                (None, None) => id.clone(),
            },
        };

        agents.push(Agent {
            id: id.clone(),
            display_name,
            log_path: path.clone(),
            last_modified: get_last_jsonl_timestamp(path),
            is_main: false,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn project(original_path: &str) -> Project {
        let original_path = PathBuf::from(original_path);
        Project {
            name: original_path.file_name().unwrap().to_str().unwrap().into(),
            path: PathBuf::new(),
            encoded_path: String::new(),
            is_temp: is_temp_path(&original_path),
            worktree_of: None,
            qualifier: None,
            original_path,
            last_modified: SystemTime::UNIX_EPOCH,
        }
    }

    fn qualifiers(paths: &[&str]) -> Vec<Option<String>> {
        let mut projects: Vec<Project> = paths.iter().map(|p| project(p)).collect();
        assign_qualifiers(&mut projects, Some(Path::new("/home/me")));
        projects.into_iter().map(|p| p.qualifier).collect()
    }

    #[test]
    fn temp_directories_match_whole_components() {
        for temp in ["/tmp/x", "/private/tmp/a/b", "/private/var/folders/ab/T/x"] {
            assert!(is_temp_path(Path::new(temp)), "{temp}");
        }
        for other in ["/tmpfoo/x", "/home/me/tmp/x", "/private/var/db"] {
            assert!(!is_temp_path(Path::new(other)), "{other}");
        }
    }

    #[test]
    fn worktrees_report_their_repository() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let pointer = |at: &str, gitdir: &str| {
            write(&root.join(at).join(".git"), &format!("gitdir: {gitdir}\n"));
        };
        let absolute = |rest: &str| root.join(rest).to_string_lossy().into_owned();

        std::fs::create_dir_all(root.join("repo/.git/worktrees/wt")).unwrap();
        pointer("wt", &absolute("repo/.git/worktrees/wt"));
        std::fs::create_dir_all(root.join("wt/crates/inner")).unwrap();
        pointer("repo/vendor/sub", &absolute("repo/.git/modules/sub"));
        pointer("of-bare", &absolute("shop.git/worktrees/of-bare"));
        pointer("proj/main", &absolute("proj/.bare/worktrees/main"));
        pointer("repo/nested", "../.git/worktrees/nested");

        let of = |at: &str| worktree_of(&root.join(at));
        assert_eq!(of("wt").as_deref(), Some("repo"));
        assert_eq!(of("wt/crates/inner").as_deref(), Some("repo"));
        assert_eq!(of("repo"), None);
        assert_eq!(of("repo/vendor/sub"), None);
        assert_eq!(of("of-bare").as_deref(), Some("shop"));
        assert_eq!(of("proj/main").as_deref(), Some("proj"));
        assert_eq!(of("repo/nested").as_deref(), Some("repo"));
        assert_eq!(of("deleted/worktree"), None);
    }

    #[test]
    fn unique_names_get_no_qualifier() {
        assert_eq!(qualifiers(&["/a/one", "/a/two"]), [None, None]);
        // The temp group is listed separately, so it cannot clash
        assert_eq!(qualifiers(&["/a/one", "/tmp/one"]), [None, None]);
    }

    #[test]
    fn clashing_names_get_as_few_parents_as_needed() {
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            qualifiers(&["/home/me/cairn/shop", "/home/me/scree/shop"]),
            [some("cairn"), some("scree")]
        );
        assert_eq!(
            qualifiers(&["/w/a/x/app", "/w/b/x/app", "/w/y/app"]),
            [some("a/x"), some("b/x"), some("y")]
        );
        // One path's parents are the tail of the other's
        assert_eq!(
            qualifiers(&["/p/app", "/q/p/app", "/home/me/app"]),
            [some("/p"), some("q/p"), some("~")]
        );
    }

    #[test]
    fn identical_paths_terminate_without_a_qualifier() {
        assert_eq!(qualifiers(&["/a/app", "/a/app"]), [None, None]);
        assert_eq!(
            qualifiers(&["/a/app", "/a/app", "/b/app"]),
            [
                Some("a".to_string()),
                Some("a".to_string()),
                Some("b".to_string())
            ]
        );
    }

    #[test]
    fn discovers_direct_and_workflow_agents() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let log = root.join("s1.jsonl");
        write(&log, "{}\n");
        let sub = root.join("s1/subagents");
        write(&sub.join("agent-direct.jsonl"), "{}\n");
        write(
            &sub.join("agent-direct.meta.json"),
            r#"{"agentType":"Explore","description":"Find the thing"}"#,
        );
        let run = sub.join("workflows/wf_1-abc");
        write(&run.join("journal.jsonl"), "{}\n");
        for (id, phase, description) in [
            ("a", "Plan", "same prompt"),
            ("b", "Execute", "same prompt"),
            ("c", "Review", "check the parser"),
        ] {
            write(&run.join(format!("agent-{id}.jsonl")), "{}\n");
            write(
                &run.join(format!("agent-{id}.meta.json")),
                &format!(r#"{{"workflowPhase":"{phase}","description":"{description}"}}"#),
            );
        }
        write(&root.join("s1/workflows/scripts/my-loop-wf_1-abc.js"), "");

        let session = Session {
            id: "s1".into(),
            project_path: root.into(),
            log_path: log,
            summary: None,
            last_modified: SystemTime::UNIX_EPOCH,
        };
        let mut names: Vec<String> = discover_agents(&session)
            .unwrap()
            .into_iter()
            .map(|a| a.display_name)
            .collect();
        assert_eq!(names[0], "Main");
        names.sort();
        assert_eq!(
            names,
            [
                "Find the thing",
                "Main",
                "my-loop/Execute",
                "my-loop/Plan",
                "my-loop/Review: check the parser",
            ]
        );
    }

    #[test]
    fn original_path_comes_from_cwd_not_the_directory_name() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("s.jsonl"),
            "{\"cwd\":\"/elsewhere\"}\n{\"cwd\":\"/u/.cfg/my-app\"}\n",
        );
        assert_eq!(
            read_original_path(dir.path(), "-u--cfg-my-app"),
            Some(PathBuf::from("/u/.cfg/my-app"))
        );
    }

    #[test]
    fn last_timestamp_skips_large_and_untimestamped_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let padding = "é".repeat(20_000);
        write(
            &path,
            &format!(
                "{{\"timestamp\":\"2020-01-02T03:04:05Z\"}}\n{{\"type\":\"x\",\"p\":\"{padding}\"}}\n"
            ),
        );
        let expected: DateTime<Utc> = "2020-01-02T03:04:05Z".parse().unwrap();
        assert_eq!(get_last_jsonl_timestamp(&path), SystemTime::from(expected));
    }

    fn at(time: &str) -> SystemTime {
        time.parse::<DateTime<Utc>>().unwrap().into()
    }

    /// Writes a session's main log, with its one entry timestamped `time`.
    fn write_session(store: &Path, id: &str, time: &str) {
        write(
            &store.join(format!("{id}.jsonl")),
            &format!("{{\"timestamp\":\"{time}\"}}\n"),
        );
    }

    /// Writes a log under `store`, last modified at `time`.
    fn write_modified(store: &Path, log: &str, time: &str) {
        let path = store.join(log);
        write(&path, "{}\n");
        let file = File::options().write(true).open(path).unwrap();
        file.set_modified(at(time)).unwrap();
    }

    #[test]
    fn sub_agent_writes_move_their_session_and_project_up() {
        for agent in [
            "old/subagents/agent-a.jsonl",
            "old/subagents/workflows/wf_1/agent-a.jsonl",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = dir.path();
            write_session(store, "old", "2020-01-01T00:00:00Z");
            write_session(store, "between", "2020-01-02T00:00:00Z");
            write_modified(store, agent, "2020-01-03T00:00:00Z");

            let project = Project {
                path: store.into(),
                ..project("/a/app")
            };
            let sessions = discover_sessions(&project).unwrap();
            let order: Vec<_> = sessions
                .iter()
                .map(|s| (s.id.as_str(), s.last_modified))
                .collect();
            assert_eq!(
                order,
                [
                    ("old", at("2020-01-03T00:00:00Z")),
                    ("between", at("2020-01-02T00:00:00Z")),
                ],
                "{agent}"
            );
            assert_eq!(
                compute_project_last_modified(store),
                at("2020-01-03T00:00:00Z"),
                "{agent}"
            );
        }
    }

    #[test]
    fn workflow_journal_is_not_session_activity() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path();
        write_session(store, "s", "2020-01-01T00:00:00Z");
        write_modified(
            store,
            "s/subagents/workflows/wf_1/journal.jsonl",
            "2020-01-03T00:00:00Z",
        );
        assert_eq!(
            session_last_modified(&store.join("s.jsonl")),
            at("2020-01-01T00:00:00Z")
        );
    }

    const SESSION_ID: &str = "37ae5dbf-0000";

    /// Discovers the one session in a project holding `log`, with `index` as its
    /// sessions-index.json summary.
    fn discover_one(log: &str, index: Option<&str>) -> Session {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join(format!("{SESSION_ID}.jsonl")), log);
        if let Some(summary) = index {
            write(
                &dir.path().join("sessions-index.json"),
                &format!(r#"{{"entries":[{{"sessionId":"{SESSION_ID}","summary":"{summary}"}}]}}"#),
            );
        }
        let project = Project {
            path: dir.path().into(),
            ..project("/a/app")
        };
        discover_sessions(&project).unwrap().remove(0)
    }

    fn title_entry(title: &str) -> String {
        format!("{{\"type\":\"ai-title\",\"aiTitle\":\"{title}\"}}\n")
    }

    fn untitled_entry(bytes: usize) -> String {
        format!("{{\"type\":\"x\",\"p\":\"{}\"}}\n", "a".repeat(bytes))
    }

    #[test]
    fn newest_ai_title_names_the_session() {
        let log = title_entry("Old title") + &title_entry("New title") + &untitled_entry(10);
        let session = discover_one(&log, Some("Index summary"));
        assert_eq!(session.display_name_without_timestamp(), "New title");
        assert_eq!(
            session.display_name(),
            format!("New title ({})", session.timestamp_str())
        );
    }

    #[test]
    fn ai_title_loses_control_characters() {
        let log = title_entry("Kept") + &title_entry(r"\u001b[2JClear\n");
        assert_eq!(
            discover_one(&log, None).summary.as_deref(),
            Some("[2JClear")
        );
        let log = title_entry("Kept") + &title_entry(r"\u0007");
        assert_eq!(discover_one(&log, None).summary.as_deref(), Some("Kept"));
    }

    #[test]
    fn ai_title_is_found_behind_a_large_entry() {
        let log = title_entry("Far back") + &untitled_entry(200 * 1024);
        assert_eq!(
            discover_one(&log, None).summary.as_deref(),
            Some("Far back")
        );
    }

    #[test]
    fn ai_title_lookup_stops_two_megabytes_from_the_end() {
        let log = title_entry("Too far back") + &untitled_entry(2 * 1024 * 1024);
        assert_eq!(discover_one(&log, None).summary, None);
    }

    #[test]
    fn untitled_session_shows_index_summary_or_short_id() {
        let log = untitled_entry(10);
        let indexed = discover_one(&log, Some("Index summary"));
        assert_eq!(indexed.display_name_without_timestamp(), "Index summary");
        let bare = discover_one(&log, None);
        assert_eq!(bare.display_name_without_timestamp(), "37ae5dbf...");
    }
}
