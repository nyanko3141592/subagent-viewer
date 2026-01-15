use anyhow::Result;
use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState},
    Frame, Terminal,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    io::BufRead,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant, SystemTime},
};

#[derive(Debug, Clone)]
struct Project {
    name: String,
    path: String,
    sessions: Vec<Session>,
}

#[derive(Debug, Clone)]
struct Session {
    id: String,
    last_activity: SystemTime,
    tools_used: Vec<ToolUse>,
    todos: Vec<TodoItem>,
    is_active: bool,
}

#[derive(Debug, Clone)]
struct ToolUse {
    tool_name: String,
    description: Option<String>,
    timestamp: String,
    status: ToolStatus,
}

#[derive(Debug, Clone, PartialEq)]
enum ToolStatus {
    Running,
    Completed,
}

impl ToolStatus {
    fn color(&self) -> Color {
        match self {
            ToolStatus::Running => Color::Yellow,
            ToolStatus::Completed => Color::Green,
        }
    }

    fn symbol(&self) -> &str {
        match self {
            ToolStatus::Running => "⟳",
            ToolStatus::Completed => "✓",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TodoItem {
    content: String,
    status: String,
    #[serde(rename = "activeForm")]
    active_form: Option<String>,
}

struct App {
    projects: Vec<Project>,
    claude_dir: PathBuf,
    selected_project: usize,
    scroll_offset: usize,
    last_refresh: Instant,
    auto_refresh_interval: Duration,
}

impl App {
    fn new() -> Result<Self> {
        let claude_dir = dirs::home_dir()
            .ok_or_else(|| anyhow::anyhow!("Could not find home directory"))?
            .join(".claude");

        Ok(Self {
            projects: Vec::new(),
            claude_dir,
            selected_project: 0,
            scroll_offset: 0,
            last_refresh: Instant::now(),
            auto_refresh_interval: Duration::from_millis(500),
        })
    }

    fn refresh(&mut self) -> Result<()> {
        self.load_projects()?;
        self.last_refresh = Instant::now();
        Ok(())
    }

    fn should_auto_refresh(&self) -> bool {
        self.last_refresh.elapsed() >= self.auto_refresh_interval
    }

    fn load_projects(&mut self) -> Result<()> {
        let projects_dir = self.claude_dir.join("projects");
        if !projects_dir.exists() {
            return Ok(());
        }

        let mut projects_map: HashMap<String, Project> = HashMap::new();

        for entry in fs::read_dir(&projects_dir)? {
            let entry = entry?;
            let path = entry.path();

            if !path.is_dir() {
                continue;
            }

            let dir_name = path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();

            // Convert directory name back to path
            let project_path = dir_name.replace("-", "/");
            let project_name = project_path.split('/').last().unwrap_or(&dir_name).to_string();

            let sessions = self.load_sessions(&path)?;

            if !sessions.is_empty() {
                let project = Project {
                    name: project_name,
                    path: project_path,
                    sessions,
                };
                projects_map.insert(dir_name, project);
            }
        }

        // Sort by most recent activity
        let mut projects: Vec<Project> = projects_map.into_values().collect();
        projects.sort_by(|a, b| {
            let a_time = a.sessions.iter()
                .map(|s| s.last_activity)
                .max()
                .unwrap_or(SystemTime::UNIX_EPOCH);
            let b_time = b.sessions.iter()
                .map(|s| s.last_activity)
                .max()
                .unwrap_or(SystemTime::UNIX_EPOCH);
            b_time.cmp(&a_time)
        });

        // Keep only top 20 most recent
        projects.truncate(20);
        self.projects = projects;

        Ok(())
    }

    fn load_sessions(&self, project_dir: &PathBuf) -> Result<Vec<Session>> {
        let mut sessions = Vec::new();
        let now = SystemTime::now();
        let five_minutes_ago = now - Duration::from_secs(300);

        for entry in fs::read_dir(project_dir)? {
            let entry = entry?;
            let path = entry.path();

            if path.extension().map_or(false, |e| e == "jsonl") {
                let metadata = entry.metadata()?;
                let modified = metadata.modified()?;

                // Only show sessions active in last 5 minutes
                if modified < five_minutes_ago {
                    continue;
                }

                let session_id = path.file_stem()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();

                let (tools, todos) = self.parse_session_log(&path)?;

                let is_active = modified > (now - Duration::from_secs(30));

                sessions.push(Session {
                    id: session_id,
                    last_activity: modified,
                    tools_used: tools,
                    todos,
                    is_active,
                });
            }
        }

        // Sort by last activity
        sessions.sort_by(|a, b| b.last_activity.cmp(&a.last_activity));

        Ok(sessions)
    }

    fn parse_session_log(&self, path: &PathBuf) -> Result<(Vec<ToolUse>, Vec<TodoItem>)> {
        let file = fs::File::open(path)?;
        let reader = std::io::BufReader::new(file);

        let mut tools = Vec::new();
        let mut todos = Vec::new();
        let mut tool_results: HashMap<String, bool> = HashMap::new();

        for line in reader.lines() {
            let line = line?;
            if let Ok(json) = serde_json::from_str::<Value>(&line) {
                // Parse tool_use
                if let Some(message) = json.get("message") {
                    if let Some(content) = message.get("content") {
                        if let Some(arr) = content.as_array() {
                            for item in arr {
                                if item.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                                    let tool_name = item.get("name")
                                        .and_then(|n| n.as_str())
                                        .unwrap_or("Unknown")
                                        .to_string();

                                    let tool_id = item.get("id")
                                        .and_then(|id| id.as_str())
                                        .unwrap_or("")
                                        .to_string();

                                    let description = item.get("input")
                                        .and_then(|i| i.get("description"))
                                        .and_then(|d| d.as_str())
                                        .or_else(|| {
                                            item.get("input")
                                                .and_then(|i| i.get("prompt"))
                                                .and_then(|p| p.as_str())
                                        })
                                        .map(|s| s.to_string());

                                    let timestamp = json.get("timestamp")
                                        .and_then(|t| t.as_str())
                                        .unwrap_or("")
                                        .to_string();

                                    // Check if this tool has a result
                                    let status = if tool_results.contains_key(&tool_id) {
                                        ToolStatus::Completed
                                    } else {
                                        ToolStatus::Running
                                    };

                                    tools.push(ToolUse {
                                        tool_name,
                                        description,
                                        timestamp,
                                        status,
                                    });
                                }
                            }
                        }
                    }
                }

                // Track tool results
                if json.get("type").and_then(|t| t.as_str()) == Some("tool_result") {
                    if let Some(tool_use_id) = json.get("message")
                        .and_then(|m| m.get("tool_use_id"))
                        .and_then(|id| id.as_str())
                    {
                        tool_results.insert(tool_use_id.to_string(), true);
                    }
                }
            }
        }

        // Update tool statuses based on results
        for tool in &mut tools {
            tool.status = ToolStatus::Completed;
        }

        // Last few tools might still be running
        if tools.len() > 0 {
            let last_idx = tools.len() - 1;
            // If the last tool has no result yet, mark as running
            // (simplified heuristic)
        }

        // Load todos from session
        let session_id = path.file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or("");

        let todos_path = self.claude_dir
            .join("todos")
            .join(format!("{}-agent-{}.json", session_id, session_id));

        if todos_path.exists() {
            if let Ok(content) = fs::read_to_string(&todos_path) {
                if let Ok(parsed_todos) = serde_json::from_str::<Vec<TodoItem>>(&content) {
                    todos = parsed_todos;
                }
            }
        }

        // Keep only last 20 tools
        if tools.len() > 20 {
            tools = tools.split_off(tools.len() - 20);
        }

        Ok((tools, todos))
    }

    fn select_next(&mut self) {
        if !self.projects.is_empty() {
            self.selected_project = (self.selected_project + 1) % self.projects.len();
        }
    }

    fn select_prev(&mut self) {
        if !self.projects.is_empty() {
            self.selected_project = if self.selected_project == 0 {
                self.projects.len() - 1
            } else {
                self.selected_project - 1
            };
        }
    }

    fn scroll_up(&mut self) {
        if self.scroll_offset > 0 {
            self.scroll_offset -= 1;
        }
    }

    fn scroll_down(&mut self) {
        self.scroll_offset += 1;
    }
}

fn ui(f: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(35), Constraint::Percentage(65)])
        .split(f.area());

