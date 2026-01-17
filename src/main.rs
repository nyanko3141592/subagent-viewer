use anyhow::Result;
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, MouseEventKind,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
    Frame, Terminal,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::BufRead,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant, SystemTime},
};

// Constants
const MAX_CONTEXT_TOKENS: u64 = 200_000;
const AUTO_REFRESH_MS: u64 = 300;
const MAX_PROJECTS: usize = 20;
const SESSION_TTL_SECS: u64 = 3600;
const MAX_TOOLS_PER_SESSION: usize = 50;
const ACTIVE_THRESHOLD_SECS: u64 = 30;
const RECENT_THRESHOLD_SECS: u64 = 300;

// Color Palette (6 colors)
mod colors {
    use ratatui::style::Color;
    pub const PRIMARY: Color = Color::Cyan;      // Selection, headers
    pub const SECONDARY: Color = Color::Magenta; // Agents, Task
    pub const MUTED: Color = Color::DarkGray;    // Inactive, secondary info
    pub const SUCCESS: Color = Color::Green;     // Active, completed
    pub const WARNING: Color = Color::Yellow;    // Pending, bash/write
    pub const ALERT: Color = Color::Red;         // Waiting for input
}

#[derive(Debug, Clone)]
struct Project {
    name: String,
    path: String, // Full project path for filtering
    sessions: Vec<Session>,
}

impl Project {
    fn todo_stats(&self) -> (usize, usize) {
        let mut completed = 0;
        let mut pending = 0;
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for session in &self.sessions {
            for todo in &session.todos {
                if seen.insert(&todo.content) {
                    if todo.status == "completed" {
                        completed += 1;
                    } else {
                        pending += 1;
                    }
                }
            }
        }
        (completed, pending)
    }

    fn is_active(&self) -> bool {
        self.sessions.iter().any(|s| s.is_active)
    }

    fn last_activity_time(&self) -> Option<SystemTime> {
        self.sessions.iter().map(|s| s.last_activity).max()
    }

    fn seconds_since_activity(&self) -> Option<u64> {
        self.last_activity_time().and_then(|t| {
            SystemTime::now()
                .duration_since(t)
                .ok()
                .map(|d| d.as_secs())
        })
    }

    fn time_ago(&self) -> String {
        self.seconds_since_activity()
            .map(format_time_ago)
            .unwrap_or_else(|| "?".to_string())
    }

    fn context_used(&self) -> u64 {
        self.sessions
            .iter()
            .map(|s| s.context_tokens)
            .max()
            .unwrap_or(0)
    }

    fn context_display(&self) -> String {
        let used = self.context_used();
        if used == 0 {
            return String::new();
        }
        let percent = (used as f64 / MAX_CONTEXT_TOKENS as f64 * 100.0) as u64;
        let used_k = used / 1000;
        format!("{}k/200k ({}%)", used_k, percent)
    }

    fn git_branch(&self) -> Option<&str> {
        for session in &self.sessions {
            if let Some(ref branch) = session.git_branch {
                return Some(branch);
            }
        }
        None
    }

    fn has_source(&self, source: &ProjectSource) -> bool {
        self.sessions.iter().any(|s| &s.source == source)
    }

    fn session_state(&self) -> &SessionState {
        self.sessions
            .first()
            .map(|s| &s.state)
            .unwrap_or(&SessionState::Unknown)
    }

    #[allow(dead_code)]
    fn running_agents(&self) -> Vec<&str> {
        let mut agents = Vec::new();
        for session in &self.sessions {
            for tool in &session.tools_used {
                if tool.tool_name == "Task" {
                    if let Some(status) = &tool.subagent_status {
                        if status == "running" {
                            if let Some(agent_type) = &tool.subagent_type {
                                agents.push(agent_type.as_str());
                            }
                        }
                    }
                }
            }
        }
        agents
    }

    /// Calculate priority for sorting (higher = needs attention sooner)
    fn priority(&self) -> u64 {
        let state = self.session_state();
        let is_active = self.is_active();
        let wait_secs = self.seconds_since_activity().unwrap_or(0);
        calculate_priority(state, is_active, wait_secs)
    }

    /// Check if this project is waiting for user action
    #[allow(dead_code)]
    fn is_waiting(&self) -> bool {
        !self.is_active() && matches!(
            self.session_state(),
            SessionState::AwaitingInput | SessionState::AwaitingBash | SessionState::AwaitingFileChange
        )
    }

