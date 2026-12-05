//! The terminal UI: machines, project tree, preview.

use crate::claude_store::{self, Session};
use crate::machine::Machine;
use crate::ops;
use crate::tree::{self, Node, Row, View};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Wrap};
use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::time::SystemTime;

const HELP: &[(&str, &str)] = &[
    ("j / ↓", "move down"),
    ("k / ↑", "move up"),
    ("l / →", "expand folder"),
    ("h / ←", "collapse folder, or go to parent"),
    ("g / G", "go to top / bottom"),
    ("m", "show only projects whose folder is missing"),
    ("a", "archive: hide from claude --resume, can be restored"),
    ("u", "restore an archived conversation"),
    ("A", "show or hide archived conversations"),
    ("?", "show or hide this help"),
    ("q / Esc", "quit"),
];

const LEGEND: &[(&str, &str)] = &[
    ("✗", "project folder no longer exists"),
    ("●", "open in a running Claude"),
    ("grey", "archived"),
];

pub struct App {
    machine: Box<dyn Machine>,
    sessions: Vec<Session>,
    show_archived: bool,
    /// Result of the last action, shown under the tree.
    status: Option<(String, bool)>,
    root: Node,
    collapsed: HashSet<String>,
    missing: HashSet<String>,
    only_missing: bool,
    rows: Vec<Row>,
    list: ListState,
    help: bool,
}

impl App {
    pub fn new(machine: Box<dyn Machine>, sessions: Vec<Session>) -> Self {
        let root = tree::build(&sessions, false);
        let collapsed = tree::initially_collapsed(&root);
        let missing = missing_projects(machine.as_ref(), &sessions);
        let mut app = Self {
            machine,
            sessions,
            show_archived: false,
            status: None,
            root,
            collapsed,
            missing,
            only_missing: false,
            rows: Vec::new(),
            list: ListState::default(),
            help: false,
        };
        app.refresh_rows(None);
        app
    }