    render_projects_list(f, app, chunks[0]);
    render_session_details(f, app, chunks[1]);
}

fn render_projects_list(f: &mut Frame, app: &App, area: Rect) {
    let items: Vec<ListItem> = app.projects
        .iter()
        .enumerate()
        .map(|(i, project)| {
            let active_sessions = project.sessions.iter()
                .filter(|s| s.is_active)
                .count();

            let style = if i == app.selected_project {
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
            } else if active_sessions > 0 {
                Style::default().fg(Color::Green)
            } else {
                Style::default().fg(Color::Gray)
            };

            let indicator = if active_sessions > 0 { "●" } else { "○" };
            let session_count = if project.sessions.len() > 0 {
                format!(" ({})", project.sessions.len())
            } else {
                String::new()
            };

            let line = Line::from(vec![
                Span::styled(
                    format!("{} ", indicator),
                    if active_sessions > 0 {
                        Style::default().fg(Color::Green)
                    } else {
                        Style::default().fg(Color::DarkGray)
                    }
                ),
                Span::styled(format!("{}{}", project.name, session_count), style),
            ]);

            ListItem::new(line)
        })
        .collect();

    let title = format!(" Projects ({}) ", app.projects.len());
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));

    f.render_widget(list, area);
}

fn render_session_details(f: &mut Frame, app: &App, area: Rect) {
    if app.projects.is_empty() {
        let msg = Paragraph::new("No active sessions found.\n\nStart Claude Code in another terminal to see activity here.")
            .style(Style::default().fg(Color::DarkGray))
            .block(Block::default().borders(Borders::ALL).title(" Session Details "));
        f.render_widget(msg, area);
        return;
    }

    let project = &app.projects[app.selected_project];

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(0),
            Constraint::Length(3),
        ])
        .split(area);

    // Project header
    let header = Paragraph::new(Line::from(vec![
        Span::styled("📁 ", Style::default()),
        Span::styled(&project.path, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
    ]))
    .block(Block::default().borders(Borders::ALL));
    f.render_widget(header, chunks[0]);

    // Session content
    let content_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
        .split(chunks[1]);

    // Tools section
    render_tools(f, project, content_chunks[0]);

    // Todos section
    render_todos(f, project, content_chunks[1]);

    // Help bar
    let help = Paragraph::new(" ↑/↓: Select | j/k: Scroll | r: Refresh | q: Quit | Auto-refresh: 500ms ")
        .style(Style::default().fg(Color::DarkGray))
        .block(Block::default().borders(Borders::ALL));
    f.render_widget(help, chunks[2]);
}

