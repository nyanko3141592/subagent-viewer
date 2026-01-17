# Architecture

This document describes the architecture and design of aiwatch.

## Overview

aiwatch is a terminal UI application written in Rust that monitors Claude Code and OpenCode activity. It displays real-time information about projects, sessions, tools used, and todo progress in a tree-view format.

## High-Level Architecture

```
┌─────────────────────────────────────────────────────────────┐
│                        Application                           │
├─────────────────────────────────────────────────────────────┤
│  ┌──────────┐  ┌──────────────┐  ┌──────────────────────┐  │
│  │   UI     │  │   State      │  │   Data Loading       │  │
│  │ Renderer │  │  Manager     │  │   & Parsing          │  │
│  │ (ratatui)│  │              │  │                      │  │
│  └────┬─────┘  └──────┬───────┘  └──────────┬───────────┘  │
│       │                │                     │              │
│       │                │                     │              │
│       │                │                     │              │
│  ┌────▼────────────────▼────────────────────▼──────┐    │
│  │              App (main struct)                   │    │
│  │  - projects: Vec<Project>                         │    │
│  │  - scroll_offset                                  │    │
│  │  - previous_active_states (for alerts)            │    │
│  └──────────────────────────────────────────────────┘    │
│                                                             │
│  ┌──────────────────────────────────────────────────┐    │
│  │            Data Sources                          │    │
│  │  ┌────────────────┐      ┌────────────────┐     │    │
│  │  │ Claude Code    │      │   OpenCode     │     │    │
│  │  │ ~/.claude/     │      │ ~/.local/share/│     │    │
│  │  │                │      │ opencode/      │     │    │
│  │  └────────────────┘      └────────────────┘     │    │
│  └──────────────────────────────────────────────────┘    │
└─────────────────────────────────────────────────────────────┘
```

## Core Components

### 1. Application State (`App` struct)

The main application structure that holds all state:

```rust
struct App {
    projects: Vec<Project>,
    claude_dir: PathBuf,
    opencode_dir: PathBuf,
    last_refresh: Instant,
    auto_refresh_interval: Duration,
    start_time: Instant,

    // UI state
    scroll_offset: usize,

    // Alert state
    previous_active_states: HashMap<String, bool>,
    alert_projects: Vec<String>,
}
```

**Responsibilities:**
- Maintains list of monitored projects
- Tracks UI state (scroll position, selection)
- Manages alert state (projects that just became idle)
- Coordinates data loading and refresh

### 2. Data Models

#### Project (`Project` struct)

Represents a monitored project (directory/workspace):

```rust
struct Project {
    name: String,
    sessions: Vec<Session>,
}
```

**Key Methods:**
- `is_active()` - Check if project has recent activity (within 30 seconds)
- `last_tool()` - Get the most recent tool use
- `seconds_since_activity()` - Time since last tool use
- `time_ago()` - Human-readable time string
- `context_used()` / `context_display()` - Token usage metrics
- `git_branch()` - Current git branch name
- `todo_stats()` - Completed/pending todo counts
- `has_source()` - Check if project has sessions from a specific source

#### Session (`Session` struct)

Represents a single AI assistant session:

```rust
struct Session {
    last_activity: SystemTime,
    tools_used: Vec<ToolUse>,
    todos: Vec<TodoItem>,
    is_active: bool,
    context_tokens: u64,
    git_branch: Option<String>,
    source: ProjectSource,  // ClaudeCode or OpenCode
    state: SessionState,    // Completed, AwaitingBash, AwaitingInput, etc.
}

enum SessionState {
    Completed,           // Session finished normally
    AwaitingBash,        // Waiting for bash command approval
    AwaitingFileChange,  // Waiting for file change approval
    AwaitingInput,       // Waiting for user input
    Running,             // Currently executing
    Unknown,             // State could not be determined
}
```

#### ToolUse (`ToolUse` struct)

Represents a single tool invocation:

