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

#[derive(Debug, Clone)]
struct Project {
    name: String,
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
        match self.seconds_since_activity() {
            Some(s) if s < 5 => "now".to_string(),
            Some(s) if s < 60 => format!("{}s", s),
            Some(s) if s < 3600 => format!("{}m", s / 60),
            Some(s) => format!("{}h", s / 3600),
            None => "?".to_string(),
        }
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
        let max_context = 200_000u64; // Claude's context window
        if used == 0 {
            return String::new();
        }
        let percent = (used as f64 / max_context as f64 * 100.0) as u64;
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
    start_time: Instant,
    // UI state
    scroll_offset: usize,
    expanded_projects: HashSet<String>,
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

        Ok(Self {
            projects: Vec::new(),
            claude_dir,
            opencode_dir,
            last_refresh: Instant::now(),
            auto_refresh_interval: Duration::from_millis(300),
            start_time: Instant::now(),
            scroll_offset: 0,
            expanded_projects: HashSet::new(),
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

        Ok(())
    }

    fn should_auto_refresh(&self) -> bool {
        self.last_refresh.elapsed() >= self.auto_refresh_interval
    }

    fn uptime(&self) -> String {
        let elapsed = self.start_time.elapsed();
        let secs = elapsed.as_secs();
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        let secs = secs % 60;
        format!("{:02}:{:02}:{:02}", hours, mins, secs)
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
                    // Use project name as key to allow merging
                    let key = project_name.to_lowercase();
                    if let Some(existing) = projects_map.get_mut(&key) {
                        // Merge sessions into existing project
                        existing.sessions.extend(sessions);
                    } else {
                        let project = Project {
                            name: project_name,
                            sessions,
                        };
                        projects_map.insert(key, project);
                    }
                }
            }
        }

        // Load OpenCode projects
        if self.opencode_dir.exists() {
            if let Ok(opencode_projects) = self.load_opencode_projects() {
                for project in opencode_projects {
                    let key = project.name.to_lowercase();
                    if let Some(existing) = projects_map.get_mut(&key) {
                        // Merge sessions into existing project
                        existing.sessions.extend(project.sessions);
                    } else {
                        projects_map.insert(key, project);
                    }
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
        // Sort by activity: recently active (within 60s) first, then by recency
        // When both active or both inactive, use name as primary tiebreaker for stable ordering
        projects.sort_by(|a, b| {
            let a_secs = a.seconds_since_activity().unwrap_or(u64::MAX);
            let b_secs = b.seconds_since_activity().unwrap_or(u64::MAX);
            let a_active = a_secs < 60;
            let b_active = b_secs < 60;

            match (a_active, b_active) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                (true, true) => a.name.cmp(&b.name), // Both active: stable alphabetical order
                (false, false) => match a_secs.cmp(&b_secs) {
                    std::cmp::Ordering::Equal => a.name.cmp(&b.name),
                    other => other,
                },
            }
        });

        projects.truncate(20);
        self.projects = projects;

        for project in &self.projects {
            self.expanded_projects.insert(project.name.clone());
        }

        Ok(())
    }

    fn load_claude_sessions(&self, project_dir: &PathBuf) -> Result<Vec<Session>> {
        let mut sessions = Vec::new();
        let now = SystemTime::now();
        let one_hour_ago = now - Duration::from_secs(3600); // 1時間以内のセッションを表示

        for entry in fs::read_dir(project_dir)? {
            let entry = entry?;
            let path = entry.path();

            if path.extension().map_or(false, |e| e == "jsonl") {
                let metadata = entry.metadata()?;
                let modified = metadata.modified()?;

                if modified < one_hour_ago {
                    continue;
                }

                let (tools, todos, context_tokens, git_branch, session_state) =
                    self.parse_claude_session_log(&path)?;
                let is_active = modified > (now - Duration::from_secs(30));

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
        let mut last_entry: Option<Value> = None;

        for line in reader.lines() {
            let line = line?;
            if let Ok(json) = serde_json::from_str::<Value>(&line) {
                last_entry = Some(json.clone());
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

        if tools.len() > 50 {
            tools.drain(..tools.len() - 50);
        }

        // Determine session state from last entry
        let session_state = if let Some(entry) = last_entry {
            let entry_type = entry.get("type").and_then(|t| t.as_str()).unwrap_or("");
            let subtype = entry.get("subtype").and_then(|t| t.as_str()).unwrap_or("");

            if entry_type == "system" && subtype == "turn_duration" {
                SessionState::Completed
            } else if entry_type == "assistant" {
                let stop_reason = entry
                    .get("message")
                    .and_then(|m| m.get("stop_reason"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("");

                // Find tool_use in content
                let tool_name = entry
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_array())
                    .and_then(|arr| {
                        arr.iter()
                            .find(|item| item.get("type").and_then(|t| t.as_str()) == Some("tool_use"))
                            .and_then(|item| item.get("name").and_then(|n| n.as_str()))
                    })
                    .unwrap_or("");

                if stop_reason == "tool_use" {
                    match tool_name {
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
        let one_hour_ago = now - Duration::from_secs(3600);

        let session_map = self.build_opencode_session_map(&session_dir, one_hour_ago)?;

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
                let is_active = info.last_activity > (now - Duration::from_secs(30));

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
                    sessions,
                });
            }
        }

        Ok(projects)
    }

    fn build_opencode_session_map(
        &self,
        session_dir: &PathBuf,
        one_hour_ago: SystemTime,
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

                if last_activity < one_hour_ago {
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

        // Keep only last 50 tools
        if tools.len() > 50 {
            tools.drain(..tools.len() - 50);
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
}

fn column_count(width: u16) -> usize {
    match width {
        w if w >= 180 => 3,
        w if w >= 120 => 2,
        _ => 1,
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() > max_chars {
        format!(
            "{}...",
            chars[..max_chars.saturating_sub(3)]
                .iter()
                .collect::<String>()
        )
    } else {
        s.to_string()
    }
}

fn ui(f: &mut Frame, app: &App) {
    let area = f.area();
    let summary_height = calculate_summary_height(app, area.width);

    // Compact mode: only show summary when height is very small
    if area.height <= 5 {
        render_project_summary(f, app, area);
        return;
    }

    // Normal mode with summary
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
    // Count only recent projects (active within 5 minutes)
    let recent_count = app
        .projects
        .iter()
        .filter(|p| p.seconds_since_activity().map_or(false, |s| s < 300))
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

fn agent_emoji(agent_type: &str) -> &'static str {
    match agent_type {
        "Explore" => "🔍",
        "Plan" => "📝",
        "Bash" => "💻",
        "general-purpose" => "🤖",
        "code-simplifier" => "✨",
        "claude-code-guide" => "📚",
        "statusline-setup" => "⚙️",
        _ => "🤖",
    }
}

fn render_project_summary(f: &mut Frame, app: &App, area: Rect) {
    // Filter to only recent projects (active within 5 minutes)
    let recent_projects: Vec<_> = app
        .projects
        .iter()
        .filter(|p| p.seconds_since_activity().map_or(false, |s| s < 300))
        .collect();

    if recent_projects.is_empty() {
        let msg = Paragraph::new(Span::styled(
            " No recent activity",
            Style::default().fg(Color::DarkGray),
        ));
        f.render_widget(msg, area);
        return;
    }

    // Build project tiles
    let mut tiles: Vec<(String, Color)> = Vec::new();

    for project in recent_projects {
        let session_state = project.session_state();
        let is_active = project.is_active();
        let running_agents = project.running_agents();

        // Determine status icon and color
        let (icon, color) = if is_active {
            ("⟳", Color::Green)
        } else {
            match session_state {
                SessionState::Completed => ("✓", Color::Green),
                SessionState::AwaitingBash => ("⏸B", Color::Yellow),
                SessionState::AwaitingFileChange => ("⏸F", Color::Yellow),
                SessionState::AwaitingInput => ("⏸", Color::Yellow),
                SessionState::Running => ("⟳", Color::Cyan),
                SessionState::Unknown => ("?", Color::DarkGray),
            }
        };

        // Build agent icons string
        let agent_icons: String = running_agents
            .iter()
            .map(|a| agent_emoji(a))
            .collect::<Vec<_>>()
            .join("");

        // Truncate project name if too long
        let name = if project.name.len() > 15 {
            format!("{}…", &project.name[..14])
        } else {
            project.name.clone()
        };

        let display = if agent_icons.is_empty() {
            format!("{}:{}", name, icon)
        } else {
            format!("{}:{}{}", name, icon, agent_icons)
        };

        tiles.push((display, color));
    }

    // Calculate items per row
    let avg_item_width = 20;
    let items_per_row = (area.width as usize / avg_item_width).max(1);

    // Build lines
    let mut lines: Vec<Line> = Vec::new();

    for chunk in tiles.chunks(items_per_row) {
        let mut spans = Vec::new();
        for (i, (text, color)) in chunk.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled(" │ ", Style::default().fg(Color::DarkGray)));
            }
            spans.push(Span::styled(format!(" {} ", text), Style::default().fg(*color)));
        }
        lines.push(Line::from(spans));
    }

    let paragraph = Paragraph::new(lines);
    f.render_widget(paragraph, area);
}

fn render_header_minimal(f: &mut Frame, app: &App, area: Rect) {
    let (_, _, active_projects) = app.stats();

    let header = Line::from(vec![
        Span::styled(
            " 🔭 aiwatch ",
            Style::default().fg(Color::Cyan).bold(),
        ),
        Span::styled("│", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!(" ● {} active ", active_projects),
            if active_projects > 0 {
                Style::default().fg(Color::Green)
            } else {
                Style::default().fg(Color::DarkGray)
            },
        ),
        Span::styled("│", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!(" ⏱ {} ", app.uptime()),
            Style::default().fg(Color::DarkGray),
        ),
    ]);

    f.render_widget(Paragraph::new(header), area);
}

fn render_tree_view(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .title(Span::styled(" Projects ", Style::default().fg(Color::Cyan)))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));

    let inner = block.inner(area);
    f.render_widget(block, area);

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
        f.render_widget(msg, inner);
        return;
    }

    // Determine column count based on width
    let cols = column_count(inner.width);

    if cols == 1 {
        // Single column mode - original behavior
        render_single_column(f, app, inner);
    } else {
        // Multi-column mode
        render_multi_column(f, app, inner, cols);
    }
}

fn render_single_column(f: &mut Frame, app: &App, inner: Rect) {
    let mut lines = Vec::new();

    for (proj_idx, project) in app.projects.iter().enumerate() {
        let is_last_project = proj_idx == app.projects.len() - 1;
        render_project_lines(&mut lines, project, app, inner.width, is_last_project);
    }

    // Apply scroll offset
    let visible_height = inner.height as usize;
    let total_lines = lines.len();

    // Add scroll indicator if needed
    if total_lines > visible_height {
        let scroll_info = format!(
            " [{}/{}] ",
            app.scroll_offset + 1,
            total_lines.saturating_sub(visible_height) + 1
        );
        lines.insert(
            0,
            Line::from(vec![
                Span::styled("↑↓ scroll", Style::default().fg(Color::DarkGray)),
                Span::styled(scroll_info, Style::default().fg(Color::Cyan)),
            ]),
        );
    }

    // Slice lines based on scroll offset
    let start = app.scroll_offset.min(lines.len());
    let end = (start + visible_height).min(lines.len());
    let visible_lines: Vec<Line> = lines[start..end].to_vec();

    let paragraph = Paragraph::new(visible_lines);
    f.render_widget(paragraph, inner);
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
        let mut lines = Vec::new();

        for (proj_idx, project) in col_projects.iter().enumerate() {
            let is_last_project = proj_idx == col_projects.len() - 1;
            render_project_lines(&mut lines, project, app, col_area.width, is_last_project);
        }

        // Apply scroll offset for this column
        let visible_height = col_area.height as usize;
        let start = app.scroll_offset.min(lines.len());
        let end = (start + visible_height).min(lines.len());
        let visible_lines: Vec<Line> = lines[start..end].to_vec();

        let paragraph = Paragraph::new(visible_lines);
        f.render_widget(paragraph, *col_area);
    }
}

fn render_project_lines(lines: &mut Vec<Line<'_>>, project: &Project, app: &App, width: u16, is_last_project: bool) {
    // Status indicator and color
    let (status, status_color) = match project.seconds_since_activity() {
        Some(s) if s < 30 => ("●", Color::Green),
        Some(s) if s < 300 => ("◐", Color::Yellow),
        _ => ("○", Color::DarkGray),
    };

    // Check for waiting state based on session state
    let session_state = project.session_state();
    let is_idle = !project.is_active() && project.seconds_since_activity().map_or(false, |s| s > 30);
    let is_alert = app.is_alert(&project.name);

    // Context and todo info
    let context_str = project.context_display();
    let (completed, pending) = project.todo_stats();

    // Project header line with source icons
    let mut source_icons = String::new();
    if project.has_source(&ProjectSource::ClaudeCode) {
        source_icons.push_str("🤖");
    }
    if project.has_source(&ProjectSource::OpenCode) {
        source_icons.push_str("🔓");
    }

    let mut header_spans = vec![
        Span::styled(format!("{} ", status), Style::default().fg(status_color)),
        Span::styled(format!("{} ", source_icons), Style::default()),
        Span::styled(
            if app.is_project_expanded(&project.name) {
                "[-] "
            } else {
                "[+] "
            },
            Style::default().fg(Color::Yellow),
        ),
        Span::styled(
            project.name.clone(),
            Style::default()
                .fg(if is_alert { Color::Red } else { Color::Cyan })
                .bold(),
        ),
    ];

    // Add git branch if present
    if let Some(branch) = project.git_branch() {
        header_spans.push(Span::styled(
            format!(" 🌿 {}", branch),
            Style::default().fg(Color::Green),
        ));
    }

    header_spans.push(Span::styled(
        format!(" ({})", project.time_ago()),
        Style::default().fg(Color::DarkGray),
    ));

    // Add context info
    if !context_str.is_empty() {
        let ctx_color = if project.context_used() > 150_000 {
            Color::Red
        } else if project.context_used() > 100_000 {
            Color::Yellow
        } else {
            Color::DarkGray
        };
        header_spans.push(Span::styled(
            format!(" 📊 {}", context_str),
            Style::default().fg(ctx_color),
        ));
    }

    // Add todo stats
    if completed > 0 || pending > 0 {
        header_spans.push(Span::styled(
            format!(" ✓{} ○{}", completed, pending),
            Style::default().fg(Color::DarkGray),
        ));
    }

    lines.push(Line::from(header_spans));

    // Tree prefix for items under project
    let tree_prefix = if is_last_project { "   " } else { "│  " };

    if app.is_project_expanded(&project.name) {
        // Status indicator based on session state
        if is_idle {
            let (status_msg, status_color) = match session_state {
                SessionState::Completed => ("✓ 完了", Color::Green),
                SessionState::AwaitingBash => ("⏸ Bash承認待ち", Color::Yellow),
                SessionState::AwaitingFileChange => ("⏸ 変更承認待ち", Color::Yellow),
                SessionState::AwaitingInput => ("⏸ 入力待ち", Color::Yellow),
                SessionState::Running => ("⟳ 実行中", Color::Cyan),
                SessionState::Unknown => ("? 不明", Color::DarkGray),
            };
            lines.push(Line::from(vec![
                Span::styled(tree_prefix, Style::default().fg(Color::DarkGray)),
                Span::styled("├─ ", Style::default().fg(Color::DarkGray)),
                Span::styled(status_msg, Style::default().fg(status_color).bold()),
            ]));
        }

        // Collect all TODOs from sessions (deduplicate by content)
        let mut all_todos: Vec<&TodoItem> = Vec::new();
        let mut seen_contents: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for session in &project.sessions {
            for todo in &session.todos {
                if seen_contents.insert(&todo.content) {
                    all_todos.push(todo);
                }
            }
        }

        // Display TODOs if any exist
        if !all_todos.is_empty() {
            lines.push(Line::from(vec![
                Span::styled(tree_prefix, Style::default().fg(Color::DarkGray)),
                Span::styled("├─ ", Style::default().fg(Color::DarkGray)),
                Span::styled("📋 TODOs", Style::default().fg(Color::Cyan).bold()),
            ]));

            let todo_prefix = if is_last_project { "   " } else { "│  " };
            for (todo_idx, todo) in all_todos.iter().enumerate() {
                let is_last_todo = todo_idx == all_todos.len() - 1;
                let todo_connector = if is_last_todo { "└─" } else { "├─" };

                let (icon, color) = match todo.status.as_str() {
                    "completed" => ("✓", Color::Green),
                    "in_progress" => ("▶", Color::Yellow),
                    _ => ("○", Color::DarkGray),
                };

                // Use activeForm for in_progress, otherwise content
                let text = if todo.status == "in_progress" {
                    todo.active_form.as_ref().unwrap_or(&todo.content)
                } else {
                    &todo.content
                };

                lines.push(Line::from(vec![
                    Span::styled(todo_prefix, Style::default().fg(Color::DarkGray)),
                    Span::styled("│  ", Style::default().fg(Color::DarkGray)),
                    Span::styled(todo_connector, Style::default().fg(Color::DarkGray)),
                    Span::styled(format!(" {} ", icon), Style::default().fg(color)),
                    Span::styled(
                        truncate_str(text, width.saturating_sub(18) as usize),
                        if todo.status == "in_progress" {
                            Style::default().fg(Color::White).bold()
                        } else if todo.status == "completed" {
                            Style::default().fg(Color::DarkGray)
                        } else {
                            Style::default().fg(Color::Gray)
                        },
                    ),
                ]));
            }
        }

        // Collect tools and group by subagent (deduplicate by name+description)
        let mut all_tools: Vec<&ToolUse> = Vec::new();
        let mut seen_tools: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
        for session in &project.sessions {
            for tool in session.tools_used.iter().rev() {
                let key = (
                    tool.tool_name.clone(),
                    tool.description.clone().unwrap_or_default(),
                );
                if seen_tools.insert(key) {
                    all_tools.push(tool);
                    if all_tools.len() >= 15 {
                        break;
                    }
                }
            }
            if all_tools.len() >= 15 {
                break;
            }
        }

        // Group tools: find Task calls and their following tools
        let mut tool_groups: Vec<(Option<&ToolUse>, Vec<&ToolUse>)> = Vec::new();
        let mut current_group: Vec<&ToolUse> = Vec::new();
        let mut current_task: Option<&ToolUse> = None;

        for tool in &all_tools {
            if tool.tool_name == "Task" {
                if !current_group.is_empty() || current_task.is_some() {
                    tool_groups.push((current_task, current_group));
                    current_group = Vec::new();
                }
                current_task = Some(*tool);
            } else {
                current_group.push(*tool);
            }
        }
        if !current_group.is_empty() || current_task.is_some() {
            tool_groups.push((current_task, current_group));
        }

        // Render tool groups
        for (group_idx, (task, tools)) in tool_groups.iter().enumerate() {
            let is_last_group = group_idx == tool_groups.len() - 1;
            let group_connector = if is_last_group { "└─" } else { "├─" };

            if let Some(task_tool) = task {
                // Build agent type label
                let agent_type = task_tool
                    .subagent_type
                    .as_ref()
                    .map(|t| t.as_str())
                    .unwrap_or("Agent");

                // Build status indicator
                let (status_icon, status_color) = match task_tool.subagent_status.as_deref() {
                    Some("completed") => ("✓", Color::Green),
                    Some("running") => ("⟳", Color::Yellow),
                    Some("waiting") => ("⏸", Color::Yellow),
                    _ => ("?", Color::DarkGray),
                };

                // Build stats string
                let mut stats = Vec::new();
                if let Some(duration) = task_tool.subagent_duration_ms {
                    let secs = duration / 1000;
                    if secs >= 60 {
                        stats.push(format!("{}m{}s", secs / 60, secs % 60));
                    } else {
                        stats.push(format!("{}s", secs));
                    }
                }
                if let Some(count) = task_tool.subagent_tool_count {
                    stats.push(format!("{}tools", count));
                }
                let stats_str = if stats.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", stats.join(", "))
                };

                let desc = task_tool
                    .description
                    .as_ref()
                    .map(|d| truncate_str(d, width.saturating_sub(30) as usize))
                    .unwrap_or_default();

                lines.push(Line::from(vec![
                    Span::styled(tree_prefix, Style::default().fg(Color::DarkGray)),
                    Span::styled(group_connector, Style::default().fg(Color::DarkGray)),
                    Span::styled(" 🤖 ", Style::default()),
                    Span::styled(
                        format!("{}", status_icon),
                        Style::default().fg(status_color),
                    ),
                    Span::styled(
                        format!(" {}", agent_type),
                        Style::default().fg(Color::Magenta).bold(),
                    ),
                    Span::styled(stats_str, Style::default().fg(Color::DarkGray)),
                ]));

                // Show description on next line if exists
                if !desc.is_empty() {
                    let desc_prefix = if is_last_project { "   " } else { "│  " };
                    let desc_inner = if is_last_group { "    " } else { "│   " };
                    lines.push(Line::from(vec![
                        Span::styled(desc_prefix, Style::default().fg(Color::DarkGray)),
                        Span::styled(desc_inner, Style::default().fg(Color::DarkGray)),
                        Span::styled(
                            format!("└ {}", desc),
                            Style::default().fg(Color::Magenta),
                        ),
                    ]));
                }

                // Show tools under this agent
                let agent_prefix = if is_last_project { "   " } else { "│  " };
                let inner_prefix = if is_last_group { "    " } else { "│   " };

                for (tool_idx, tool) in tools.iter().take(4).enumerate() {
                    let is_last_tool = tool_idx == tools.len().min(4) - 1;
                    let tool_connector = if is_last_tool { "└─" } else { "├─" };

                    let tool_color = get_tool_color(&tool.tool_name);
                    let tool_desc = tool
                        .description
                        .as_ref()
                        .map(|d| truncate_str(d, width.saturating_sub(25) as usize))
                        .unwrap_or_default();

                    lines.push(Line::from(vec![
                        Span::styled(agent_prefix, Style::default().fg(Color::DarkGray)),
                        Span::styled(inner_prefix, Style::default().fg(Color::DarkGray)),
                        Span::styled(tool_connector, Style::default().fg(Color::DarkGray)),
                        Span::styled(
                            format!(" {:8}", tool.tool_name),
                            Style::default().fg(tool_color),
                        ),
                        Span::styled(tool_desc, Style::default().fg(Color::DarkGray)),
                    ]));
                }
            } else {
                // Tools not under an agent
                for (tool_idx, tool) in tools.iter().take(5).enumerate() {
                    let is_last_tool = tool_idx == tools.len().min(5) - 1 && is_last_group;
                    let tool_connector = if is_last_tool { "└─" } else { "├─" };

                    let tool_color = get_tool_color(&tool.tool_name);
                    let tool_desc = tool
                        .description
                        .as_ref()
                        .map(|d| truncate_str(d, width.saturating_sub(18) as usize))
                        .unwrap_or_default();

                    lines.push(Line::from(vec![
                        Span::styled(tree_prefix, Style::default().fg(Color::DarkGray)),
                        Span::styled(tool_connector, Style::default().fg(Color::DarkGray)),
                        Span::styled(
                            format!(" {:8}", tool.tool_name),
                            Style::default().fg(tool_color),
                        ),
                        Span::styled(tool_desc, Style::default().fg(Color::DarkGray)),
                    ]));
                }
            }
        }
    }

    // Spacing between projects
    if !is_last_project {
        lines.push(Line::from(Span::styled(
            "│",
            Style::default().fg(Color::DarkGray),
        )));
    }
}

fn get_tool_color(tool_name: &str) -> Color {
    match tool_name {
        "Task" => Color::Magenta,
        "Bash" => Color::Yellow,
        "Read" => Color::Blue,
        "Write" | "Edit" => Color::Green,
        "Grep" | "Glob" => Color::Cyan,
        "TodoWrite" => Color::LightMagenta,
        "WebFetch" | "WebSearch" => Color::LightCyan,
        _ => Color::Gray,
    }
}

fn render_footer(f: &mut Frame, _app: &App, area: Rect) {
    let help = Paragraph::new(Span::styled(
        " j/k ↑↓: Scroll │ g/G: Top/Bottom │ Enter: Toggle │ r: Refresh │ q: Quit ",
        Style::default().fg(Color::DarkGray),
    ));
    f.render_widget(help, area);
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
                Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                    KeyCode::Char('q') => break,
                    KeyCode::Char('r') => app.refresh()?,
                    KeyCode::Char('j') | KeyCode::Down => app.scroll_down(1, 500, 20),
                    KeyCode::Char('k') | KeyCode::Up => app.scroll_up(1),
                    KeyCode::Char('d') => app.scroll_down(10, 500, 20),
                    KeyCode::Char('u') => app.scroll_up(10),
                    KeyCode::Char('g') => app.scroll_offset = 0,
                    KeyCode::Char('G') => app.scroll_down(500, 500, 20),
                    KeyCode::Enter => {
                        let project_names: Vec<String> =
                            app.projects.iter().map(|p| p.name.clone()).collect();
                        for name in project_names {
                            app.toggle_project_expansion(&name);
                        }
                    }
                    _ => {}
                },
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