fn render_tools(f: &mut Frame, project: &Project, area: Rect) {
    let mut all_tools: Vec<(&ToolUse, &str, bool)> = Vec::new();

    for session in &project.sessions {
        for tool in &session.tools_used {
            all_tools.push((tool, &session.id, session.is_active));
        }
    }

    // Sort by timestamp descending
    all_tools.sort_by(|a, b| b.0.timestamp.cmp(&a.0.timestamp));

    let items: Vec<ListItem> = all_tools
        .iter()
        .take(area.height as usize - 2)
        .map(|(tool, _session_id, is_active)| {
            let tool_color = match tool.tool_name.as_str() {
                "Task" => Color::Magenta,
                "Bash" => Color::Yellow,
                "Read" => Color::Blue,
                "Write" | "Edit" => Color::Green,
                "Grep" | "Glob" => Color::Cyan,
                "TodoWrite" => Color::LightMagenta,
                _ => Color::White,
            };

            let time = if tool.timestamp.len() >= 19 {
                &tool.timestamp[11..19]
            } else {
                ""
            };

            let desc = tool.description.as_ref()
                .map(|d| {
                    let chars: Vec<char> = d.chars().collect();
                    if chars.len() > 40 {
                        format!("{}...", chars[..37].iter().collect::<String>())
                    } else {
                        d.clone()
                    }
                })
                .unwrap_or_default();

            let active_indicator = if *is_active { "▶" } else { " " };

            let line = Line::from(vec![
                Span::styled(
                    format!("{} ", active_indicator),
                    Style::default().fg(Color::Green)
                ),
                Span::styled(
                    format!("{} ", time),
                    Style::default().fg(Color::DarkGray)
                ),
                Span::styled(
                    format!("{:12} ", tool.tool_name),
                    Style::default().fg(tool_color).add_modifier(Modifier::BOLD)
                ),
                Span::styled(desc, Style::default().fg(Color::White)),
            ]);

            ListItem::new(line)
        })
        .collect();

    let title = format!(" Recent Tools ({}) ", all_tools.len());
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title));

    f.render_widget(list, area);
}

