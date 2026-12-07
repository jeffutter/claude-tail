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
}

impl Project {
    /// Returns the timestamp formatted as HH:MM:SS
    pub fn timestamp_str(&self) -> String {
        let datetime: DateTime<Local> = self.last_modified.into();
        datetime.format("%H:%M:%S").to_string()
    }

    /// Returns display string with timestamp: "abbreviated_path (HH:MM:SS)"
    pub fn display_name_with_timestamp(&self) -> String {
        format!("{} ({})", self.abbreviated_path(), self.timestamp_str())
    }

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

/// Time of the newest timestamped entry in a JSONL file, falling back to the
/// file's modification time.
///
/// Only the tail is read. Many trailing entries carry no timestamp and a single
/// entry can be far larger than the first window, so the window grows until one
/// is found.
fn get_last_jsonl_timestamp(path: &Path) -> SystemTime {
    #[derive(Deserialize)]
    struct TimestampOnly {
        timestamp: Option<DateTime<Utc>>,
    }

    let find = || -> Option<SystemTime> {
        let mut file = File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        for window in [8 * 1024, 128 * 1024, 2 * 1024 * 1024] {
            file.seek(SeekFrom::Start(len.saturating_sub(window)))
                .ok()?;
            let mut tail = Vec::new();
            (&mut file).take(window).read_to_end(&mut tail).ok()?;

            let found = tail.rsplit(|b| *b == b'\n').find_map(|line| {
                serde_json::from_slice::<TimestampOnly>(line)
                    .ok()?
                    .timestamp
            });
            if let Some(timestamp) = found {
                return Some(timestamp.into());
            }
            if window >= len {
                break;
            }
        }
        None
    };

    find().unwrap_or_else(|| {
        std::fs::metadata(path)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH)
    })
}

/// Computes the last modified time for a project by finding the most recent
/// session JSONL file. Falls back to the project directory's mtime if no sessions exist.
fn compute_project_last_modified(project_path: &Path) -> SystemTime {
    let mut max_modified = SystemTime::UNIX_EPOCH;

    // Scan for JSONL files in the project directory
    if let Ok(entries) = std::fs::read_dir(project_path) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                let modified = get_last_jsonl_timestamp(&path);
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
                original_path,
                last_modified,
            });
        }
    }

    // Sort by last modified, newest first
    projects.sort_by_key(|p| std::cmp::Reverse(p.last_modified));
    Ok(projects)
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

            let last_modified = get_last_jsonl_timestamp(&path);

            let summary = summaries.get(&session_id).cloned().flatten();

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
        let timestamp = self.timestamp_str();
        if let Some(ref summary) = self.summary {
            // Truncate long summaries (respecting char boundaries)
            if summary.len() > 40 {
                let truncate_at = summary
                    .char_indices()
                    .take_while(|(i, _)| *i < 37)
                    .last()
                    .map(|(i, c)| i + c.len_utf8())
                    .unwrap_or(summary.len());
                format!("{}... ({})", &summary[..truncate_at], timestamp)
            } else {
                format!("{} ({})", summary, timestamp)
            }
        } else {
            format!("{} ({})", self.short_id(), timestamp)
        }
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

    if let Ok(runs) = std::fs::read_dir(subagents_dir.join("workflows")) {
        let scripts = script_names(&session_dir.join("workflows").join("scripts"));
        for run in runs.flatten() {
            let run_id = run.file_name().to_string_lossy().into_owned();
            // Scripts are saved as `{workflow name}-{run id}.js`
            let suffix = format!("-{run_id}.js");
            let workflow = scripts
                .iter()
                .find_map(|s| s.strip_suffix(&suffix))
                .unwrap_or(&run_id);
            collect_agents(&run.path(), Some(workflow), &mut agents);
        }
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
    let found: Vec<(PathBuf, String, AgentMeta)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()? != "jsonl" {
                return None;
            }
            let id = path
                .file_stem()?
                .to_str()?
                .strip_prefix("agent-")?
                .to_string();
            let meta = std::fs::read(path.with_extension("meta.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
            Some((path, id, meta))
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
}