```rust
struct ToolUse {
    tool_name: String,
    description: Option<String>,

    // Subagent-specific fields
    subagent_type: Option<String>,        // e.g., "general", "explore"
    subagent_status: Option<String>,      // "running", "completed", "waiting"
    subagent_duration_ms: Option<u64>,    // Execution time
    subagent_tool_count: Option<u64>,     // Number of tools used
}
```

### 3. Data Loading

#### Claude Code Data Loading

Monitors `~/.claude/projects/` and `~/.claude/todos/`:

1. **Session Logs (JSONL files):**
   - Path: `~/.claude/projects/{project-id}/{session-id}.jsonl`
   - Contains tool_use events, token usage, git branch info
   - Parsed line-by-line for performance

2. **Todo Files:**
   - Path: `~/.claude/todos/{session-id}-agent-{session-id}.json`
   - Contains todo items with status

**Parsing Logic (`parse_claude_session_log`):**
- Extracts tool_use events with tool name, description, input
- Tracks tool IDs to match with tool_result events
- Updates subagent info (status, duration, tool count) from results
- Calculates context tokens (input + cache_read)
- Extracts git branch from session metadata

#### OpenCode Data Loading

Monitors `~/.local/share/opencode/storage/`:

1. **Project Metadata:**
   - Path: `storage/project/{id}.json`
   - Contains project name and worktree path

2. **Session Metadata:**
   - Path: `storage/session/{hash}/{id}.json`
   - Contains session timestamps and project ID reference

3. **Messages:**
   - Path: `storage/message/{session-id}/{id}.json`
   - Contains assistant messages with token usage and agent type

4. **Todos:**
   - Path: `storage/todo/{session-id}.json`
   - Contains todo items with status

**Parsing Logic:**
- Joins project, session, and todo data
- Extracts agent/mode as tool name
- Uses token information from assistant messages

### 4. File System Monitoring

Uses `notify` crate for file watching:

```rust
let mut watcher = RecommendedWatcher::new(
    move |res: Result<notify::Event, notify::Error>| {
        if let Ok(_event) = res {
            let _ = tx.send(());
        }
    },
    Config::default(),
)?;

watcher.watch(&claude_projects_dir, RecursiveMode::Recursive)?;
watcher.watch(&opencode_storage_dir, RecursiveMode::Recursive)?;
```

**Responsibilities:**
- Detects file changes in monitored directories
- Sends signal to main loop to trigger refresh
- Recursive monitoring for all subdirectories

### 5. UI Rendering (ratatui)

#### Layout Structure

**Normal Mode:**
```
┌─────────────────────────────────────┐
│  Header (1 line)                    │
├─────────────────────────────────────┤
│  Summary Bar (1-3 lines)            │
│  - Recent projects (last 5 min)     │
│  - Status + running agent emojis    │
├─────────────────────────────────────┤
│                                     │
│  Tree View (variable height)        │
│  - Multi-column (1-3 cols by width) │
│  - Project headers                  │
│  - Session state indicators         │
│  - TODO lists                       │
│  - Tool usage (grouped by subagent) │
│                                     │
├─────────────────────────────────────┤
│  Footer (1 line) - Key bindings     │
└─────────────────────────────────────┘
```

**Compact Mode (height ≤ 5):**
```
┌─────────────────────────────────────┐
│  Summary Bar only                   │
│  ProjectA:⟳🔍 │ ProjectB:✓ │ ...   │
└─────────────────────────────────────┘
```

#### Multi-Column Layout

Width-based column count:
- `< 120`: 1 column
- `120-179`: 2 columns
- `≥ 180`: 3 columns

Projects are distributed evenly across columns.

#### Tree View Rendering (Hybrid Layout)

The tree view uses a hybrid layout optimized for multi-agent monitoring:

1. **Project Card Header:** Expand icon, name, status icon
2. **Info Line:** Source icon, git branch, context %, todo stats, waiting status (collapsed view)
3. **Alert Banner:** Colored background for waiting states (expanded view)
4. **In-progress TODO:** Current task as a heading
5. **Agent Lines:** One line per agent with tree structure
6. **TODO Summary:** Horizontal layout with completed count and pending items