fn render_todos(f: &mut Frame, project: &Project, area: Rect) {
    let mut all_todos: Vec<&TodoItem> = Vec::new();

    for session in &project.sessions {
        for todo in &session.todos {
            all_todos.push(todo);
        }
    }

    let items: Vec<ListItem> = all_todos
        .iter()
        .map(|todo| {
            let (symbol, color) = match todo.status.as_str() {
                "completed" => ("✓", Color::Green),
                "in_progress" => ("▶", Color::Yellow),
                _ => ("○", Color::Gray),
            };

            let content = if todo.status == "in_progress" {
                todo.active_form.as_ref().unwrap_or(&todo.content)
            } else {
                &todo.content
            };

            let line = Line::from(vec![
                Span::styled(format!(" {} ", symbol), Style::default().fg(color)),
                Span::styled(content, Style::default().fg(if todo.status == "in_progress" { Color::White } else { Color::Gray })),
            ]);

            ListItem::new(line)
        })
        .collect();

    let title = if all_todos.is_empty() {
        " Todos ".to_string()
    } else {
        let completed = all_todos.iter().filter(|t| t.status == "completed").count();
        let in_progress = all_todos.iter().filter(|t| t.status == "in_progress").count();
        format!(" Todos ({} done, {} active) ", completed, in_progress)
    };

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title));

    f.render_widget(list, area);
}

fn main() -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new()?;
    app.refresh()?;

    // Set up file watcher
    let (tx, rx) = mpsc::channel();
    let projects_dir = app.claude_dir.join("projects");

    let mut watcher = RecommendedWatcher::new(
        move |res: Result<notify::Event, notify::Error>| {
            if let Ok(_event) = res {
                let _ = tx.send(());
            }
        },
        Config::default(),
    )?;

    if projects_dir.exists() {
        watcher.watch(&projects_dir, RecursiveMode::Recursive)?;
    }

    loop {
        // Auto refresh
        if app.should_auto_refresh() {
            app.refresh()?;
        }

        // Check for file changes
        if rx.try_recv().is_ok() {
            app.refresh()?;
        }

        terminal.draw(|f| ui(f, &app))?;

        if event::poll(Duration::from_millis(50))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    match key.code {
                        KeyCode::Char('q') => break,
                        KeyCode::Up => app.select_prev(),
                        KeyCode::Down => app.select_next(),
                        KeyCode::Char('k') => app.scroll_up(),
                        KeyCode::Char('j') => app.scroll_down(),
                        KeyCode::Char('r') => app.refresh()?,
                        _ => {}
                    }
                }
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
