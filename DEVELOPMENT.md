# Development Guide

This guide helps you set up a development environment and contribute to aiwatch.

## Prerequisites

- Rust 1.56 or later
- A text editor or IDE (VS Code, IntelliJ IDEA, etc.)
- Git

## Getting Started

### 1. Clone the Repository

```bash
git clone https://github.com/nyanko3141592/aiwatch.git
cd aiwatch
```

### 2. Build in Debug Mode

```bash
cargo build
```

The binary will be at `./target/debug/aiwatch`.

### 3. Run in Development Mode

```bash
cargo run
```

This will compile and run the application. Subsequent runs will be faster due to caching.

## Development Workflow

### Making Changes

1. Edit source files in the `src/` directory
2. Run `cargo run` to test your changes
3. Check for warnings with `cargo clippy`
4. Format code with `cargo fmt`

### Recommended VS Code Extensions

- **rust-analyzer** - Rust language server
- **CodeLLDB** - Rust debugging
- **Even Better TOML** - Cargo.toml editing

### Debugging

```bash
# Run with debug output
cargo run

# Attach debugger (VS Code with rust-analyzer)
```

## Code Organization

The main application is currently in a single file (`src/main.rs`). Here's the structure:

### Data Structures

```rust
// Top-level application state
struct App { ... }

// Project representation
struct Project { ... }

// Session representation
struct Session { ... }

// Tool usage record
struct ToolUse { ... }

// Todo item
struct TodoItem { ... }

// Data source identifier
enum ProjectSource { ... }
```

### Core Functions

```rust
// App initialization
fn App::new() -> Result<Self>

// Data loading
fn App::load_projects() -> Result<()>
fn App::load_claude_sessions() -> Result<Vec<Session>>
fn App::load_opencode_projects() -> Result<Vec<Project>>
fn App::parse_claude_session_log() -> Result<(... )>

// State management
fn App::refresh() -> Result<()>
fn App::scroll_up()
fn App::scroll_down()

// UI rendering
fn ui(f: &mut Frame, app: &App)
fn render_header_minimal()
fn render_tree_view()
fn render_footer()
```

## Adding New Features

### Adding a New Tool Type

1. Add the tool name to `get_tool_color()` function:

```rust
fn get_tool_color(tool_name: &str) -> Color {
    match tool_name {
        "YourTool" => Color::YourColor,
        // ... existing tools
    }
}
```

2. Update the README.md "Tool Colors" section

### Adding a New Data Source

1. Create a new loading function similar to `load_claude_sessions()`:

```rust
fn load_your_source(&self, path: &PathBuf) -> Result<Vec<Session>> {
    // Implement loading logic
}
```

2. Call it from `load_projects()`

3. Add a new variant to `ProjectSource` enum if needed

### Modifying the UI

The UI is built using ratatui widgets:

```rust
// Example: Add a new widget
fn render_custom_widget(f: &mut Frame, area: Rect) {
    let text = vec![
        Line::from("Hello, World!"),
    ];
    let paragraph = Paragraph::new(text)
        .block(Block::default().title("Custom").borders(Borders::ALL));
    f.render_widget(paragraph, area);
}
```

## Testing

Currently, there are no automated tests. To test manually:

### Unit Testing

```bash
cargo test
```

### Manual Testing

1. Run Claude Code or OpenCode and create some activity
2. Run `cargo run` in another terminal
3. Verify that projects, tools, and todos display correctly
4. Test key bindings (j/k, d/u, g/G, r, q)
5. Test file watching (make changes in Claude Code, verify they appear)

## Common Development Tasks

### Adding a New Key Binding

1. Add the key case in the event handling loop:

```rust
match key.code {
    KeyCode::Char('your_key') => {
        // Your logic here
    }
    // ... existing keys
}
```

2. Update the footer help text:

```rust
fn render_footer(f: &mut Frame, _app: &App, area: Rect) {
    let help = Paragraph::new(Span::styled(
        " your_key: Your Action │ j/k ↑↓: Scroll │ ... ",
        Style::default().fg(Color::DarkGray)
    ));
    f.render_widget(help, area);
}
```

3. Update README.md "Key Bindings" section

### Changing Data Limits

Modify constants in `App::new()` or the loading functions:

```rust
// Example: Change max projects
projects.truncate(20); // Change this number

// Example: Change session age limit
let one_hour_ago = now - Duration::from_secs(3600); // Adjust seconds
```

### Adding New Colors

Use ratatui's `Color` enum:

```rust
Color::Red
Color::Green
Color::Blue
Color::Yellow
Color::Cyan
Color::Magenta
Color::LightRed
Color::LightGreen
// etc.
```

## Code Style Guidelines

- Use snake_case for variables and functions
- Use PascalCase for structs and enums
- Use SCREAMING_SNAKE_CASE for constants
- Add `#[allow(dead_code)]` to unused but planned fields
- Use `Result<T>` for fallible functions
- Prefer `anyhow::anyhow!` for error creation

## Performance Tips

1. **Avoid unnecessary clones:** Use `&str` instead of `String` where possible
2. **Limit data:** Always truncate or limit collections to prevent bloat
3. **Lazy loading:** Only load data when needed
4. **Efficient parsing:** Process line-by-line for large files

## Debugging Common Issues

### "No sessions shown"

- Check that `~/.claude/projects/` exists
- Ensure Claude Code has been used recently
- Verify session files have `jsonl` extension

### File watcher not working

- On macOS, check full disk access permissions
- On WSL, file system monitoring may be delayed

### Performance issues

- Reduce max projects/tools limits
- Increase auto_refresh_interval
- Reduce displayed tools per session

## Release Process

1. Update version in `Cargo.toml`
2. Test thoroughly
3. Update CHANGELOG.md (if exists)
4. Commit and tag:
   ```bash
   git add .
   git commit -m "Release version X.Y.Z"
   git tag -a vX.Y.Z -m "Version X.Y.Z"
   ```
5. Push to GitHub
6. Create release on GitHub with release notes
7. Publish to crates.io:
   ```bash
   cargo publish
   ```

## Contributing

1. Fork the repository
2. Create a feature branch: `git checkout -b my-feature`
3. Make your changes
4. Commit with a clear message
5. Push to your fork
6. Create a pull request

## Resources

- [Rust Documentation](https://doc.rust-lang.org/)
- [ratatui Documentation](https://docs.rs/ratatui/)
- [crossterm Documentation](https://docs.rs/crossterm/)
- [serde Documentation](https://docs.rs/serde/)
