# aiwatch

A TUI (Terminal UI) tool for monitoring Claude Code and OpenCode AI agent activity in real-time.

[![Crates.io](https://img.shields.io/crates/v/aiwatch.svg)](https://crates.io/crates/aiwatch)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)
![Rust](https://img.shields.io/badge/rust-%23000000.svg?style=flat&logo=rust&logoColor=white)

## Features

- **Real-time monitoring** - Auto-refreshes every 300ms + file change detection
- **Multi-column layout** - 2 columns at 120+ width, 3 columns at 180+ width
- **Project summary bar** - Quick overview of recent projects (last 5 min) with status icons
- **Agent emoji indicators** - Shows running agents (🔍 Explore, 📝 Plan, 💻 Bash, etc.)
- **Compact mode** - Summary-only display when terminal height ≤ 5 lines
- **Session state detection** - Shows completion, waiting for bash/input, running states
- **Project-based grouping** - Shows recently active projects with session counts
- **Recent sessions only** - Displays sessions from the last hour
- **Max 20 projects** - Shows up to 20 recent projects
- **Tool usage tracking** - Color-coded display of tools (Bash, Read, Write, Task, etc.)
- **Todo progress** - Shows current todos with completion status
- **Active session indicators** - Green dot for active sessions (within 30 seconds)
- **TODOリスト詳細表示** - 各プロジェクトのTODOリストをツリー形式で表示（✓完了, ▶進行中, ○待機）
- **Git Branch表示** - プロジェクト名の横に🌿アイコンとブランチ名を表示
- **ツリービュー形式** - プロジェクトとツール使用履歴を階層的に表示
- **サブエージェント進捗表示** - Task（サブエージェント）の詳細情報（タイプ、ステータス、実行時間、ツール数）
- **スクロール機能** - j/k, d/u, g/G キーで上下スクロール
- **コンテキスト使用量表示** - 200kに対する使用率をパーセント表示
- **入力待ち検知** - Bash承認待ち、変更承認待ちなどの状態表示
- **アラート機能** - プロジェクトがアクティブ→待機に変わったときにターミナルベルで通知
- **自動並べ替え** - 1分以上放置されたプロジェクトは自動的に下に移動
- **マウススクロール対応** - マウスホイールでスクロール可能
- **Multi-tool support** - Supports both Claude Code (🤖) and OpenCode (🔓)

## Installation

### From crates.io (Recommended)

```bash
cargo install aiwatch
```

### From source

```bash
# Clone the repository
git clone https://github.com/nyanko3141592/subagent-viewer.git
cd subagent-viewer

# Build in release mode
cargo build --release

# Run directly
./target/release/aiwatch
```

### Install from source to PATH

```bash
cargo install --path .
```

Now you can run `aiwatch` from anywhere.

### Dependencies

- Rust 1.56 or later
- Claude Code CLI and/or OpenCode installed and used

## Usage

Run the viewer in a separate terminal while using Claude Code or OpenCode:

```bash
aiwatch
```

The viewer will automatically:
- Monitor both Claude Code (`~/.claude/`) and OpenCode (`~/.local/share/opencode/`) directories
- Display projects with recent activity (within the last hour)
- Show up to 20 most active projects
- Refresh automatically every 300ms or when files change
- Alert you with a terminal bell when a project becomes idle (waiting for input)

### Quick Start

1. Start Claude Code or OpenCode in one terminal
2. In another terminal, run `aiwatch`
3. Watch your AI assistant's activity in real-time
4. Use `q` to quit when done

### Example Output

```
 🔭 aiwatch │ ● 2 active │ ⏱ 00:05:23
 ProjectA:⟳🔍 │ ProjectB:✓ │ ProjectC:⏸B        <- Summary bar
┌─ Projects ─────────────────────────────────────────────┐
│ ● 🤖 SubagentViewer (now) 📊 45k/200k (22%) ✓2 ○3    │
│   ├─ ✓ 完了                                           │
│   ├─ 📋 TODOs                                          │
│   │  ├─ ▶ Add new features                            │
│   │  └─ ✓ Write tests                                 │
│   └─ 🤖 ⟳ Explore (12s) (2tools)                     │
│      └─ Search codebase                               │
│         ├─ Bash        cargo build                    │
│         └─ Read        src/main.rs                    │
└────────────────────────────────────────────────────────┘
 j/k ↑↓: Scroll │ g/G: Top/Bottom │ r: Refresh │ q: Quit
```

**Multi-column layout (wide terminal):**
```
┌─ Projects ──────────────────────────────────────────────────────────────┐
│ ● 🤖 ProjectA         │ ● 🤖 ProjectB         │ ○ 🤖 ProjectC          │
│   ├─ ⟳ 実行中         │   ├─ ✓ 完了           │   ├─ ⏸ 入力待ち        │
│   └─ 🤖 ⟳ Explore     │   └─ 🤖 ✓ Plan        │   └─ ...               │
└─────────────────────────────────────────────────────────────────────────┘
```

### Key Bindings

| Key | Action |
|-----|--------|
| `j` / `↓` | Down 1 line |
| `k` / `↑` | Up 1 line |
| `d` | Down 10 lines (page down) |
| `u` | Up 10 lines (page up) |
| `g` | Go to top |
| `G` | Go to bottom |
| `r` | Refresh |
| `q` | Quit |
| Mouse scroll | Up/Down 3 lines |

## How It Works

The viewer monitors internal data from both Claude Code and OpenCode:

**Claude Code** (🤖):
- `~/.claude/projects/` - Session logs (JSONL files)
- `~/.claude/todos/` - Todo lists per session

**OpenCode** (🔓):
- `~/.local/share/opencode/storage/project/` - Project metadata
- `~/.local/share/opencode/storage/session/` - Session metadata
- `~/.local/share/opencode/storage/message/` - Message/token data
- `~/.local/share/opencode/storage/todo/` - Todo lists

It parses tool_use events from session logs and displays them grouped by project.

## Display Legend

### Project Header Symbols

| Symbol | Meaning | Details |
|--------|---------|---------|
| ● | Active | Project had activity within the last 30 seconds. Green color indicates active state. |
| ◐ | Recent | Project had activity within the last 5 minutes but not in the last 30 seconds. Yellow color. |
| ○ | Idle | No activity in the last 5 minutes. Dark gray color. |
| 🤖 | Claude Code | This project is being monitored from Claude Code's session logs |
| 🔓 | OpenCode | This project is being monitored from OpenCode's storage |
| 🌿 | Git Branch | Shows the current git branch name for this project (e.g., `🌿 main`) |
| 📊 | Context Usage | Token usage display with percentage (e.g., `45k/200k (22%)`) |
| ✓ | Completed Todos | Number of completed todo items (e.g., `✓2`) |
| ○ | Pending Todos | Number of pending/in-progress todo items (e.g., `○3`) |

### Context Usage Colors

| Color | Threshold | Meaning |
|-------|-----------|---------|
| Red | > 150k tokens | Context window nearly full (75%+) |
| Yellow | > 100k tokens | Context usage moderate (50%+) |
| Gray | ≤ 100k tokens | Context usage safe (50% or less) |

### Waiting State Indicators

These appear below project headers when a project is idle and waiting for user input.

| Message | Meaning | When it appears |
|---------|---------|-----------------|
| ⏸ Bash承認待ち | Waiting for Bash command approval | Last tool was `Bash`, requires user confirmation |
| ⏸ 変更承認待ち | Waiting for file change approval | Last tool was `Write` or `Edit`, requires user confirmation |
| ⏸ Subagent待ち | Subagent task in progress | A `Task` subagent is running, waiting for completion |
| ⏸ 入力待ち | Waiting for user input | General waiting state |

### Todo Item Icons

| Icon | Meaning | Color |
|------|---------|-------|
| ✓ | Completed | Green |
| ▶ | In progress | Yellow |
| ○ | Pending | Dark gray |

### Subagent Status Icons

| Icon | Meaning | When it appears |
|------|---------|-----------------|
| ✓ | Completed | Subagent finished successfully |
| ⟳ | Running | Subagent is currently executing tasks |
| ⏸ | Waiting | Subagent is waiting for user input or resources |
| ? | Unknown | Subagent status could not be determined |

### Agent Type Emoji (Summary Bar)

| Emoji | Agent Type | Description |
|-------|------------|-------------|
| 🔍 | Explore | Codebase exploration agent |
| 📝 | Plan | Planning/architecture agent |
| 💻 | Bash | Command execution agent |
| 🤖 | general-purpose | General purpose agent |
| ✨ | code-simplifier | Code simplification agent |
| 📚 | claude-code-guide | Documentation/guide agent |
| ⚙️ | statusline-setup | Configuration agent |

### Tree Structure Symbols

| Symbol | Meaning |
|--------|---------|
| │ | Vertical line connecting items in tree view |
| ├─ | Horizontal connector with continuation below |
| └─ | Horizontal connector (last item in group) |
| └─ | Description connector under a task |

### Tool Names (color-coded)

| Tool | Color | Description |
|------|-------|-------------|
| Task | Magenta | Subagent/spawned agent tasks |
| Bash | Yellow | Command execution in terminal |
| Read | Blue | Reading file contents |
| Write / Edit | Green | Writing or editing files |
| Grep / Glob | Cyan | File/content searching |
| TodoWrite | Light Magenta | Creating/modifying todo lists |
| WebFetch / WebSearch | Light Cyan | Web-related operations |
| Other | Gray | All other tools |

### Scroll Indicators

| Symbol | Meaning |
|--------|---------|
| ↑↓ scroll | Shows that content is scrollable |
| [X/Y] | Current position indicator (X = current page, Y = total pages) |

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

- Rust 1.56+
- Claude Code CLI and/or OpenCode installed and used
- macOS or Linux (WSL should work but not tested)

## Troubleshooting

### No projects shown

- Make sure you're actively using Claude Code or OpenCode
- Check that sessions are within the last hour (the viewer only shows recent activity)
- Verify that `~/.claude/projects/` or `~/.local/share/opencode/storage/` exists and contains data

### Terminal size issues

- Use a terminal with at least 80x24 dimensions for best results
- Small terminals may truncate tool descriptions and project names

### Performance issues

- The viewer automatically limits display to 20 projects and 50 tools per session
- Each session shows only the last 15 tools to maintain performance

### File watcher errors

- On macOS, you may need to grant full disk access to your terminal
- Linux users on WSL may experience file system monitoring delays

## FAQ

**Q: Does aiwatch modify any files?**
A: No, it only reads logs and data files from Claude Code/OpenCode directories.

**Q: Can I use it with both Claude Code and OpenCode simultaneously?**
A: Yes, it monitors both and displays projects from either tool with appropriate icons (🤖 for Claude Code, 🔓 for OpenCode).

**Q: What does the context usage percentage mean?**
A: It shows the token usage relative to Claude's 200k context window. Red indicates >150k, yellow indicates >100k.

**Q: Why does it only show sessions from the last hour?**
A: To keep the display focused and performant. Only recent activity is typically relevant.

**Q: How often does it refresh?**
A: Every 300ms automatically, plus immediately when files change (via file system watcher).

## Contributing

Contributions are welcome! Please feel free to submit a Pull Request.

## License

MIT
