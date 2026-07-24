# ArchPilot TUI behavior matrix

ArchPilot provides an interactive terminal session shell. The implementation is native Rust and remains read-only with respect to repository source.

| Shell interaction | ArchPilot behavior | Default binding |
|---|---|---|
| Sticky transcript tail | New output follows only while the viewport is already at the tail; manual scrolling shows an unread indicator | `PgUp` / `PgDn`, mouse wheel |
| Line and fractional scrolling | One-line, half-page, page, first/last, and message-boundary navigation | `Ctrl+Alt+Y/E`, `Ctrl+Alt+U/D`, `Ctrl+G`, `Ctrl+Alt+G`, `Alt+Up/Down` |
| Leader key | Opens the same two-key interaction family | `Ctrl+X` |
| Command palette | Fuzzy-filtered ArchPilot commands | `Ctrl+P` |
| Responsive sidebar | 42 columns at widths of 120 or more; toggleable overlay on narrow terminals | `Ctrl+X B` |
| Session picker | Restores durable messages, selection, model and queued prompts | `Ctrl+X L`, `/sessions` |
| Model picker | Selects an ArchPilot provider/model reference and persists it per session | `Ctrl+X M`, `/model` |
| Theme picker | Switches the shell and invalidates cached transcript styling | `Ctrl+X T` |
| Message/transcript copy | OSC52 first, then native clipboard fallback | `Ctrl+X Y`, `Ctrl+X X` |
| Mouse selection | Selects across virtualized wrapped transcript lines; copy-on-select is enabled | drag primary mouse button |
| Multiline prompt | Grapheme-safe textarea with selection, history, undo/redo and bracketed paste | `Shift+Enter` / `Ctrl+J` |
| Slash completion | Shows matching commands above the prompt and completes the first match | `Tab` |
| Cancellation | Invalidates the operation ID so late stream events cannot alter a new response | `Esc`, `Ctrl+C`, `/cancel` |
| Architecture abstraction consent | With policy `ask`, authorizes one cancellable validated model abstraction without reparsing source | `/enrich` |

Excluded by design: file editing, patches/diffs, shells, coding tools, permissions, subagents, MCP/plugins and workspace management.

Preferences are stored non-destructively in the XDG ArchPilot SQLite state database. Session state never enters `.archpilot/`; that directory remains architecture knowledge only.