**Visual Hierarchy (Expanded Card):**
```
┌─ ▼ ProjectName ⏸ ─────────────┐
│ 🤖 🌿main 45% ✓2○3            │  <- Info line
│ ⚠ BASH待ち: git push [2m]    │  <- Alert banner (yellow bg)
│ ▶ Implementing feature X      │  <- In-progress TODO heading
│  ├ 📋 Plan         ✓ 25s  ... │  <- Completed agent (gray text)
│  └ 🔍 Explore      ● 30s  ... │  <- Running agent (green ●)
│ ✓3 ○Add tests ○Update docs    │  <- TODO summary (horizontal)
└───────────────────────────────┘
```

**Agent Line Format:**
```
 └ 🔍 Explore      ● 30s  Grep Glob +2
   ├─ Icon (agent type)
   ├─ Name (12 chars max)
   ├─ Status (●=running green, ✓=completed gray)
   ├─ Duration
   └─ Tool names (max 3) + extra count
```

**Collapsed Card (with waiting status):**
```
┌─ ▶ ProjectName ⏸ ─────────────┐
│ 🤖 🌿main 50% ⚠Bash待ち[2m]  │  <- Waiting info inline
└───────────────────────────────┘
```

#### Color Scheme

Tools are color-coded for quick visual scanning:

- Magenta: Task (subagents)
- Yellow: Bash
- Blue: Read
- Green: Write/Edit
- Cyan: Grep/Glob
- Light Magenta: TodoWrite
- Light Cyan: Web operations
- Gray: Other

## Data Flow

### Refresh Cycle

```
1. File change detected OR auto-refresh timer expires
   ↓
2. App::refresh() called
   ↓
3. Load projects from both data sources
   ↓
4. Sort projects by name (alphabetical)
   ↓
5. Truncate to 20 projects
   ↓
6. Check for state changes (active → idle)
   ↓
7. If state change detected:
   - Add to alert_projects
   - Ring terminal bell
   ↓
8. Update previous_active_states
   ↓
9. Render UI with new data
```

### Alert Detection

The alert system detects when projects become idle:

```rust
for project in &projects {
    let was_active = previous_active_states.get(&project.name).copied().unwrap_or(false);
    let is_active = project.is_active();

    if was_active && !is_active {
        alert_projects.push(project.name.clone());
        print!("\x07"); // Terminal bell
    }

    previous_active_states.insert(project.name.clone(), is_active);
}
```

## Performance Considerations

### Data Limits

- **Max projects:** 20 (sorted alphabetically, truncated)
- **Max tools per session:** 50 (keep last 50, discard older)
- **Max tools displayed:** 15 per project (most recent)
- **Session age limit:** 1 hour (ignore older sessions)

### Optimization Strategies

1. **Lazy Loading:** Only loads data when refresh is called
2. **Truncation:** Limits data structures to prevent memory bloat
3. **Incremental Parsing:** Processes JSONL line-by-line, not entire file at once
4. **Efficient Scrolling:** Only renders visible lines based on scroll offset

### Refresh Timing

- **Auto-refresh:** Every 300ms
- **File watcher:** Immediate refresh on detected changes
- **Key input:** No automatic refresh (manual 'r' key)

## Error Handling

- Uses `anyhow` crate for error propagation
- Silent failures for missing directories/logs
- Graceful degradation when data is unavailable
- Display of "No sessions" message when no data found

## Dependencies

| Crate | Purpose |
|-------|---------|
| ratatui | Terminal UI framework |
| crossterm | Terminal handling and input events |
| notify | File system monitoring |
| serde/serde_json | JSON parsing |
| anyhow | Error handling |
| dirs | Cross-platform directory paths |
| regex | Pattern matching (future use) |

## Future Enhancements

Potential areas for improvement:

1. **Filtering:** Filter by tool type, status, or project
2. **Search:** Search for specific tools or todos
3. **Detailed View:** Expand/collapse project details
4. **Export:** Export session logs or tool usage data
5. **Customization:** Configurable colors and display options
6. **Notifications:** System notifications for alerts (bell alternative)
7. **Multi-monitor:** Multiple viewer instances with different filters
8. **Session History:** View older sessions beyond 1 hour limit
