//! The terminal UI: machines, project tree, preview.

use crate::claude_store::Session;
use crate::tree::{self, Node, Row};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Wrap};
use std::collections::HashSet;
use std::io;

const HELP: &[(&str, &str)] = &[
    ("j / ↓", "move down"),
    ("k / ↑", "move up"),
    ("l / →", "expand folder"),
    ("h / ←", "collapse folder, or go to parent"),
    ("g / G", "go to top / bottom"),
    ("?", "show or hide this help"),
    ("q / Esc", "quit"),
];

pub struct App {
    machine: String,
    sessions: Vec<Session>,
    root: Node,
    collapsed: HashSet<String>,
    rows: Vec<Row>,
    list: ListState,
    help: bool,
}

impl App {
    pub fn new(machine: String, sessions: Vec<Session>) -> Self {
        let root = tree::build(&sessions);
        let collapsed = tree::initially_collapsed(&root);
        let rows = tree::rows(&root, &collapsed);
        let mut list = ListState::default();
        list.select(Some(0));
        Self {
            machine,
            sessions,
            root,
            collapsed,
            rows,
            list,
            help: false,
        }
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
                KeyCode::Char('?') => self.help = true,
                _ => {}
            }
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

    fn refresh_rows(&mut self, keep: Option<String>) {
        self.rows = tree::rows(&self.root, &self.collapsed);
        if let Some(path) = keep {
            let at = self
                .rows
                .iter()
                .position(|r| matches!(r, Row::Folder { path: p, .. } if *p == path));
            self.list.select(at.or(Some(0)));
        }
    }

    fn expand(&mut self) {
        if let Some(Row::Folder { path, expanded, .. }) = self.rows.get(self.selected()).cloned()
            && !expanded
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

        let machine_list = List::new([ListItem::new(format!("● {}", self.machine))])
            .block(Block::bordered().title(" Machines "));
        f.render_widget(machine_list, machines);

        let items: Vec<ListItem> = self.rows.iter().map(|r| self.row_item(r)).collect();
        let title = format!(
            " {}: {} conversations · ? help ",
            self.machine,
            self.sessions.len()
        );
        let tree_list = List::new(items)
            .block(Block::bordered().title(title))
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
                ..
            } => {
                let arrow = if *expanded { "▾" } else { "▸" };
                let mut spans = vec![Span::raw(format!("{indent}{arrow} {label}")).bold()];
                if *count > 0 {
                    spans.push(Span::raw(format!("  {count}")).dim());
                }
                ListItem::new(Line::from(spans))
            }
            Row::Session { index, .. } => {
                let s = &self.sessions[*index];
                ListItem::new(format!("{indent}  {}", s.title))
            }
        }
    }

    fn preview(&self) -> Paragraph<'static> {
        let lines = match self.rows.get(self.selected()) {
            Some(Row::Session { index, .. }) => {
                let s = &self.sessions[*index];
                vec![
                    Line::from(s.title.clone()).bold(),
                    Line::default(),
                    Line::from(format!("project: {}", s.project_path)),
                    Line::from(format!("session: {}", s.id)),
                ]
            }
            Some(Row::Folder { path, count, .. }) => vec![
                Line::from(path.clone()).bold(),
                Line::default(),
                Line::from(format!("{count} conversations in this folder")),
            ],
            None => vec![Line::from("No conversations found.")],
        };
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title(" Preview "))
    }

    fn draw_help(&self, f: &mut ratatui::Frame) {
        let area = centered(f.area(), 50, HELP.len() as u16 + 4);
        let lines: Vec<Line> = HELP
            .iter()
            .map(|(k, v)| Line::from(vec![Span::raw(format!("{k:>9}  ")).bold(), Span::raw(*v)]))
            .collect();
        f.render_widget(Clear, area);
        f.render_widget(
            Paragraph::new(lines).block(Block::bordered().title(" Keys · any key to close ")),
            area,
        );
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
