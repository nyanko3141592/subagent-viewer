# Subagent Viewer

A TUI (Terminal UI) tool for monitoring Claude Code's subagent activity in real-time.

![Rust](https://img.shields.io/badge/rust-%23000000.svg?style=flat&logo=rust&logoColor=white)

## Features

- **Real-time monitoring** - Auto-refreshes every 500ms + file change detection
- **Project-based grouping** - Shows recently active projects with session counts
- **Tool usage tracking** - Color-coded display of tools (Bash, Read, Write, Task, etc.)
- **Todo progress** - Shows current todos with completion status
- **Active session indicators** - Green dot for active sessions (within 30 seconds)

## Installation

```bash
# Clone the repository
git clone https://github.com/naoking158/subagent-viewer.git
cd subagent-viewer

# Build
cargo build --release

# Run
./target/release/subagent-viewer
```

Or install to your PATH:

```bash
cargo install --path .
```

## Usage

Run in a separate terminal while using Claude Code:

```bash
subagent-viewer
```

### Key Bindings

| Key | Action |
|-----|--------|
| `↑` / `↓` | Select project |
| `j` / `k` | Scroll |
| `r` | Manual refresh |
| `q` | Quit |

## How It Works

The viewer monitors Claude Code's internal data:

- `~/.claude/projects/` - Session logs (JSONL files)
- `~/.claude/todos/` - Todo lists per session

It parses tool_use events from session logs and displays them grouped by project.

## Tool Colors

| Tool | Color |
|------|-------|
| Task (Subagent) | Magenta |
| Bash | Yellow |
| Read | Blue |
| Write / Edit | Green |
| Grep / Glob | Cyan |
| TodoWrite | Light Magenta |

## Requirements

- Rust 1.70+
- Claude Code CLI installed and used

## License

MIT