    pub fn run(mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        loop {
            terminal.draw(|f| self.draw(f))?;
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            if self.help {
                self.help = false;
                continue;
            }
            self.status = None;
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char('j') | KeyCode::Down => self.move_by(1),
                KeyCode::Char('k') | KeyCode::Up => self.move_by(-1),
                KeyCode::Char('g') | KeyCode::Home => self.list.select(Some(0)),
                KeyCode::Char('G') | KeyCode::End => {
                    self.list.select(Some(self.rows.len().saturating_sub(1)))
                }
                KeyCode::Char('l') | KeyCode::Right => self.expand(),
                KeyCode::Char('h') | KeyCode::Left => self.collapse(),
                KeyCode::Char('m') => {
                    self.only_missing = !self.only_missing;
                    self.refresh_rows(self.current_folder());
                }
                KeyCode::Char('a') => self.archive_or_restore(true),
                KeyCode::Char('u') => self.archive_or_restore(false),
                KeyCode::Char('A') => {
                    self.show_archived = !self.show_archived;
                    self.root = tree::build(&self.sessions, self.show_archived);
                    self.refresh_rows(self.current_folder());
                }
                KeyCode::Char('?') => self.help = true,
                _ => {}
            }
        }
    }

    fn archive_or_restore(&mut self, archive: bool) {
        let Some(Row::Session { index, .. }) = self.rows.get(self.selected()) else {
            self.set_status("Select a conversation first.", true);
            return;
        };
        let s = self.sessions[*index].clone();
        let result = if archive {
            ops::archive(self.machine.as_ref(), &s)
        } else {
            ops::restore(self.machine.as_ref(), &s)
        };
        let verb = if archive { "archive" } else { "restore" };
        match result {
            Ok(()) => {
                let done = if archive { "Archived" } else { "Restored" };
                self.reload(&s.project_path);
                self.set_status(&format!("{done}: {}", s.title), false);
            }
            Err(e) => self.set_status(&format!("Cannot {verb} \"{}\": {e}", s.title), true),
        }
    }

    /// The folder under the cursor, or the project of the conversation under it.
    fn current_folder(&self) -> Option<String> {
        match self.rows.get(self.selected())? {
            Row::Folder { path, .. } => Some(path.clone()),
            Row::Session { index, .. } => Some(self.sessions[*index].project_path.clone()),
        }
    }

    fn set_status(&mut self, text: &str, error: bool) {
        self.status = Some((text.to_string(), error));
    }

    /// Read the sessions again after a change, keeping the cursor near `near`.
    fn reload(&mut self, near: &str) {
        match claude_store::list_sessions(self.machine.as_ref()) {
            Ok(sessions) => {
                self.missing = missing_projects(self.machine.as_ref(), &sessions);
                self.sessions = sessions;
                self.root = tree::build(&self.sessions, self.show_archived);
                self.refresh_rows(Some(near.to_string()));
            }
            Err(e) => self.set_status(&format!("Cannot read conversations: {e}"), true),
        }
    }

    fn selected(&self) -> usize {
        self.list.selected().unwrap_or(0)
    }

    fn move_by(&mut self, delta: isize) {
        let last = self.rows.len().saturating_sub(1) as isize;
        let next = (self.selected() as isize + delta).clamp(0, last);
        self.list.select(Some(next as usize));
    }

    /// Rebuild the visible rows. Keep the cursor on folder `keep`, or go to the top.
    fn refresh_rows(&mut self, keep: Option<String>) {
        self.rows = tree::rows(
            &self.root,
            &View {
                collapsed: &self.collapsed,
                missing: &self.missing,
                only_missing: self.only_missing,
            },
        );
        let at = keep.and_then(|path| {
            self.rows
                .iter()
                .position(|r| matches!(r, Row::Folder { path: p, .. } if *p == path))
        });
        self.list.select(Some(at.unwrap_or(0)));
    }

    fn expand(&mut self) {
        if let Some(Row::Folder {
            path,
            expanded: false,
            ..
        }) = self.rows.get(self.selected()).cloned()
        {
            self.collapsed.remove(&path);
            self.refresh_rows(Some(path));
        }
    }

    fn collapse(&mut self) {
        let i = self.selected();
        match self.rows.get(i).cloned() {
            Some(Row::Folder {
                path,
                expanded: true,
                ..
            }) => {
                self.collapsed.insert(path.clone());
                self.refresh_rows(Some(path));
            }
            Some(row) => {
                // Go to the parent folder.
                let depth = row.depth();
                if let Some(parent) = self.rows[..i].iter().rposition(|r| r.depth() < depth) {
                    self.list.select(Some(parent));
                }
            }
            None => {}
        }
    }

    fn draw(&mut self, f: &mut ratatui::Frame) {
        let [machines, tree_area, preview] = Layout::horizontal([
            Constraint::Length(16),
            Constraint::Percentage(50),
            Constraint::Fill(1),
        ])
        .areas(f.area());

        let machine_list = List::new([ListItem::new(format!("● {}", self.machine.name()))])
            .block(Block::bordered().title(" Machines "));
        f.render_widget(machine_list, machines);

        let items: Vec<ListItem> = self.rows.iter().map(|r| self.row_item(r)).collect();
        let mut filters = String::new();
        if self.only_missing {
            filters.push_str(" · missing only");
        }
        if self.show_archived {
            filters.push_str(" · with archived");
        }
        let active = self.sessions.iter().filter(|s| !s.archived).count();
        let title = format!(
            " {}: {active} conversations{filters} · ? help ",
            self.machine.name()
        );
        let mut block = Block::bordered().title(title);
        if let Some((text, error)) = &self.status {
            let color = if *error { Color::Red } else { Color::Green };
            block = block.title_bottom(Line::from(format!(" {text} ")).fg(color));
        }
        let tree_list = List::new(items)
            .block(block)
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        f.render_stateful_widget(tree_list, tree_area, &mut self.list);

        f.render_widget(self.preview(), preview);

        if self.help {
            self.draw_help(f);
        }
    }

    fn row_item(&self, row: &Row) -> ListItem<'static> {
        let indent = "  ".repeat(row.depth());
        match row {
            Row::Folder {
                label,
                count,
                expanded,
                missing,
                ..
            } => {
                let arrow = if *expanded { "▾" } else { "▸" };
                let mut spans = vec![Span::raw(format!("{indent}{arrow} "))];
                if *missing {
                    spans.push(Span::raw("✗ ").fg(Color::Red).bold());
                    spans.push(Span::raw(label.clone()).fg(Color::Red).bold());
                } else {
                    spans.push(Span::raw(label.clone()).bold());
                }
                if *count > 0 {
                    spans.push(Span::raw(format!("  {count}")).dim());
                }
                ListItem::new(Line::from(spans))
            }
            Row::Session { index, .. } => {
                let s = &self.sessions[*index];
                let mut spans = vec![Span::raw(format!("{indent}  "))];
                if s.open {
                    spans.push(Span::raw("● ").fg(Color::Green));
                }
                if s.archived {
                    spans.push(Span::raw(format!("{} (archived)", s.title)).dark_gray());
                } else {
                    spans.push(Span::raw(s.title.clone()));
                }
                ListItem::new(Line::from(spans))
            }
        }
    }

    fn preview(&self) -> Paragraph<'static> {
        let lines = match self.rows.get(self.selected()) {
            Some(Row::Session { index, .. }) => self.session_preview(&self.sessions[*index]),
            Some(Row::Folder {
                path,
                count,
                missing,
                ..
            }) => {
                let mut lines = vec![Line::from(path.clone()).bold(), Line::default()];
                if *missing {
                    lines.push(Line::from("✗ This folder no longer exists.").fg(Color::Red));
                }
                lines.push(Line::from(format!(
                    "{count} conversation{} in this folder",
                    plural(*count)
                )));
                lines
            }
            None if self.only_missing => {
                vec![Line::from("No project has a missing folder.")]
            }
            None => vec![Line::from("No conversations found.")],
        };
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title(" Preview "))
    }

    fn session_preview(&self, s: &Session) -> Vec<Line<'static>> {
        let field = |name: &str, value: String| {
            Line::from(vec![
                Span::raw(format!("{name:<10}")).dim(),
                Span::raw(value),
            ])
        };
        let mut lines = vec![Line::from(s.title.clone()).bold(), Line::default()];
        if s.open {
            lines.push(Line::from("● Open in a running Claude").fg(Color::Green));
        }
        if s.archived {
            lines.push(
                Line::from("Archived: not in claude --resume. Press u to restore.").dark_gray(),
            );
        }
        let missing = self.missing.contains(&s.project_path);
        let mut project = vec![Span::raw(format!("{:<10}", "project")).dim()];
        if missing {
            project.push(Span::raw("✗ ").fg(Color::Red));
        }
        project.push(Span::raw(s.project_path.clone()));
        lines.push(Line::from(project));
        lines.push(field("last used", ago(s.modified)));
        lines.push(field(
            "messages",
            format!(
                "{} prompt{}, {} repl{}",
                s.prompt_count,
                plural(s.prompt_count),
                s.reply_count,
                if s.reply_count == 1 { "y" } else { "ies" }
            ),
        ));
        lines.push(field("size", size(s.size)));
        lines.push(field("session", s.id.clone()));
        if let Some(first) = &s.first_prompt {
            lines.push(Line::default());
            lines.push(Line::from("First prompt").dim());
            lines.push(Line::from(format!("› {first}")));
        }
        if let Some(last) = &s.last_prompt
            && s.prompt_count > 1
        {
            lines.push(Line::default());
            lines.push(Line::from("Last prompt").dim());
            lines.push(Line::from(format!("› {last}")));
        }
        lines
    }

    fn draw_help(&self, f: &mut ratatui::Frame) {
        let height = (HELP.len() + LEGEND.len()) as u16 + 5;
        let area = centered(f.area(), 60, height);
        let lines: Vec<Line> = HELP
            .iter()
            .chain([("", "")].iter())
            .chain(LEGEND)
            .map(|(k, v)| Line::from(vec![Span::raw(format!("{k:>9}  ")).bold(), Span::raw(*v)]))
            .collect();
        f.render_widget(Clear, area);
        f.render_widget(
            Paragraph::new(lines).block(Block::bordered().title(" Keys · any key to close ")),
            area,
        );
    }
}

/// Projects whose folder no longer exists on the machine.
fn missing_projects(machine: &dyn Machine, sessions: &[Session]) -> HashSet<String> {
    let paths: HashSet<&str> = sessions.iter().map(|s| s.project_path.as_str()).collect();
    paths
        .into_iter()
        .filter(|p| !machine.exists(Path::new(p)))
        .map(str::to_string)
        .collect()
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// "5m ago", "3h ago", "2d ago".
fn ago(t: SystemTime) -> String {
    let secs = SystemTime::now()
        .duration_since(t)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    match secs {
        0..60 => "just now".to_string(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

/// "812 B", "4.2 KB", "11.3 MB".
fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}