    /// Get wait time description for waiting projects
    #[allow(dead_code)]
    fn wait_time_display(&self) -> Option<String> {
        if !self.is_waiting() {
            return None;
        }
        self.seconds_since_activity().map(|secs| {
            if secs < 60 {
                format!("{}秒", secs)
            } else if secs < 3600 {
                format!("{}分", secs / 60)
            } else {
                format!("{}時間", secs / 3600)
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
enum SessionState {
    Completed,           // 正常終了
    AwaitingBash,        // Bash承認待ち
    AwaitingFileChange,  // ファイル変更承認待ち
    AwaitingInput,       // ユーザー入力待ち
    Running,             // 実行中
    Unknown,             // 不明
}

#[derive(Debug, Clone)]
struct Session {
    last_activity: SystemTime,
    tools_used: Vec<ToolUse>,
    todos: Vec<TodoItem>,
    is_active: bool,
    context_tokens: u64,
    git_branch: Option<String>,
    source: ProjectSource,
    state: SessionState,
}

#[derive(Debug, Clone)]
struct ToolUse {
    tool_name: String,
    description: Option<String>,
    // Subagent-specific fields
    subagent_type: Option<String>,
    subagent_status: Option<String>, // "running", "completed", "waiting"
    subagent_duration_ms: Option<u64>,
    subagent_tool_count: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TodoItem {
    content: String,
    status: String,
    #[serde(rename = "activeForm")]
    active_form: Option<String>,
}

// Source identifier for projects
#[derive(Debug, Clone, PartialEq)]
enum ProjectSource {
    ClaudeCode,
    OpenCode,
}

struct SessionInfo {
    session_id: String,
    last_activity: SystemTime,
}

struct App {
    projects: Vec<Project>,
    claude_dir: PathBuf,
    opencode_dir: PathBuf,
    last_refresh: Instant,
    auto_refresh_interval: Duration,
    // UI state
    scroll_offset: usize,
    expanded_projects: HashSet<String>,
    selected_project_index: usize,
    compact_mode: bool,
    // Filter state
    filter_cwd: bool,
    cwd: PathBuf,
    // Alert state
    previous_active_states: HashMap<String, bool>,
    alert_projects: Vec<String>, // Projects that just became waiting
}

impl App {
    fn new() -> Result<Self> {
        let home =
            dirs::home_dir().ok_or_else(|| anyhow::anyhow!("Could not find home directory"))?;

        let claude_dir = home.join(".claude");
        let opencode_dir = home.join(".local/share/opencode");
        let cwd = std::env::current_dir().unwrap_or_default();

        Ok(Self {
            projects: Vec::new(),
            claude_dir,
            opencode_dir,
            last_refresh: Instant::now(),
            auto_refresh_interval: Duration::from_millis(AUTO_REFRESH_MS),
            scroll_offset: 0,
            expanded_projects: HashSet::new(),
            selected_project_index: 0,
            compact_mode: false,
            filter_cwd: false,
            cwd,
            previous_active_states: HashMap::new(),
            alert_projects: Vec::new(),
        })
    }

    fn scroll_up(&mut self, amount: usize) {
        self.scroll_offset = self.scroll_offset.saturating_sub(amount);
    }

    fn scroll_down(&mut self, amount: usize, max_lines: usize, visible_height: usize) {
        let max_scroll = max_lines.saturating_sub(visible_height);
        self.scroll_offset = (self.scroll_offset + amount).min(max_scroll);
    }

    fn refresh(&mut self) -> Result<()> {
        self.load_projects()?;
        self.last_refresh = Instant::now();

        // Detect state changes for alerts
        self.alert_projects.clear();
        for project in &self.projects {
            let was_active = self
                .previous_active_states
                .get(&project.name)
                .copied()
                .unwrap_or(false);
            let is_active = project.is_active();
            let name = project.name.clone();

            // Trigger alert when project becomes inactive (waiting)
            if was_active && !is_active {
                self.alert_projects.push(name.clone());
                // Terminal bell
                print!("\x07");
            }

            self.previous_active_states.insert(name, is_active);
        }

        // Ensure selected index is valid after refresh
        self.ensure_selected_visible();

        Ok(())
    }

    fn should_auto_refresh(&self) -> bool {
        self.last_refresh.elapsed() >= self.auto_refresh_interval
    }

    fn load_projects(&mut self) -> Result<()> {
        // Use project name as key to merge same projects from different sources
        let mut projects_map: HashMap<String, Project> = HashMap::new();

        // Load Claude Code projects
        let claude_projects_dir = self.claude_dir.join("projects");
        if claude_projects_dir.exists() {
            for entry in fs::read_dir(&claude_projects_dir)? {
                let entry = entry?;
                let path = entry.path();

                if !path.is_dir() {
                    continue;
                }

                let dir_name = match path.file_name().and_then(|n| n.to_str()) {
                    Some(name) if !name.is_empty() => name.to_string(),
                    _ => continue,
                };

                let project_path = dir_name.replace("-", "/");
                let project_name = project_path
                    .split('/')
                    .next_back()
                    .unwrap_or(&dir_name)
                    .to_string();

                // Skip empty project names
                if project_name.is_empty() {
                    continue;
                }

                let sessions = self.load_claude_sessions(&path)?;

                if !sessions.is_empty() {
                    let key = project_name.to_lowercase();
                    let project = Project { name: project_name, path: project_path, sessions };
                    merge_project(&mut projects_map, key, project);
                }
            }
        }

        // Load OpenCode projects
        if self.opencode_dir.exists() {
            if let Ok(opencode_projects) = self.load_opencode_projects() {
                for project in opencode_projects {
                    let key = project.name.to_lowercase();
                    merge_project(&mut projects_map, key, project);
                }
            }
        }

        // Sort sessions within each project by last_activity
        for project in projects_map.values_mut() {
            project
                .sessions
                .sort_by(|a, b| b.last_activity.cmp(&a.last_activity));
        }

        let mut projects: Vec<Project> = projects_map.into_values().collect();
        // Sort by priority: higher priority (needs attention) first
        // Priority order: AwaitingInput > AwaitingBash/FileChange > Running > Completed
        // Within same priority level, longer wait time comes first
        projects.sort_by(|a, b| {
            let a_priority = a.priority();
            let b_priority = b.priority();

            match b_priority.cmp(&a_priority) {
                std::cmp::Ordering::Equal => a.name.cmp(&b.name), // Stable alphabetical order
                other => other,
            }
        });

        // Filter by current directory if enabled
        if self.filter_cwd {
            let cwd_str = self.cwd.to_string_lossy();
            projects.retain(|p| p.path == cwd_str);
        }

        projects.truncate(MAX_PROJECTS);
        self.projects = projects;

        // Only expand NEW projects (don't re-expand collapsed ones)
        for project in &self.projects {
            // If this is a new project we haven't seen, expand it by default
            if !self.previous_active_states.contains_key(&project.name) {
                self.expanded_projects.insert(project.name.clone());
            }
        }

        Ok(())
    }

    fn load_claude_sessions(&self, project_dir: &PathBuf) -> Result<Vec<Session>> {
        let mut sessions = Vec::new();
        let now = SystemTime::now();
        let session_cutoff = now - Duration::from_secs(SESSION_TTL_SECS);

        for entry in fs::read_dir(project_dir)? {
            let entry = entry?;
            let path = entry.path();

            if path.extension().map_or(false, |e| e == "jsonl") {
                let metadata = entry.metadata()?;
                let modified = metadata.modified()?;

                if modified < session_cutoff {
                    continue;
                }

                let (tools, todos, context_tokens, git_branch, session_state) =
                    self.parse_claude_session_log(&path)?;
                let is_active = modified > (now - Duration::from_secs(ACTIVE_THRESHOLD_SECS));

                sessions.push(Session {
                    last_activity: modified,
                    tools_used: tools,
                    todos,
                    is_active,
                    context_tokens,
                    git_branch,
                    source: ProjectSource::ClaudeCode,
                    state: session_state,
                });
            }
        }

        sessions.sort_by(|a, b| b.last_activity.cmp(&a.last_activity));
        Ok(sessions)
    }

    fn parse_claude_session_log(
        &self,
        path: &PathBuf,
    ) -> Result<(Vec<ToolUse>, Vec<TodoItem>, u64, Option<String>, SessionState)> {
        let file = fs::File::open(path)?;
        let reader = std::io::BufReader::new(file);

        let mut tools = Vec::new();
        let mut todos = Vec::new();
        let mut max_context_tokens: u64 = 0;
        let mut pending_tools: HashMap<String, usize> = HashMap::new();
        let mut git_branch: Option<String> = None;
        // Store only needed info for session state (avoid cloning entire JSON)
        let mut last_entry_info: Option<(String, String, String, String)> = None; // (type, subtype, stop_reason, tool_name)

        for line in reader.lines() {
            let line = line?;
            if let Ok(json) = serde_json::from_str::<Value>(&line) {
                // Extract session state info without cloning
                let entry_type = json.get("type").and_then(|t| t.as_str()).unwrap_or("").to_string();
                let subtype = json.get("subtype").and_then(|t| t.as_str()).unwrap_or("").to_string();
                let stop_reason = json.get("message")
                    .and_then(|m| m.get("stop_reason"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string();
                let tool_name = json.get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_array())
                    .and_then(|arr| arr.iter()
                        .find(|item| item.get("type").and_then(|t| t.as_str()) == Some("tool_use"))
                        .and_then(|item| item.get("name").and_then(|n| n.as_str())))
                    .unwrap_or("")
                    .to_string();
                last_entry_info = Some((entry_type, subtype, stop_reason, tool_name));
                // Extract gitBranch if present
                if git_branch.is_none() {
                    if let Some(branch) = json.get("gitBranch").and_then(|b| b.as_str()) {
                        if !branch.is_empty() {
                            git_branch = Some(branch.to_string());
                        }
                    }
                }

                if let Some(message) = json.get("message") {
                    // Parse usage/context tokens
                    if let Some(usage) = message.get("usage") {
                        let input = usage
                            .get("input_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        let cache_read = usage
                            .get("cache_read_input_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        let total = input + cache_read;
                        if total > max_context_tokens {
                            max_context_tokens = total;
                        }
                    }

                    if let Some(content) = message.get("content") {
                        if let Some(arr) = content.as_array() {
                            for item in arr {
                                if item.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                                    let tool_name = item
                                        .get("name")
                                        .and_then(|n| n.as_str())
                                        .unwrap_or("Unknown")
                                        .to_string();

                                    let description = item
                                        .get("input")
                                        .and_then(|i| i.get("description"))
                                        .and_then(|d| d.as_str())
                                        .or_else(|| {
                                            item.get("input")
                                                .and_then(|i| i.get("prompt"))
                                                .and_then(|p| p.as_str())
                                        })
                                        .or_else(|| {
                                            item.get("input")
                                                .and_then(|i| i.get("command"))
                                                .and_then(|c| c.as_str())
                                        })
                                        .map(|s| s.to_string());

                                    // Extract subagent-specific info for Task tools
                                    let (
                                        subagent_type,
                                        subagent_status,
                                        subagent_duration_ms,
                                        subagent_tool_count,
                                    ) = if tool_name == "Task" {
                                        let agent_type = item
                                            .get("input")
                                            .and_then(|i| i.get("subagent_type"))
                                            .and_then(|t| t.as_str())
                                            .map(|s| s.to_string());
                                        (agent_type, Some("running".to_string()), None, None)
                                    } else {
                                        (None, None, None, None)
                                    };

                                    let tool_id = item
                                        .get("id")
                                        .and_then(|i| i.as_str())
                                        .map(|s| s.to_string());

                                    tools.push(ToolUse {
                                        tool_name,
                                        description,
                                        subagent_type,
                                        subagent_status,
                                        subagent_duration_ms,
                                        subagent_tool_count,
                                    });

                                    // Store tool_id for later matching with results
                                    if let Some(id) = tool_id {
                                        pending_tools.insert(id, tools.len() - 1);
                                    }
                                }
                            }
                        }
                    }
                }

                // Check for tool results to update subagent status
                if let Some(tool_result) = json.get("toolUseResult") {
                    // Find the corresponding tool by looking for tool_use_id in the message
                    if let Some(message) = json.get("message") {
                        if let Some(content) = message.get("content") {
                            if let Some(arr) = content.as_array() {
                                for item in arr {
                                    if item.get("type").and_then(|t| t.as_str())
                                        == Some("tool_result")
                                    {
                                        if let Some(tool_use_id) =
                                            item.get("tool_use_id").and_then(|t| t.as_str())
                                        {
                                            if let Some(&idx) = pending_tools.get(tool_use_id) {
                                                if idx < tools.len() {
                                                    // Update subagent info from result
                                                    let status = tool_result
                                                        .get("status")
                                                        .and_then(|s| s.as_str())
                                                        .map(|s| s.to_string());
                                                    let duration = tool_result
                                                        .get("totalDurationMs")
                                                        .and_then(|d| d.as_u64());
                                                    let tool_count = tool_result
                                                        .get("totalToolUseCount")
                                                        .and_then(|c| c.as_u64());

                                                    if status.is_some()
                                                        || duration.is_some()
                                                        || tool_count.is_some()
                                                    {
                                                        tools[idx].subagent_status = status;
                                                        tools[idx].subagent_duration_ms = duration;
                                                        tools[idx].subagent_tool_count = tool_count;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(session_id) = path.file_stem().and_then(|n| n.to_str()) {
            let todos_path = self
                .claude_dir
                .join("todos")
                .join(format!("{}-agent-{}.json", session_id, session_id));

            if todos_path.exists() {
                if let Ok(content) = fs::read_to_string(&todos_path) {
                    if let Ok(parsed_todos) = serde_json::from_str::<Vec<TodoItem>>(&content) {
                        todos = parsed_todos;
                    }
                }
            }
        }

        if tools.len() > MAX_TOOLS_PER_SESSION {
            tools.drain(..tools.len() - MAX_TOOLS_PER_SESSION);
        }

        // Determine session state from extracted info
        let session_state = if let Some((entry_type, subtype, stop_reason, tool_name)) = last_entry_info {
            if entry_type == "system" && subtype == "turn_duration" {
                SessionState::Completed
            } else if entry_type == "assistant" {
                if stop_reason == "tool_use" {
                    match tool_name.as_str() {
                        "Bash" => SessionState::AwaitingBash,
                        "Edit" | "Write" => SessionState::AwaitingFileChange,
                        _ => SessionState::Running,
                    }
                } else if stop_reason == "end_turn" {
                    SessionState::AwaitingInput
                } else {
                    SessionState::Running
                }
            } else if entry_type == "user" {
                SessionState::AwaitingInput
            } else {
                SessionState::Unknown
            }
        } else {
            SessionState::Unknown
        };

        Ok((tools, todos, max_context_tokens, git_branch, session_state))
    }

    fn load_opencode_projects(&self) -> Result<Vec<Project>> {
        let mut projects = Vec::new();
        let storage_dir = self.opencode_dir.join("storage");

        if !storage_dir.exists() {
            return Ok(projects);
        }

        let project_dir = storage_dir.join("project");
        let session_dir = storage_dir.join("session");
        let message_dir = storage_dir.join("message");
        let todo_dir = storage_dir.join("todo");

        if !project_dir.exists() {
            return Ok(projects);
        }

        let now = SystemTime::now();
        let session_cutoff = now - Duration::from_secs(SESSION_TTL_SECS);

        let session_map = self.build_opencode_session_map(&session_dir, session_cutoff)?;

        for entry in fs::read_dir(&project_dir)? {
            let entry = entry?;
            let path = entry.path();

            if !path.extension().map_or(false, |e| e == "json") {
                continue;
            }

            let content = match fs::read_to_string(&path) {
                Ok(c) => c,
                Err(_) => continue,
            };

            let json: Value = match serde_json::from_str(&content) {
                Ok(j) => j,
                Err(_) => continue,
            };

            let project_id = json.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let worktree = json.get("worktree").and_then(|v| v.as_str()).unwrap_or("");

            if project_id.is_empty() || worktree.is_empty() {
                continue;
            }

            let project_name = worktree.split('/').last().unwrap_or(worktree).to_string();

            // Skip empty project names
            if project_name.is_empty() {
                continue;
            }

            let session_infos = match session_map.get(project_id) {
                Some(infos) => infos,
                None => continue,
            };

            let mut sessions = Vec::new();
            for info in session_infos {
                let (tools, context_tokens) =
                    self.load_opencode_messages(&message_dir, &info.session_id)?;
                let todos = self.load_opencode_todos(&todo_dir, &info.session_id)?;
                let is_active = info.last_activity > (now - Duration::from_secs(ACTIVE_THRESHOLD_SECS));

                sessions.push(Session {
                    last_activity: info.last_activity,
                    tools_used: tools,
                    todos,
                    is_active,
                    context_tokens,
                    git_branch: None,
                    source: ProjectSource::OpenCode,
                    state: SessionState::Unknown, // OpenCode doesn't provide detailed state
                });
            }

            if !sessions.is_empty() {
                sessions.sort_by(|a, b| b.last_activity.cmp(&a.last_activity));
                projects.push(Project {
                    name: project_name,
                    path: worktree.to_string(),
                    sessions,
                });
            }
        }

        Ok(projects)
    }

    fn build_opencode_session_map(
        &self,
        session_dir: &PathBuf,
        session_cutoff: SystemTime,
    ) -> Result<HashMap<String, Vec<SessionInfo>>> {
        let mut map: HashMap<String, Vec<SessionInfo>> = HashMap::new();

        if !session_dir.exists() {
            return Ok(map);
        }

        for hash_dir in fs::read_dir(session_dir)? {
            let hash_dir = hash_dir?;
            if !hash_dir.path().is_dir() {
                continue;
            }

            for session_entry in fs::read_dir(hash_dir.path())? {
                let session_entry = session_entry?;
                let session_path = session_entry.path();

                if !session_path.extension().map_or(false, |e| e == "json") {
                    continue;
                }

                let content = match fs::read_to_string(&session_path) {
                    Ok(c) => c,
                    Err(_) => continue,
                };

                let json: Value = match serde_json::from_str(&content) {
                    Ok(j) => j,
                    Err(_) => continue,
                };

                let project_id = json
                    .get("projectID")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();

                let session_id = json
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();

                let updated_ms = json
                    .get("time")
                    .and_then(|t| t.get("updated"))
                    .and_then(|u| u.as_u64())
                    .unwrap_or(0);

                if project_id.is_empty() || session_id.is_empty() || updated_ms == 0 {
                    continue;
                }

                let last_activity = SystemTime::UNIX_EPOCH + Duration::from_millis(updated_ms);

                if last_activity < session_cutoff {
                    continue;
                }

                map.entry(project_id).or_default().push(SessionInfo {
                    session_id,
                    last_activity,
                });
            }
        }

        Ok(map)
    }

    fn load_opencode_messages(
        &self,
        message_dir: &PathBuf,
        session_id: &str,
    ) -> Result<(Vec<ToolUse>, u64)> {
        let mut tools = Vec::new();
        let mut max_tokens: u64 = 0;

        let session_msg_dir = message_dir.join(session_id);
        if !session_msg_dir.exists() {
            return Ok((tools, max_tokens));
        }

        for entry in fs::read_dir(&session_msg_dir)? {
            let entry = entry?;
            let path = entry.path();

            if !path.extension().map_or(false, |e| e == "json") {
                continue;
            }

            if let Ok(content) = fs::read_to_string(&path) {
                if let Ok(json) = serde_json::from_str::<Value>(&content) {
                    // Extract token usage from assistant messages
                    if json.get("role").and_then(|r| r.as_str()) == Some("assistant") {
                        if let Some(tokens) = json.get("tokens") {
                            let input = tokens.get("input").and_then(|v| v.as_u64()).unwrap_or(0);
                            let output = tokens.get("output").and_then(|v| v.as_u64()).unwrap_or(0);
                            let cache_read = tokens
                                .get("cache")
                                .and_then(|c| c.get("read"))
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0);
                            let total = input + output + cache_read;
                            if total > max_tokens {
                                max_tokens = total;
                            }
                        }

                        // Get agent/mode as tool info
                        let agent = json
                            .get("agent")
                            .and_then(|a| a.as_str())
                            .unwrap_or("unknown");

                        let model_id = json
                            .get("modelID")
                            .and_then(|m| m.as_str())
                            .map(|s| s.to_string());

                        tools.push(ToolUse {
                            tool_name: agent.to_string(),
                            description: model_id,
                            subagent_type: None,
                            subagent_status: None,
                            subagent_duration_ms: None,
                            subagent_tool_count: None,
                        });
                    }
                }
            }
        }

        if tools.len() > MAX_TOOLS_PER_SESSION {
            tools.drain(..tools.len() - MAX_TOOLS_PER_SESSION);
        }

        Ok((tools, max_tokens))
    }

    fn load_opencode_todos(&self, todo_dir: &PathBuf, session_id: &str) -> Result<Vec<TodoItem>> {
        let todo_path = todo_dir.join(format!("{}.json", session_id));

        if !todo_path.exists() {
            return Ok(Vec::new());
        }

        if let Ok(content) = fs::read_to_string(&todo_path) {
            if let Ok(todos) = serde_json::from_str::<Vec<Value>>(&content) {
                let items: Vec<TodoItem> = todos
                    .iter()
                    .filter_map(|t| {
                        let content = t.get("content")?.as_str()?.to_string();
                        let status = t.get("status")?.as_str()?.to_string();
                        Some(TodoItem {
                            content,
                            status,
                            active_form: None,
                        })
                    })
                    .collect();
                return Ok(items);
            }
        }

        Ok(Vec::new())
    }

    fn active_projects(&self) -> Vec<&Project> {
        self.projects.iter().filter(|p| p.is_active()).collect()
    }

    fn stats(&self) -> (usize, usize, usize) {
        let active_sessions = self
            .projects
            .iter()
            .flat_map(|p| &p.sessions)
            .filter(|s| s.is_active)
            .count();

        let total_tools: usize = self
            .projects
            .iter()
            .flat_map(|p| &p.sessions)
            .map(|s| s.tools_used.len())
            .sum();

        let active_projects = self.active_projects().len();

        (active_sessions, total_tools, active_projects)
    }

    fn is_alert(&self, project_name: &str) -> bool {
        self.alert_projects.contains(&project_name.to_string())
    }

    fn toggle_project_expansion(&mut self, project_name: &str) {
        if self.expanded_projects.contains(project_name) {
            self.expanded_projects.remove(project_name);
        } else {
            self.expanded_projects.insert(project_name.to_string());
        }
    }

    fn is_project_expanded(&self, project_name: &str) -> bool {
        self.expanded_projects.contains(project_name)
    }

    fn select_next_project(&mut self) {
        if !self.projects.is_empty() {
            self.selected_project_index = (self.selected_project_index + 1).min(self.projects.len() - 1);
        }
    }

    fn select_prev_project(&mut self) {
        self.selected_project_index = self.selected_project_index.saturating_sub(1);
    }

    fn toggle_selected_project_expansion(&mut self) {
        if let Some(project) = self.projects.get(self.selected_project_index) {
            let name = project.name.clone();
            self.toggle_project_expansion(&name);
        }
    }

    fn ensure_selected_visible(&mut self) {
        // Clamp selected index to valid range after project list changes
        if !self.projects.is_empty() {
            self.selected_project_index = self.selected_project_index.min(self.projects.len() - 1);
        } else {
            self.selected_project_index = 0;
        }
    }

    /// Adjust scroll offset to keep selected project visible
    fn adjust_scroll_for_selection(&mut self, visible_height: usize) {
        if self.projects.is_empty() {
            return;
        }

        // Calculate cumulative heights to find selected project's position
        let mut cumulative_height = 0usize;
        let mut selected_start = 0usize;
        let mut selected_height = 3usize; // Default collapsed height

        for (i, project) in self.projects.iter().enumerate() {
            let card_height = if self.is_project_expanded(&project.name) { 6 } else { 3 };
            if i == self.selected_project_index {
                selected_start = cumulative_height;
                selected_height = card_height;
                break;
            }
            cumulative_height += card_height;
        }

        let selected_end = selected_start + selected_height;

        // Adjust scroll to keep selection visible
        if selected_start < self.scroll_offset {
            self.scroll_offset = selected_start;
        } else if selected_end > self.scroll_offset + visible_height {
            self.scroll_offset = selected_end.saturating_sub(visible_height);
        }
    }

    fn toggle_cwd_filter(&mut self) {
        self.filter_cwd = !self.filter_cwd;
        self.scroll_offset = 0;
        self.selected_project_index = 0;
    }

    fn toggle_compact_mode(&mut self) {
        self.compact_mode = !self.compact_mode;
    }
}

/// Format seconds as relative time (now, 5s, 3m, 2h)
fn format_time_ago(secs: u64) -> String {
    match secs {
        s if s < 5 => "now".to_string(),
        s if s < 60 => format!("{}s", s),
        s if s < 3600 => format!("{}m", s / 60),
        s => format!("{}h", s / 3600),
    }
}

/// Calculate priority for sorting (higher = more urgent, needs attention first)
/// Priority order: AwaitingInput > AwaitingBash/FileChange > Running > Completed
fn calculate_priority(state: &SessionState, is_active: bool, wait_secs: u64) -> u64 {
    let base_priority = if is_active {
        50 // Running actively - medium priority, let it work
    } else {
        match state {
            SessionState::AwaitingInput => 100,  // Needs user input - highest priority
            SessionState::AwaitingBash | SessionState::AwaitingFileChange => 80, // Needs approval
            SessionState::Running => 50,
            SessionState::Completed => 10,
            SessionState::Unknown => 5,
        }
    };

    // Add wait time bonus for waiting states (longer wait = higher priority)
    if !is_active && matches!(state, SessionState::AwaitingInput | SessionState::AwaitingBash | SessionState::AwaitingFileChange) {
        base_priority + wait_secs.min(1000) // Cap bonus, but prioritize longer waits
    } else {
        base_priority
    }
}

/// Format milliseconds as duration (5s, 3m20s)
fn format_duration_ms(ms: u64) -> String {
    let secs = ms / 1000;
    if secs >= 60 {
        format!("{}m{}s", secs / 60, secs % 60)
    } else {
        format!("{}s", secs)
    }
}

/// Merge project into map: if key exists, extend sessions; otherwise insert new project
fn merge_project(projects_map: &mut HashMap<String, Project>, key: String, project: Project) {
    if let Some(existing) = projects_map.get_mut(&key) {
        existing.sessions.extend(project.sessions);
    } else {
        projects_map.insert(key, project);
    }
}

fn column_count(width: u16) -> usize {
    match width {
        w if w >= 180 => 3,
        w if w >= 120 => 2,
        _ => 1,
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let char_count = s.chars().count();
    if char_count > max_chars {
        let truncated: String = s.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{}...", truncated)
    } else {
        s.to_string()
    }
}

fn ui(f: &mut Frame, app: &App) {
    let area = f.area();

    // Compact mode: header + summary only
    if app.compact_mode || area.height <= 5 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1), // Header
                Constraint::Min(1),    // Summary
            ])
            .split(area);

        render_header_minimal(f, app, chunks[0]);
        render_project_summary(f, app, chunks[1]);
        return;
    }

    // Normal mode with summary
    let summary_height = calculate_summary_height(app, area.width);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),              // Header
            Constraint::Length(summary_height), // Project summary
            Constraint::Min(5),                 // Tree view
            Constraint::Length(1),              // Footer
        ])
        .split(area);

    render_header_minimal(f, app, chunks[0]);
    render_project_summary(f, app, chunks[1]);
    render_tree_view(f, app, chunks[2]);
    render_footer(f, app, chunks[3]);
}

fn calculate_summary_height(app: &App, width: u16) -> u16 {
    // Count only recent projects (active within threshold)
    let recent_count = app
        .projects
        .iter()
        .filter(|p| p.seconds_since_activity().map_or(false, |s| s < RECENT_THRESHOLD_SECS))
        .count();

    if recent_count == 0 {
        return 1;
    }

    // Calculate how many items fit per row
    // Each item: "ProjectName:X " where X is status icon (roughly 15-25 chars per item)
    let avg_item_width = 20;
    let items_per_row = (width as usize / avg_item_width).max(1);
    let rows = (recent_count + items_per_row - 1) / items_per_row;

    // Limit to 3 rows max for summary
    (rows as u16).min(3).max(1)
}

/// Get status icon and color based on session state and activity
fn get_status_icon(state: &SessionState, is_active: bool) -> (&'static str, Color) {
    if is_active {
        return ("●", colors::SUCCESS);
    }
    match state {
        SessionState::Completed => ("✓", colors::SUCCESS),
        SessionState::AwaitingBash => ("○", colors::WARNING),
        SessionState::AwaitingFileChange => ("○", colors::WARNING),
        SessionState::AwaitingInput => ("!", colors::ALERT),
        SessionState::Running => ("●", colors::PRIMARY),
        SessionState::Unknown => ("?", colors::MUTED),
    }
}

fn render_project_summary(f: &mut Frame, app: &App, area: Rect) {
    // Filter to only recent projects
    let recent_projects: Vec<_> = app
        .projects
        .iter()
        .filter(|p| p.seconds_since_activity().map_or(false, |s| s < RECENT_THRESHOLD_SECS))
        .collect();

    if recent_projects.is_empty() {
        let msg = Paragraph::new(Span::styled(
            " No recent activity",
            Style::default().fg(colors::MUTED),
        ));
        f.render_widget(msg, area);
        return;
    }

    // Build compact summary: "ProjectA ● | ProjectB ○"
    let mut spans: Vec<Span> = Vec::new();

    for (i, project) in recent_projects.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" | ", Style::default().fg(colors::MUTED)));
        }

        let session_state = project.session_state();
        let is_active = project.is_active();
        let (status_icon, status_color) = get_status_icon(session_state, is_active);

        // Truncate project name if too long
        let name = if project.name.len() > 10 {
            format!("{}…", &project.name[..9])
        } else {
            project.name.clone()
        };

        spans.push(Span::styled(
            format!("{} ", name),
            Style::default().fg(Color::White),
        ));
        spans.push(Span::styled(
            status_icon,
            Style::default().fg(status_color),
        ));
    }

    let paragraph = Paragraph::new(Line::from(spans));
    f.render_widget(paragraph, area);
}

fn render_header_minimal(f: &mut Frame, app: &App, area: Rect) {
    let (_, _, active_projects) = app.stats();

    // Count and get max wait time for each category
    let mut input_waiting: Vec<&Project> = Vec::new();
    let mut approval_waiting: Vec<&Project> = Vec::new();

    for p in &app.projects {
        if p.is_active() {
            continue;
        }
        match p.session_state() {
            SessionState::AwaitingInput => input_waiting.push(p),
            SessionState::AwaitingBash | SessionState::AwaitingFileChange => approval_waiting.push(p),
            _ => {}
        }
    }

    // Get max wait time for input waiting (most urgent)
    let max_input_wait = input_waiting
        .iter()
        .filter_map(|p| p.seconds_since_activity())
        .max();

    let mut spans = vec![Span::styled(" ", Style::default())];

    // Input waiting (highest priority - RED)
    if !input_waiting.is_empty() {
        let wait_str = max_input_wait
            .map(|secs| {
                if secs < 60 { format!(" {}秒", secs) }
                else if secs < 3600 { format!(" {}分", secs / 60) }
                else { format!(" {}時間", secs / 3600) }
            })
            .unwrap_or_default();
        spans.push(Span::styled(
            format!(" ⏹ {} 入力待ち{} ", input_waiting.len(), wait_str),
            Style::default().fg(Color::White).bg(Color::Red),
        ));
        spans.push(Span::styled(" ", Style::default()));
    }

    // Approval waiting (medium priority - YELLOW)
    if !approval_waiting.is_empty() {
        spans.push(Span::styled(
            format!(" ⏸ {} 承認待ち ", approval_waiting.len()),
            Style::default().fg(Color::Black).bg(Color::Yellow),
        ));
        spans.push(Span::styled(" ", Style::default()));
    }

    // Active count (low priority - GREEN)
    if active_projects > 0 {
        spans.push(Span::styled(
            format!(" ● {} 実行中 ", active_projects),
            Style::default().fg(Color::Black).bg(Color::Green),
        ));
    }

    // If nothing active or waiting
    if input_waiting.is_empty() && approval_waiting.is_empty() && active_projects == 0 {
        spans.push(Span::styled(
            " アイドル ",
            Style::default().fg(Color::DarkGray),
        ));
    }

    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_tree_view(f: &mut Frame, app: &App, area: Rect) {
    if app.projects.is_empty() {
        let msg = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled(
                "No sessions (within 1 hour)",
                Style::default().fg(Color::DarkGray).italic(),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "Start Claude Code in another terminal",
                Style::default().fg(Color::DarkGray),
            )),
        ])
        .alignment(Alignment::Center);
        f.render_widget(msg, area);
        return;
    }

    // Determine column count based on width
    let cols = column_count(area.width);

    if cols == 1 {
        render_single_column(f, app, area);
    } else {
        render_multi_column(f, app, area, cols);
    }
}

/// Calculate the height of a project card
fn calculate_project_card_height(project: &Project, app: &App) -> u16 {
    if !app.is_project_expanded(&project.name) {
        return 3; // Collapsed: border top + header line + border bottom
    }

    let mut height = 3u16; // Border top + info line + border bottom

    // Status line if idle
    let is_idle = !project.is_active()
        && project.seconds_since_activity().map_or(false, |s| s > ACTIVE_THRESHOLD_SECS);
    if is_idle {
        height += 1;
    }

    // TODOs
    let todos = collect_unique_todos(project);
    if !todos.is_empty() {
        height += 1 + todos.len().min(5) as u16; // Header + items (max 5)
    }

    // Tools
    let tools = collect_unique_tools(project);
    let tool_groups = group_tools_by_task(&tools);
    for (task, group_tools) in &tool_groups {
        if task.is_some() {
            height += 2; // Agent header + description
            height += group_tools.len().min(4) as u16;
        } else {
            height += group_tools.len().min(5) as u16;
        }
    }

    height.max(4) // Minimum height
}

/// Render a project as a bordered card
fn render_project_card(f: &mut Frame, project: &Project, app: &App, area: Rect, is_selected: bool) {
    let session_state = project.session_state();
    let is_active = project.is_active();
    let (status_icon, status_color) = get_status_icon(session_state, is_active);
    let is_alert = app.is_alert(&project.name);

    // Determine border color (selection takes priority for visibility)
    let border_color = if is_selected {
        colors::PRIMARY
    } else if is_alert || (matches!(session_state, SessionState::AwaitingInput) && !is_active) {
        colors::ALERT
    } else if is_active {
        colors::SUCCESS
    } else {
        colors::MUTED
    };

    // Build title: simplified format "▼ ProjectName ●"
    let expand_icon = if app.is_project_expanded(&project.name) { "▼" } else { "▶" };
    let title = format!(" {} {} {} ", expand_icon, project.name, status_icon);

    let block = Block::default()
        .title(Span::styled(title, Style::default().fg(status_color).bold()))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color));

    if !app.is_project_expanded(&project.name) {
        // Collapsed: just show the block with info line
        let inner = block.inner(area);
        f.render_widget(block, area);

        // Show compact info in the card
        let info_line = build_project_info_line(project);
        let paragraph = Paragraph::new(info_line);
        f.render_widget(paragraph, inner);
    } else {
        // Expanded: show full content
        let inner = block.inner(area);
        f.render_widget(block, area);

        let mut lines = Vec::new();

        // Info line (branch, context, todos)
        lines.push(build_project_info_line(project));

        // Render expanded content
        render_project_content(&mut lines, project, app, inner.width);

        let paragraph = Paragraph::new(lines);
        f.render_widget(paragraph, inner);
    }
}

/// Build compact info line for project
fn build_project_info_line(project: &Project) -> Line<'static> {
    let mut spans = Vec::new();

    // Source icons
    if project.has_source(&ProjectSource::ClaudeCode) {
        spans.push(Span::styled("🤖", Style::default()));
    }
    if project.has_source(&ProjectSource::OpenCode) {
        spans.push(Span::styled("🔓", Style::default()));
    }

    // Git branch
    if let Some(branch) = project.git_branch() {
        spans.push(Span::styled(
            format!(" 🌿{}", truncate_str(branch, 10)),
            Style::default().fg(colors::SUCCESS),
        ));
    }

    // Time ago
    spans.push(Span::styled(
        format!(" {}", project.time_ago()),
        Style::default().fg(colors::MUTED),
    ));

    // Context
    let context_str = project.context_display();
    if !context_str.is_empty() {
        let ctx_color = if project.context_used() > 150_000 {
            colors::ALERT
        } else if project.context_used() > 100_000 {
            colors::WARNING
        } else {
            colors::MUTED
        };
        spans.push(Span::styled(
            format!(" 📊{}", context_str),
            Style::default().fg(ctx_color),
        ));
    }

    // Todo stats
    let (completed, pending) = project.todo_stats();
    if completed > 0 || pending > 0 {
        spans.push(Span::styled(
            format!(" ✓{} ○{}", completed, pending),
            Style::default().fg(colors::MUTED),
        ));
    }

    Line::from(spans)
}

/// Render expanded project content (TODOs, tools, etc.) with tree structure
fn render_project_content(lines: &mut Vec<Line<'static>>, project: &Project, _app: &App, width: u16) {
    let all_todos = collect_unique_todos(project);
    let all_tools = collect_unique_tools(project);
    let tool_groups = group_tools_by_task(&all_tools);

    let has_todos = !all_todos.is_empty();
    let has_tools = !tool_groups.is_empty();

    // TODOs section
    if has_todos {
        let branch = if has_tools { "├─" } else { "└─" };
        lines.push(Line::from(vec![
            Span::styled(branch, Style::default().fg(colors::MUTED)),
            Span::styled(" 📋 TODOs", Style::default().fg(colors::PRIMARY).bold()),
        ]));

        let todo_count = all_todos.len().min(5);
        for (i, todo) in all_todos.iter().take(5).enumerate() {
            let is_last_todo = i == todo_count - 1;
            let prefix = if has_tools { "│  " } else { "   " };
            let branch = if is_last_todo { "└─" } else { "├─" };

            let (icon, color) = match todo.status.as_str() {
                "completed" => ("✓", colors::SUCCESS),
                "in_progress" => ("▶", colors::WARNING),
                _ => ("○", colors::MUTED),
            };

            let text = if todo.status == "in_progress" {
                todo.active_form.as_ref().unwrap_or(&todo.content)
            } else {
                &todo.content
            };

            lines.push(Line::from(vec![
                Span::styled(prefix, Style::default().fg(colors::MUTED)),
                Span::styled(branch, Style::default().fg(colors::MUTED)),
                Span::styled(format!(" {} ", icon), Style::default().fg(color)),
                Span::styled(
                    truncate_str(text, width.saturating_sub(10) as usize),
                    if todo.status == "in_progress" {
                        Style::default().fg(Color::White).bold()
                    } else if todo.status == "completed" {
                        Style::default().fg(colors::MUTED)
                    } else {
                        Style::default().fg(Color::Gray)
                    },
                ),
            ]));
        }
    }

    // Tools section
    let group_count = tool_groups.len();
    for (group_idx, (task, tools)) in tool_groups.iter().enumerate() {
        let is_last_group = group_idx == group_count - 1;
        let group_branch = if is_last_group { "└─" } else { "├─" };
        let child_prefix = if is_last_group { "   " } else { "│  " };

        if let Some(task_tool) = task {
            let agent_type = task_tool.subagent_type.as_deref().unwrap_or("Agent").to_string();
            let (status_icon, status_color) = match task_tool.subagent_status.as_deref() {
                Some("completed") => ("✓", colors::SUCCESS),
                Some("running") => ("⟳", colors::WARNING),
                _ => ("?", colors::MUTED),
            };

            let mut stats = Vec::new();
            if let Some(duration) = task_tool.subagent_duration_ms {
                stats.push(format_duration_ms(duration));
            }
            if let Some(count) = task_tool.subagent_tool_count {
                stats.push(format!("{}t", count));
            }
            let stats_str = if stats.is_empty() {
                String::new()
            } else {
                format!(" ({})", stats.join(","))
            };

            lines.push(Line::from(vec![
                Span::styled(group_branch, Style::default().fg(colors::MUTED)),
                Span::styled(" 🤖 ", Style::default()),
                Span::styled(status_icon, Style::default().fg(status_color)),
                Span::styled(format!(" {}", agent_type), Style::default().fg(colors::SECONDARY).bold()),
                Span::styled(stats_str, Style::default().fg(colors::MUTED)),
            ]));

            // Sub-tools under agent
            let tool_count = tools.len().min(4);
            for (i, tool) in tools.iter().take(4).enumerate() {
                let is_last_tool = i == tool_count - 1;
                let tool_branch = if is_last_tool { "└─" } else { "├─" };
                let tool_color = get_tool_color(&tool.tool_name);

                lines.push(Line::from(vec![
                    Span::styled(child_prefix, Style::default().fg(colors::MUTED)),
                    Span::styled(tool_branch, Style::default().fg(colors::MUTED)),
                    Span::styled(format!(" {}", tool.tool_name), Style::default().fg(tool_color)),
                ]));
            }
        } else {
            // Non-agent tools
            let tool_count = tools.len().min(5);
            for (i, tool) in tools.iter().take(5).enumerate() {
                let is_last_tool = i == tool_count - 1 && is_last_group;
                let tool_branch = if is_last_tool { "└─" } else { "├─" };
                let tool_color = get_tool_color(&tool.tool_name);
                let desc = tool.description.as_ref()
                    .map(|d| truncate_str(d, width.saturating_sub(14) as usize))
                    .unwrap_or_default();

                lines.push(Line::from(vec![
                    Span::styled(tool_branch, Style::default().fg(colors::MUTED)),
                    Span::styled(format!(" {:8}", tool.tool_name), Style::default().fg(tool_color)),
                    Span::styled(desc, Style::default().fg(colors::MUTED)),
                ]));
            }
        }
    }
}

fn render_single_column(f: &mut Frame, app: &App, inner: Rect) {
    // Calculate heights for each project card
    let mut y_offset = 0u16;
    let scroll_offset = app.scroll_offset as u16;

    for (index, project) in app.projects.iter().enumerate() {
        // Calculate card height
        let card_height = calculate_project_card_height(project, app);

        // Skip if above visible area
        if y_offset + card_height <= scroll_offset {
            y_offset += card_height;
            continue;
        }

        // Stop if below visible area
        if y_offset >= scroll_offset + inner.height {
            break;
        }

        // Calculate visible portion of this card
        let visible_y = y_offset.saturating_sub(scroll_offset);
        let card_area = Rect {
            x: inner.x,
            y: inner.y + visible_y,
            width: inner.width,
            height: card_height.min(inner.height - visible_y),
        };

        let is_selected = index == app.selected_project_index;
        render_project_card(f, project, app, card_area, is_selected);
        y_offset += card_height;
    }
}

fn render_multi_column(f: &mut Frame, app: &App, inner: Rect, cols: usize) {
    // Create column layout
    let constraints: Vec<Constraint> = (0..cols)
        .map(|_| Constraint::Percentage((100 / cols) as u16))
        .collect();

    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(constraints)
        .split(inner);

    // Distribute projects across columns
    let projects_per_col = (app.projects.len() + cols - 1) / cols;

    for (col_idx, col_area) in columns.iter().enumerate() {
        let start_idx = col_idx * projects_per_col;
        let end_idx = (start_idx + projects_per_col).min(app.projects.len());

        if start_idx >= app.projects.len() {
            continue;
        }

        let col_projects = &app.projects[start_idx..end_idx];
        let mut y_offset = 0u16;

        for (local_idx, project) in col_projects.iter().enumerate() {
            let global_idx = start_idx + local_idx;
            let card_height = calculate_project_card_height(project, app);

            if y_offset + card_height > col_area.height {
                break;
            }

            let card_area = Rect {
                x: col_area.x,
                y: col_area.y + y_offset,
                width: col_area.width,
                height: card_height,
            };

            let is_selected = global_idx == app.selected_project_index;
            render_project_card(f, project, app, card_area, is_selected);
            y_offset += card_height;
        }
    }
}

fn get_tool_color(tool_name: &str) -> Color {
    match tool_name {
        "Task" => colors::SECONDARY,
        "Bash" | "Write" | "Edit" => colors::WARNING,
        _ => colors::MUTED,
    }
}

/// Collect unique TODOs from project sessions
fn collect_unique_todos(project: &Project) -> Vec<&TodoItem> {
    let mut todos = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for session in &project.sessions {
        for todo in &session.todos {
            if seen.insert(&todo.content) {
                todos.push(todo);
            }
        }
    }
    todos
}

/// Collect unique tools from project sessions (max 15)
fn collect_unique_tools(project: &Project) -> Vec<&ToolUse> {
    let mut tools = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for session in &project.sessions {
        for tool in session.tools_used.iter().rev() {
            let key = (tool.tool_name.clone(), tool.description.clone().unwrap_or_default());
            if seen.insert(key) {
                tools.push(tool);
                if tools.len() >= 15 {
                    return tools;
                }
            }
        }
    }
    tools
}

/// Group tools by Task calls
fn group_tools_by_task<'a>(tools: &[&'a ToolUse]) -> Vec<(Option<&'a ToolUse>, Vec<&'a ToolUse>)> {
    let mut groups = Vec::new();
    let mut current_group: Vec<&ToolUse> = Vec::new();
    let mut current_task: Option<&ToolUse> = None;

    for tool in tools {
        if tool.tool_name == "Task" {
            if !current_group.is_empty() || current_task.is_some() {
                groups.push((current_task, current_group));
                current_group = Vec::new();
            }
            current_task = Some(*tool);
        } else {
            current_group.push(*tool);
        }
    }
    if !current_group.is_empty() || current_task.is_some() {
        groups.push((current_task, current_group));
    }
    groups
}

fn render_footer(f: &mut Frame, app: &App, area: Rect) {
    let cwd_icon = if app.filter_cwd { "✓" } else { " " };
    let compact_icon = if app.compact_mode { "✓" } else { " " };

    let help_spans = vec![
        Span::styled(" j/k", Style::default().fg(colors::WARNING)),
        Span::styled(" nav ", Style::default().fg(colors::MUTED)),
        Span::styled("⏎", Style::default().fg(colors::WARNING)),
        Span::styled(" toggle ", Style::default().fg(colors::MUTED)),
        Span::styled(format!("c[{}]", cwd_icon), Style::default().fg(colors::WARNING)),
        Span::styled("cwd ", Style::default().fg(colors::MUTED)),
        Span::styled(format!("v[{}]", compact_icon), Style::default().fg(colors::WARNING)),
        Span::styled("compact ", Style::default().fg(colors::MUTED)),
        Span::styled("q", Style::default().fg(colors::WARNING)),
        Span::styled(" quit", Style::default().fg(colors::MUTED)),
    ];

    f.render_widget(Paragraph::new(Line::from(help_spans)), area);
}

fn main() -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new()?;
    app.refresh()?;

    let (tx, rx) = mpsc::channel();
    let claude_projects_dir = app.claude_dir.join("projects");
    let opencode_storage_dir = app.opencode_dir.join("storage");

    let mut watcher = RecommendedWatcher::new(
        move |res: Result<notify::Event, notify::Error>| {
            if let Ok(_event) = res {
                let _ = tx.send(());
            }
        },
        Config::default(),
    )?;

    if claude_projects_dir.exists() {
        watcher.watch(&claude_projects_dir, RecursiveMode::Recursive)?;
    }

    if opencode_storage_dir.exists() {
        watcher.watch(&opencode_storage_dir, RecursiveMode::Recursive)?;
    }

    loop {
        if app.should_auto_refresh() {
            app.refresh()?;
        }

        if rx.try_recv().is_ok() {
            app.refresh()?;
        }

        terminal.draw(|f| ui(f, &app))?;

        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    match key.code {
                        KeyCode::Char('q') => break,
                        KeyCode::Char('r') => app.refresh()?,
                        KeyCode::Char('j') | KeyCode::Down => {
                            app.select_next_project();
                            app.adjust_scroll_for_selection(20);
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            app.select_prev_project();
                            app.adjust_scroll_for_selection(20);
                        }
                        KeyCode::Char('d') => app.scroll_down(10, 500, 20),
                        KeyCode::Char('u') => app.scroll_up(10),
                        KeyCode::Char('g') => {
                            app.scroll_offset = 0;
                            app.selected_project_index = 0;
                        }
                        KeyCode::Char('G') => {
                            app.scroll_down(500, 500, 20);
                            if !app.projects.is_empty() {
                                app.selected_project_index = app.projects.len() - 1;
                            }
                        }
                        KeyCode::Enter | KeyCode::Char(' ') => {
                            app.toggle_selected_project_expansion();
                        }
                        KeyCode::Char('e') => {
                            // Toggle expand all
                            let project_names: Vec<String> =
                                app.projects.iter().map(|p| p.name.clone()).collect();
                            for name in project_names {
                                app.toggle_project_expansion(&name);
                            }
                        }
                        KeyCode::Char('c') => {
                            app.toggle_cwd_filter();
                            app.refresh()?;
                        }
                        KeyCode::Char('v') => {
                            app.toggle_compact_mode();
                        }
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::ScrollUp => app.scroll_up(3),
                    MouseEventKind::ScrollDown => app.scroll_down(3, 500, 20),
                    _ => {}
                },
                _ => {}
            }
        }
    }

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    Ok(())
}
