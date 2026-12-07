//! The terminal UI: machines, project tree, preview.

use crate::claude_store::{self, Session, Snippet};
use crate::keys::{self, PublicKey};
use crate::machine::Machine;
use crate::machines::{self, SshConfig};
use crate::memory::{self, MemoryFile, MemoryVerdict, Sign};
use crate::ops;
use crate::remote::{Reach, RemoteMachine};
use crate::transfer::{self, Done, Plan, Verdict};
use crate::tree::{self, Node, Row, View};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{EnterAlternateScreen, enable_raw_mode};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Gauge, List, ListItem, ListState, Paragraph, Wrap};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, SystemTime};

const HELP: &[(&str, &str)] = &[
    ("Tab", "switch between machines and conversations"),
    ("n", "add a machine"),
    ("x", "remove the machine under the cursor"),
    ("r", "check a machine again, or re-read its conversations"),
    ("c / C", "connect to the machine / drop its connection"),
    (
        "s",
        "open an ssh shell on the machine; exit it to come back",
    ),
    ("K", "remove this computer's key from the machine"),
    ("j / ↓", "move down"),
    ("k / ↑", "move up"),
    ("l / →", "expand folder"),
    ("h / ←", "collapse folder, or go to parent"),
    ("g / G", "go to top / bottom"),
    ("m", "show only projects whose folder is missing"),
    ("space", "select a conversation, or all in a project"),
    (
        "M",
        "select every conversation in projects with a missing folder",
    ),
    ("Enter", "resume the conversation in claude"),
    ("a", "archive: hide from claude --resume, can be restored"),
    ("u", "restore an archived conversation"),
    ("d", "delete for good, after a confirmation"),
    (
        "t",
        "transfer: pick a machine and folder, then y copy or m move; space also copies memory (then b/t/c/e per differing file)",
    ),
    (
        "/",
        "search what you and Claude wrote, on every machine (case ignored; archived too when A is on)",
    ),
    ("A", "show or hide archived conversations"),
    ("?", "show or hide this help"),
    ("Esc", "clear the selection"),
    ("q", "quit"),
];

const LEGEND: &[(&str, &str)] = &[
    ("● ? ✗", "machine: connected / needs login / cannot reach"),
    ("✗", "project folder no longer exists"),
    ("●", "open in a running Claude"),
    ("✓", "selected"),
    ("grey", "archived"),
];

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Archive,
    Restore,
    Delete,
}

impl Action {
    fn verb(self) -> &'static str {
        match self {
            Action::Archive => "archive",
            Action::Restore => "restore",
            Action::Delete => "delete",
        }
    }

    fn done(self) -> &'static str {
        match self {
            Action::Archive => "Archived",
            Action::Restore => "Restored",
            Action::Delete => "Deleted",
        }
    }

    fn applies_to(self, s: &Session) -> bool {
        match self {
            Action::Archive => !s.archived,
            Action::Restore => s.archived,
            Action::Delete => true,
        }
    }
}

/// Which column the keys act on.
#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Machines,
    Tree,
}

/// The steps of adding and removing a machine.
enum Dialog {
    /// Pick an ssh host to add. Choice 0 is "type an address".
    Pick { hosts: Vec<String>, list: ListState },
    /// Type `user@host:port`.
    Address { text: String },
    /// Type a nickname. `host` is the existing ssh host it is for, if any.
    Nickname {
        text: String,
        host: Option<String>,
        options: Vec<String>,
    },
    /// Ask to add the Include line to `~/.ssh/config`, then add the machine.
    AskInclude { alias: String, options: Vec<String> },
    /// Confirm removing a machine.
    Remove { alias: String, by_sai: bool },
    /// The machine asked for a password: offer to set up key login.
    OfferKey { alias: String },
    /// Confirm removing this computer's key from a machine.
    RemoveKey {
        alias: String,
        keys: Vec<PublicKey>,
        lines: Vec<String>,
        /// Set when the server's login methods could not be checked.
        warning: Option<String>,
    },
}

/// An action waiting for the user to confirm it, with the dry-run list.
struct Confirm {
    /// The machine the conversations are on.
    machine: Arc<dyn Machine>,
    action: Action,
    targets: Vec<Session>,
}

/// A transfer being set up: the target folder browser, then the plan.
struct Transfer {
    /// The machine the conversations come from.
    source: Arc<dyn Machine>,
    sessions: Vec<Session>,
    /// The machines to choose from: `local`, then the shown machines.
    machines: Vec<String>,
    machine_list: ListState,
    /// The chosen target machine. `None` while choosing it.
    target: Option<Arc<dyn Machine>>,
    /// The folder shown in the browser, an absolute path on the target.
    folder: String,
    /// Its subfolders.
    entries: Vec<String>,
    list: ListState,
    /// Once a folder is chosen: what will happen to each conversation.
    plans: Option<Vec<(Session, Result<Plan, String>)>>,
    /// Copy the projects' memory too. Off unless the user turns it on.
    memory: bool,
}

/// What the memory step of a transfer did, and the files that differ.
struct MemoryOutcome {
    copied: usize,
    same: usize,
    differ: Vec<MemoryFile>,
    failed: Vec<String>,
}

/// Choosing, one by one, what happens to memory files that differ.
struct Review {
    files: Vec<MemoryFile>,
    index: usize,
    scroll: u16,
    /// The source machine's name, for `sai-movefrom-<name>-…`.
    source: String,
    target: Arc<dyn Machine>,
    kept_both: usize,
    kept_target: usize,
    merged: usize,
    failed: Vec<String>,
    /// A Claude merge running in the background, by its number. Esc stops
    /// waiting; a late answer is then ignored.
    waiting: Option<u64>,
    /// Numbers Claude merges, so a late answer is not taken for a new one.
    asked: u64,
    /// A merge to show and confirm.
    proposal: Option<Proposal>,
    /// A hand merge that still has markers, to edit again.
    draft: Option<Vec<u8>>,
    /// A message shown in the box, such as why a merge failed.
    note: Option<String>,
}

impl Review {
    /// On to the next file.
    fn next(&mut self) {
        self.index += 1;
        self.scroll = 0;
        self.note = None;
        self.draft = None;
    }
}

/// A search and its results, shown in place of the tree.
struct Search {
    /// Typing the phrase; Enter runs it.
    typing: bool,
    phrase: String,
    /// Which run the results are for, so a late answer is ignored.
    run: u64,
    /// Each machine searched, in the machines column's order, and how it went.
    machines: Vec<(String, Searched)>,
    found: Vec<Found>,
    rows: Vec<SearchRow>,
    list: ListState,
    /// The conversation (machine, id) the cursor was on when the search ran
    /// again, to go back to once its machine answers.
    want: Option<(String, String)>,
}

/// How the search went on one machine.
enum Searched {
    Running,
    Done,
    /// Not searched, or it failed: why.
    Skipped(String),
}

/// A conversation that matched.
struct Found {
    /// The machine it is on.
    machine: String,
    session: Session,
    snippets: Vec<Snippet>,
}

/// A line of the results: a machine heading (index into `machines`), a
/// project heading, or a conversation (index into `found`).
enum SearchRow {
    Machine(usize),
    Project(String),
    Found(usize),
}

impl Search {
    fn new() -> Self {
        Self {
            typing: true,
            phrase: String::new(),
            run: 0,
            machines: Vec::new(),
            found: Vec::new(),
            rows: Vec::new(),
            list: ListState::default(),
            want: None,
        }
    }

    /// Some machine is still searching.
    fn running(&self) -> bool {
        self.machines
            .iter()
            .any(|(_, s)| matches!(s, Searched::Running))
    }

    /// The conversation under the cursor.
    fn selected(&self) -> Option<&Found> {
        match self.rows.get(self.list.selected()?)? {
            SearchRow::Found(i) => self.found.get(*i),
            _ => None,
        }
    }

    /// A machine's results arrived.
    fn add(&mut self, machine: &str, result: Result<Vec<(Session, Vec<Snippet>)>, String>) {
        let state = match result {
            Ok(found) => {
                self.found
                    .extend(found.into_iter().map(|(session, snippets)| Found {
                        machine: machine.to_string(),
                        session,
                        snippets,
                    }));
                Searched::Done
            }
            Err(e) => Searched::Skipped(e),
        };
        if let Some((_, s)) = self.machines.iter_mut().find(|(m, _)| m == machine) {
            *s = state;
        }
        self.rebuild();
    }

    /// Rows: each machine, its projects newest first, their conversations
    /// newest first. The cursor stays on the same conversation.
    fn rebuild(&mut self) {
        // By machine and id: archive and restore move the file, the id stays.
        let before = self.want.clone().or_else(|| {
            self.selected()
                .map(|f| (f.machine.clone(), f.session.id.clone()))
        });
        self.found
            .sort_by_key(|f| std::cmp::Reverse(f.session.modified));
        let mut rows = Vec::new();
        for (m, (machine, _)) in self.machines.iter().enumerate() {
            rows.push(SearchRow::Machine(m));
            let mut projects: Vec<&str> = Vec::new();
            for f in self.found.iter().filter(|f| &f.machine == machine) {
                if !projects.contains(&f.session.project_path.as_str()) {
                    projects.push(&f.session.project_path);
                }
            }
            for project in projects {
                rows.push(SearchRow::Project(project.to_string()));
                for (i, f) in self.found.iter().enumerate() {
                    if &f.machine == machine && f.session.project_path == project {
                        rows.push(SearchRow::Found(i));
                    }
                }
            }
        }
        self.rows = rows;
        let at = |(machine, id): &(String, String)| {
            self.rows.iter().position(|r| {
                matches!(r, SearchRow::Found(i)
                    if &self.found[*i].machine == machine && &self.found[*i].session.id == id)
            })
        };
        let first = self
            .rows
            .iter()
            .position(|r| matches!(r, SearchRow::Found(_)));
        let found = before.as_ref().and_then(at);
        if found.is_some() || !self.running() {
            self.want = None;
        }
        self.list.select(found.or(first));
    }
}

/// A merged memory file waiting for yes.
struct Proposal {
    merged: Vec<u8>,
    /// "Claude" or "you".
    by: &'static str,
    /// Show the diff against the target's copy, else against the incoming one.
    vs_target: bool,
}

/// One machine's conversations and tree.
struct Pane {
    machine: Arc<dyn Machine>,
    /// The conversations have been read. A remote machine starts unread.
    loaded: bool,
    sessions: Vec<Session>,
    root: Node,
    collapsed: HashSet<String>,
    missing: HashSet<String>,
    rows: Vec<Row>,
    list: ListState,
    /// Selected conversations, by file.
    marked: HashSet<PathBuf>,
}

impl Pane {
    fn new(
        machine: Arc<dyn Machine>,
        sessions: Vec<Session>,
        missing: HashSet<String>,
        show_archived: bool,
    ) -> Self {
        let root = tree::build(&sessions, show_archived);
        let collapsed = tree::initially_collapsed(&root);
        Self {
            machine,
            loaded: true,
            sessions,
            root,
            collapsed,
            missing,
            rows: Vec::new(),
            list: ListState::default(),
            marked: HashSet::new(),
        }
    }

    /// A remote machine not read yet.
    fn unread(alias: &str) -> Self {
        let mut pane = Self::new(
            Arc::new(RemoteMachine::new(alias)),
            Vec::new(),
            HashSet::new(),
            false,
        );
        pane.loaded = false;
        pane
    }
}

/// Results from background threads, so a slow machine never freezes the UI.
enum Msg {
    Reach(String, Reach),
    Loaded(String, Result<(Vec<Session>, HashSet<String>), String>),
    /// How far a running transfer is.
    Progress(Progress),
    /// A transfer finished: each conversation's title and result.
    Transferred {
        results: Vec<(String, Result<Done, String>)>,
        source: String,
        target: Arc<dyn Machine>,
        move_it: bool,
        /// Set when the user asked to copy memory too.
        memory: Option<MemoryOutcome>,
    },
    /// A Claude merge of a memory file finished: its number and the result.
    Merged(u64, Result<Vec<u8>, String>),
    /// A machine's search finished: the run number, the machine, and the
    /// conversations that matched with their snippets.
    Searched(u64, String, Result<Vec<(Session, Vec<Snippet>)>, String>),
}

/// A running transfer, for the progress bar.
#[derive(Clone)]
struct Progress {
    move_it: bool,
    /// Which conversation, counted from 1, of how many.
    index: usize,
    count: usize,
    title: String,
    /// Bytes copied so far, of all conversations.
    done: u64,
    total: u64,
}

pub struct App {
    confirm: Option<Confirm>,
    transfer: Option<Transfer>,
    /// Memory files that differ, after a transfer.
    review: Option<Review>,
    /// A search, shown in place of the tree.
    search: Option<Search>,
    /// Numbers search runs.
    searches: u64,
    /// A transfer running in the background. Keys wait until it is done.
    busy: Option<Progress>,
    dialog: Option<Dialog>,
    focus: Focus,
    /// The ssh config, and the machines shown besides `local`.
    ssh: SshConfig,
    shown: Vec<String>,
    /// Cursor in the machines column. 0 is `local`.
    machine_list: ListState,
    /// This computer: its ssh config and sai settings.
    local: Arc<dyn Machine>,
    /// The selected machine.
    pane: Pane,
    /// The other machines that have been opened, by name.
    panes: HashMap<String, Pane>,
    /// Whether each remote machine can be used.
    reach: HashMap<String, Reach>,
    /// Remote machines being read now.
    loading: HashSet<String>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    show_archived: bool,
    /// Result of the last action, shown under the tree.
    status: Option<(String, bool)>,
    only_missing: bool,
    help: bool,
}

impl App {
    pub fn new(machine: Box<dyn Machine>, sessions: Vec<Session>) -> Self {
        let local: Arc<dyn Machine> = Arc::from(machine);
        let missing = missing_projects(local.as_ref(), &sessions);
        let ssh = machines::read_ssh_config(local.as_ref());
        let shown = machines::load_shown(local.as_ref());
        let (tx, rx) = channel();
        let mut app = Self {
            confirm: None,
            transfer: None,
            busy: None,
            review: None,
            search: None,
            searches: 0,
            dialog: None,
            focus: Focus::Tree,
            ssh,
            shown,
            machine_list: ListState::default().with_selected(Some(0)),
            pane: Pane::new(local.clone(), sessions, missing, false),
            local,
            panes: HashMap::new(),
            reach: HashMap::new(),
            loading: HashSet::new(),
            tx,
            rx,
            show_archived: false,
            status: None,
            only_missing: false,
            help: false,
        };
        for alias in app.shown.clone() {
            app.check(&alias);
        }
        app.refresh_rows(None);
        app
    }

    pub fn run(mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        loop {
            while let Ok(msg) = self.rx.try_recv() {
                self.on_msg(msg);
            }
            terminal.draw(|f| self.draw(f))?;
            // Wake up now and then for background results.
            if !event::poll(Duration::from_millis(150))? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind != KeyEventKind::Press || self.busy.is_some() {
                continue;
            }
            if self.help {
                self.help = false;
                continue;
            }
            self.status = None;
            if let Some(Dialog::OfferKey { alias }) = &self.dialog {
                let alias = alias.clone();
                self.dialog = None;
                if matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    self.copy_key(terminal, &alias)?;
                } else {
                    self.set_status(
                        "Key login not set up. You will be offered again next time.",
                        false,
                    );
                }
                continue;
            }
            if let Some(dialog) = self.dialog.take() {
                self.dialog_key(dialog, key.code);
                continue;
            }
            if let Some(r) = self.review.take() {
                let choosing = r.waiting.is_none() && r.proposal.is_none();
                if choosing && matches!(key.code, KeyCode::Char('e') | KeyCode::Char('E')) {
                    self.merge_yourself(terminal, r)?;
                } else {
                    self.review_key(r, key.code);
                }
                continue;
            }
            if let Some(t) = self.transfer.take() {
                self.transfer_key(t, key.code);
                continue;
            }
            if let Some(confirm) = self.confirm.take() {
                if matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    self.run_action(confirm.machine, confirm.action, confirm.targets);
                } else {
                    self.set_status("Cancelled.", false);
                }
                continue;
            }
            if let Some(search) = self.search.take() {
                self.search_key(terminal, search, key.code)?;
                continue;
            }
            match key.code {
                KeyCode::Char('q') => return Ok(()),
                KeyCode::Esc if !self.pane.marked.is_empty() => self.pane.marked.clear(),
                KeyCode::Esc => return Ok(()),
                KeyCode::Tab | KeyCode::BackTab => self.switch_focus(terminal)?,
                KeyCode::Char('n') => self.start_add(),
                KeyCode::Char('?') => self.help = true,
                KeyCode::Char('r') => self.refresh(),
                KeyCode::Char('c') if self.focus == Focus::Machines => self.connect(terminal)?,
                KeyCode::Char('C') if self.focus == Focus::Machines => self.disconnect(),
                KeyCode::Char('s') => self.shell(terminal)?,
                KeyCode::Char('K') if self.focus == Focus::Machines => self.start_remove_key(),
                KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right
                    if self.focus == Focus::Machines =>
                {
                    self.switch_focus(terminal)?
                }
                KeyCode::Char('/') => self.search = Some(Search::new()),
                _ if self.focus == Focus::Machines => self.machines_key(key.code),
                KeyCode::Enter => self.resume(terminal)?,
                KeyCode::Char(' ') => self.toggle_mark(),
                KeyCode::Char('M') => self.mark_missing(),
                KeyCode::Char('d') => self.request(Action::Delete),
                KeyCode::Char('j') | KeyCode::Down => self.move_by(1),
                KeyCode::Char('k') | KeyCode::Up => self.move_by(-1),
                KeyCode::Char('g') | KeyCode::Home => self.pane.list.select(Some(0)),
                KeyCode::Char('G') | KeyCode::End => self
                    .pane
                    .list
                    .select(Some(self.pane.rows.len().saturating_sub(1))),
                KeyCode::Char('l') | KeyCode::Right => self.expand(),
                KeyCode::Char('h') | KeyCode::Left => self.collapse(),
                KeyCode::Char('m') => {
                    self.only_missing = !self.only_missing;
                    self.refresh_rows(self.current_folder());
                }
                KeyCode::Char('a') => self.request(Action::Archive),
                KeyCode::Char('u') => self.request(Action::Restore),
                KeyCode::Char('t') => self.start_transfer(),
                KeyCode::Char('A') => {
                    self.show_archived = !self.show_archived;
                    self.pane.root = tree::build(&self.pane.sessions, self.show_archived);
                    self.refresh_rows(self.current_folder());
                }
                _ => {}
            }
        }
    }

    /// Check a remote machine in the background.
    fn check(&mut self, alias: &str) {
        self.reach.insert(alias.to_string(), Reach::Checking);
        let (tx, alias) = (self.tx.clone(), alias.to_string());
        std::thread::spawn(move || {
            let reach = RemoteMachine::new(&alias).check();
            let _ = tx.send(Msg::Reach(alias, reach));
        });
    }

    /// Read a remote machine's conversations in the background.
    fn load(&mut self, alias: &str) {
        if !self.loading.insert(alias.to_string()) {
            return;
        }
        let (tx, alias) = (self.tx.clone(), alias.to_string());
        std::thread::spawn(move || {
            let m = RemoteMachine::new(&alias);
            let result = claude_store::list_sessions(&m)
                .map(|sessions| {
                    let missing = missing_projects(&m, &sessions);
                    (sessions, missing)
                })
                .map_err(|e| e.to_string());
            let _ = tx.send(Msg::Loaded(alias, result));
        });
    }

    fn on_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Reach(alias, reach) => {
                let online = reach == Reach::Online;
                self.reach.insert(alias.clone(), reach);
                if online && self.selected_machine() == Some(&alias) && !self.pane.loaded {
                    self.load(&alias);
                }
            }
            Msg::Loaded(alias, result) => {
                // Not loading any more: disconnected meanwhile.
                if !self.loading.remove(&alias) {
                    return;
                }
                let pane = match result {
                    Ok((sessions, missing)) => Pane::new(
                        Arc::new(RemoteMachine::new(&alias)),
                        sessions,
                        missing,
                        self.show_archived,
                    ),
                    Err(e) => {
                        self.reach.insert(alias.clone(), Reach::Offline(e));
                        return;
                    }
                };
                if self.selected_machine() == Some(&alias) {
                    self.pane = pane;
                    self.refresh_rows(None);
                } else {
                    self.panes.insert(alias, pane);
                }
            }
            Msg::Progress(p) => self.busy = Some(p),
            Msg::Searched(run, machine, result) => {
                if let Some(search) = &mut self.search
                    && search.run == run
                {
                    search.add(&machine, result);
                }
            }
            Msg::Merged(id, result) => {
                if let Some(r) = &mut self.review
                    && r.waiting == Some(id)
                {
                    r.waiting = None;
                    r.scroll = 0;
                    match result {
                        Ok(merged) => {
                            r.proposal = Some(Proposal {
                                merged,
                                by: "Claude",
                                vs_target: true,
                            })
                        }
                        Err(e) => r.note = Some(format!("Claude could not merge: {e}")),
                    }
                }
            }
            Msg::Transferred {
                results,
                source,
                target,
                move_it,
                memory,
            } => {
                self.busy = None;
                self.transferred(results, &source, target, move_it, memory);
            }
        }
    }

    /// Show the machine under the cursor in the machines column.
    fn select_machine(&mut self, index: usize) {
        let old = self.pane.machine.name().to_string();
        self.machine_list.select(Some(index));
        let new = self.selected_machine().unwrap_or("local").to_string();
        if old == new {
            return;
        }
        let pane = match self.panes.remove(&new) {
            Some(pane) => pane,
            None if new == "local" => unreachable!("local is always kept"),
            None => Pane::unread(&new),
        };
        let old_pane = std::mem::replace(&mut self.pane, pane);
        if old_pane.loaded || old == "local" {
            self.panes.insert(old, old_pane);
        }
        if !self.pane.loaded && self.reach.get(&new) == Some(&Reach::Online) {
            self.load(&new);
        }
        self.pane.root = tree::build(&self.pane.sessions, self.show_archived);
        self.refresh_rows(self.current_folder());
    }

    /// The selected machine's ssh alias, or `None` for `local`.
    fn selected_machine(&self) -> Option<&str> {
        let i = self.machine_list.selected().unwrap_or(0);
        i.checked_sub(1)
            .and_then(|i| self.shown.get(i))
            .map(String::as_str)
    }

    /// Move between the columns. Entering a remote machine that needs a
    /// login hands the terminal to ssh first.
    fn switch_focus(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        if self.focus == Focus::Tree {
            self.focus = Focus::Machines;
            return Ok(());
        }
        if self.pane.loaded {
            self.focus = Focus::Tree;
            return Ok(());
        }
        let Some(alias) = self.selected_machine().map(str::to_string) else {
            return Ok(());
        };
        match self.reach.get(&alias).cloned().unwrap_or(Reach::Checking) {
            Reach::Checking => self.set_status("Still checking the machine…", false),
            Reach::Online => self.set_status("Reading conversations…", false),
            Reach::NeedsLogin(_) | Reach::Offline(_) => self.login(terminal, &alias)?,
        }
        Ok(())
    }

    /// `c`: connect to the machine under the cursor.
    fn connect(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        match self.selected_machine().map(str::to_string) {
            None => self.set_status("local needs no connection.", false),
            Some(alias) if self.reach.get(&alias) == Some(&Reach::Online) => {
                self.set_status(&format!("Already connected to {alias}."), false)
            }
            Some(alias) => self.login(terminal, &alias)?,
        }
        Ok(())
    }

    /// Log in with the terminal handed to ssh, for a password or host key.
    fn login(&mut self, terminal: &mut DefaultTerminal, alias: &str) -> io::Result<()> {
        let m = RemoteMachine::new(alias);
        let ok = with_terminal(terminal, || {
            let ok = m.login()?;
            if !ok {
                println!("\nsai: could not connect. Press Enter to go back.");
                let _ = io::stdin().read_line(&mut String::new());
            }
            Ok(ok)
        })?;
        if ok {
            // The shared connection is open now, so this is quick.
            let reach = m.check();
            self.on_msg(Msg::Reach(alias.to_string(), reach));
            // Logged in, but not with a key: offer to set one up.
            if !m.key_login_works() {
                self.dialog = Some(Dialog::OfferKey {
                    alias: alias.to_string(),
                });
            }
        }
        Ok(())
    }

    /// `s`: an ssh shell on the selected machine. `sai` comes back when it exits.
    fn shell(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        let Some(alias) = self.selected_machine().map(str::to_string) else {
            self.set_status(
                "This is the local machine. Pick another machine to open a shell.",
                true,
            );
            return Ok(());
        };
        let m = RemoteMachine::new(&alias);
        with_terminal(terminal, || {
            println!("sai: ssh {alias} (exit the shell to return to sai)");
            if m.shell()? == Some(255) {
                println!("\nsai: ssh failed. Press Enter to go back.");
                let _ = io::stdin().read_line(&mut String::new());
            }
            Ok(())
        })?;
        // Logging in from the shell opens the shared connection too.
        self.check(&alias);
        self.set_status(&format!("Back from {alias}."), false);
        Ok(())
    }

    /// `K`: find this computer's key in the machine's `authorized_keys` and
    /// ask before removing it. Refuses when the server allows no password,
    /// because removing the key would lock the user out.
    fn start_remove_key(&mut self) {
        let Some(alias) = self.selected_machine().map(str::to_string) else {
            self.set_status("Pick a remote machine to remove your key from.", true);
            return;
        };
        if self.reach.get(&alias) != Some(&Reach::Online) {
            self.set_status("Connect first with c.", true);
            return;
        }
        let mine = keys::local_keys(self.local.as_ref());
        if mine.is_empty() {
            self.set_status("This computer has no public key in ~/.ssh.", true);
            return;
        }
        let m = RemoteMachine::new(&alias);
        let text = match m.read_to_string(Path::new(keys::AUTHORIZED_KEYS)) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.set_status(&format!("{alias} has no ~/.ssh/authorized_keys."), false);
                return;
            }
            Err(e) => {
                self.set_status(&format!("Cannot read authorized_keys: {e}"), true);
                return;
            }
        };
        let lines = keys::matching_lines(&text, &mine);
        if lines.is_empty() {
            self.set_status(&format!("Your key is not on {alias}."), false);
            return;
        }
        let warning = match m.auth_methods() {
            Some(methods)
                if !methods
                    .iter()
                    .any(|a| a == "password" || a == "keyboard-interactive") =>
            {
                self.set_status(
                    &format!(
                        "Not removed: {alias} allows only {}, so you would be locked out.",
                        methods.join(", ")
                    ),
                    true,
                );
                return;
            }
            Some(_) => None,
            None => Some(format!(
                "sai could not check whether {alias} allows password login. If it does not, you will be locked out."
            )),
        };
        self.dialog = Some(Dialog::RemoveKey {
            alias,
            keys: mine,
            lines,
            warning,
        });
    }

    fn remove_key(&mut self, alias: &str, mine: &[PublicKey]) {
        let m = RemoteMachine::new(alias);
        match keys::remove_from(&m, mine) {
            Err(e) => self.set_status(&format!("Not removed: {e}"), true),
            Ok(_) if m.key_login_works() => self.set_status(
                &format!("Removed, but {alias} still accepts a key from this computer."),
                true,
            ),
            Ok(_) => self.set_status(
                &format!("Removed. {alias} asks for a password from the next login."),
                false,
            ),
        }
    }

    /// Run `ssh-copy-id`, then check that key login works without the
    /// shared connection.
    fn copy_key(&mut self, terminal: &mut DefaultTerminal, alias: &str) -> io::Result<()> {
        let m = RemoteMachine::new(alias);
        let copied = with_terminal(terminal, || {
            let copied = m.copy_key();
            match &copied {
                Ok(true) => {}
                Ok(false) => println!(
                    "\nsai: ssh-copy-id failed. If you have no key yet, create one with ssh-keygen. Press Enter to go back."
                ),
                Err(e) => println!("\nsai: cannot run ssh-copy-id: {e}. Press Enter to go back."),
            }
            if !matches!(copied, Ok(true)) {
                let _ = io::stdin().read_line(&mut String::new());
            }
            Ok(matches!(copied, Ok(true)))
        })?;
        if !copied {
            self.set_status("Key login not set up.", true);
        } else if m.key_login_works() {
            self.set_status(
                &format!("Key login works: {alias} will not ask for a password again."),
                false,
            );
        } else {
            self.set_status(
                &format!("The key was copied, but {alias} still refuses key login."),
                true,
            );
        }
        Ok(())
    }

    /// `C`: close the connection to the machine under the cursor. Its
    /// conversations leave the screen; the next use logs in again.
    fn disconnect(&mut self) {
        let Some(alias) = self.selected_machine().map(str::to_string) else {
            self.set_status("local has no connection to close.", false);
            return;
        };
        let closed = RemoteMachine::new(&alias).disconnect();
        self.panes.remove(&alias);
        self.loading.remove(&alias);
        self.pane = Pane::unread(&alias);
        self.reach.insert(
            alias.clone(),
            Reach::NeedsLogin("Disconnected. Press c to connect.".to_string()),
        );
        if closed {
            self.set_status(&format!("Disconnected from {alias}."), false);
        } else {
            self.set_status(&format!("{alias} had no open connection."), false);
        }
    }

    fn machines_key(&mut self, code: KeyCode) {
        let last = self.shown.len();
        let i = self.machine_list.selected().unwrap_or(0);
        match code {
            KeyCode::Char('j') | KeyCode::Down => self.select_machine((i + 1).min(last)),
            KeyCode::Char('k') | KeyCode::Up => self.select_machine(i.saturating_sub(1)),
            KeyCode::Char('x') => match self.selected_machine() {
                None => self.set_status("local is always shown.", true),
                Some(alias) => {
                    let by_sai = self.ssh.get(alias).is_some_and(|h| h.by_sai);
                    self.dialog = Some(Dialog::Remove {
                        alias: alias.to_string(),
                        by_sai,
                    });
                }
            },
            _ => {}
        }
    }

    /// Start adding a machine: pick an ssh host, or type an address.
    fn start_add(&mut self) {
        let hosts = self
            .ssh
            .hosts
            .iter()
            .map(|h| h.alias.clone())
            .filter(|a| !self.shown.contains(a))
            .collect();
        self.dialog = Some(Dialog::Pick {
            hosts,
            list: ListState::default().with_selected(Some(0)),
        });
    }

    /// Handle a key in a dialog. The dialog is put back unless it ended.
    fn dialog_key(&mut self, dialog: Dialog, code: KeyCode) {
        if code == KeyCode::Esc {
            self.set_status("Cancelled.", false);
            return;
        }
        let next = match dialog {
            Dialog::Pick { hosts, mut list } => {
                let i = list.selected().unwrap_or(0);
                match code {
                    KeyCode::Char('j') | KeyCode::Down => {
                        list.select(Some((i + 1).min(hosts.len())))
                    }
                    KeyCode::Char('k') | KeyCode::Up => list.select(Some(i.saturating_sub(1))),
                    KeyCode::Enter if i == 0 => {
                        self.dialog = Some(Dialog::Address {
                            text: String::new(),
                        });
                        return;
                    }
                    KeyCode::Enter => {
                        let alias = hosts[i - 1].clone();
                        let options = self
                            .ssh
                            .get(&alias)
                            .map(machines::copy_options)
                            .unwrap_or_default();
                        self.dialog = Some(Dialog::Nickname {
                            text: String::new(),
                            host: Some(alias),
                            options,
                        });
                        return;
                    }
                    _ => {}
                }
                Dialog::Pick { hosts, list }
            }
            Dialog::Address { mut text } => {
                if code == KeyCode::Enter {
                    match machines::parse_target(&text) {
                        Some(options) => {
                            self.dialog = Some(Dialog::Nickname {
                                text: String::new(),
                                host: None,
                                options,
                            });
                            return;
                        }
                        None => self.set_status(
                            "Type it as user@host:port, for example apu@10.0.0.5:22.",
                            true,
                        ),
                    }
                } else {
                    edit_text(&mut text, code);
                }
                Dialog::Address { text }
            }
            Dialog::Nickname {
                mut text,
                host,
                options,
            } => {
                if code != KeyCode::Enter {
                    edit_text(&mut text, code);
                    Dialog::Nickname {
                        text,
                        host,
                        options,
                    }
                } else if text.is_empty() {
                    match host {
                        // No nickname: show the ssh host under its own name.
                        Some(alias) => return self.show_machine(alias, None),
                        None => {
                            self.set_status("Give the new machine a nickname.", true);
                            Dialog::Nickname {
                                text,
                                host,
                                options,
                            }
                        }
                    }
                } else if let Some(why) = machines::check_alias(&self.ssh, &text) {
                    self.set_status(&format!("Cannot use \"{text}\": {why}."), true);
                    Dialog::Nickname {
                        text,
                        host,
                        options,
                    }
                } else if !self.ssh.includes_sai_conf {
                    Dialog::AskInclude {
                        alias: text,
                        options,
                    }
                } else {
                    return self.write_machine(text, options);
                }
            }
            Dialog::AskInclude { alias, options } => {
                if !matches!(code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    self.set_status("Not changed, so the nickname is not saved.", true);
                    return;
                }
                match machines::add_include(self.local.as_ref()) {
                    Ok(_) => return self.write_machine(alias, options),
                    Err(e) => {
                        self.set_status(&format!("Cannot change ~/.ssh/config: {e}"), true);
                        return;
                    }
                }
            }
            // Handled in `run`, which can hand the terminal over.
            Dialog::OfferKey { .. } => return,
            Dialog::RemoveKey { alias, keys, .. } => {
                if matches!(code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    self.remove_key(&alias, &keys);
                } else {
                    self.set_status("Cancelled.", false);
                }
                return;
            }
            Dialog::Remove { alias, by_sai } => {
                if matches!(code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    self.remove_machine(&alias, by_sai);
                } else {
                    self.set_status("Cancelled.", false);
                }
                return;
            }
        };
        self.dialog = Some(next);
    }

    /// Write a nickname to sai.conf and show it.
    fn write_machine(&mut self, alias: String, options: Vec<String>) {
        match machines::add_host(self.local.as_ref(), &alias, &options) {
            Ok(()) => {
                self.ssh = machines::read_ssh_config(self.local.as_ref());
                let note = format!("`ssh {alias}` works in your shell too.");
                self.show_machine(alias, Some(note));
            }
            Err(e) => self.set_status(&format!("Cannot write ~/{}: {e}", machines::SAI_CONF), true),
        }
    }

    /// Add a machine to the list and save the list.
    fn show_machine(&mut self, alias: String, note: Option<String>) {
        self.shown.push(alias.clone());
        self.check(&alias);
        self.select_machine(self.shown.len());
        self.focus = Focus::Machines;
        match machines::save_shown(self.local.as_ref(), &self.shown) {
            Ok(()) => {
                let mut text = format!("Added {alias}.");
                if let Some(note) = note {
                    text = format!("{text} {note}");
                }
                self.set_status(&text, false);
            }
            Err(e) => self.set_status(&format!("Cannot save the machine list: {e}"), true),
        }
    }

    fn remove_machine(&mut self, alias: &str, by_sai: bool) {
        if by_sai && let Err(e) = machines::remove_host(self.local.as_ref(), alias) {
            self.set_status(
                &format!("Cannot change ~/{}: {e}", machines::SAI_CONF),
                true,
            );
            return;
        }
        self.ssh = machines::read_ssh_config(self.local.as_ref());
        // Show local, so the removed machine's pane is not on screen.
        self.select_machine(0);
        self.shown.retain(|a| a != alias);
        self.panes.remove(alias);
        self.reach.remove(alias);
        match machines::save_shown(self.local.as_ref(), &self.shown) {
            Ok(()) => self.set_status(&format!("Removed {alias}."), false),
            Err(e) => self.set_status(&format!("Cannot save the machine list: {e}"), true),
        }
    }

    /// Conversations an action works on: the selection, or the one under the cursor.
    fn targets(&self) -> Vec<Session> {
        if !self.pane.marked.is_empty() {
            return self
                .pane
                .sessions
                .iter()
                .filter(|s| self.pane.marked.contains(&s.file))
                .cloned()
                .collect();
        }
        match self.pane.rows.get(self.selected()) {
            Some(Row::Session { index, .. }) => vec![self.pane.sessions[*index].clone()],
            _ => Vec::new(),
        }
    }

    /// Start an action. Delete, and any action on a selection, asks first
    /// with a dry-run list. Archive and restore of one conversation do not:
    /// they can be undone.
    fn request(&mut self, action: Action) {
        self.request_for(action, self.targets());
    }

    /// Start an action on these conversations.
    fn request_for(&mut self, action: Action, targets: Vec<Session>) {
        self.request_on(self.pane.machine.clone(), action, targets);
    }

    /// Start an action on conversations on `machine`.
    fn request_on(&mut self, machine: Arc<dyn Machine>, action: Action, targets: Vec<Session>) {
        let picked = !targets.is_empty();
        let targets: Vec<Session> = targets
            .into_iter()
            .filter(|s| action.applies_to(s))
            .collect();
        if targets.is_empty() {
            let why = match action {
                Action::Archive if picked => "It is already archived.",
                Action::Restore if picked => "It is not archived.",
                Action::Restore => "Select an archived conversation first.",
                _ => "Select a conversation first.",
            };
            self.set_status(why, true);
            return;
        }
        if action == Action::Delete || !self.pane.marked.is_empty() {
            self.confirm = Some(Confirm {
                machine,
                action,
                targets,
            });
        } else {
            self.run_action(machine, action, targets);
        }
    }

    fn run_action(&mut self, machine: Arc<dyn Machine>, action: Action, targets: Vec<Session>) {
        let near = targets[0].project_path.clone();
        let mut done = 0;
        let mut failed = Vec::new();
        for s in &targets {
            let m = machine.as_ref();
            let result = match action {
                Action::Archive => ops::archive(m, s),
                Action::Restore => ops::restore(m, s),
                Action::Delete => ops::delete(m, s),
            };
            match result {
                Ok(()) => done += 1,
                Err(e) => failed.push(format!("\"{}\": {e}", s.title)),
            }
        }
        self.refresh_machine(machine.name(), &near);
        self.search_again();
        let message = match (done, failed.as_slice()) {
            (_, []) if targets.len() == 1 => format!("{}: {}", action.done(), targets[0].title),
            (n, []) => format!("{} {n} conversations.", action.done()),
            (0, [one]) => format!("Cannot {} {one}", action.verb()),
            (n, errors) => format!(
                "{} {n}; {} failed. First: {}",
                action.done(),
                errors.len(),
                errors[0]
            ),
        };
        self.set_status(&message, !failed.is_empty());
    }

    /// Run `claude --resume <id>` in the project folder of the conversation
    /// under the cursor. The terminal is handed to Claude until it exits.
    fn resume(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        let s = match self.pane.rows.get(self.selected()) {
            Some(Row::Session { index, .. }) => self.pane.sessions[*index].clone(),
            _ => {
                self.set_status("Select a conversation to resume.", true);
                return Ok(());
            }
        };
        let machine = self.pane.machine.name().to_string();
        self.resume_session(terminal, &machine, s)
    }

    /// Run `claude --resume` for `s` on `machine`.
    fn resume_session(
        &mut self,
        terminal: &mut DefaultTerminal,
        machine: &str,
        s: Session,
    ) -> io::Result<()> {
        let why_not = if s.archived {
            Some("it is archived. Press u to restore it first.")
        } else if s.open {
            Some("it is already open in a running Claude.")
        } else if machine == self.pane.machine.name() && self.pane.missing.contains(&s.project_path)
        {
            Some("its project folder no longer exists.")
        } else {
            None
        };
        if let Some(why) = why_not {
            self.set_status(&format!("Cannot resume: {why}"), true);
            return Ok(());
        }

        if machine != "local" {
            return self.resume_remote(terminal, machine, &s);
        }
        let result = with_terminal(terminal, || {
            Ok(std::process::Command::new("claude")
                .arg("--resume")
                .arg(&s.id)
                .current_dir(&s.project_path)
                .status())
        })?;

        self.refresh_machine("local", &s.project_path);
        match result {
            Ok(status) if status.success() => {
                self.set_status(&format!("Back from Claude: {}", s.title), false)
            }
            Ok(status) => self.set_status(&format!("Claude exited with {status}."), true),
            Err(e) => self.set_status(&format!("Cannot start claude: {e}"), true),
        }
        Ok(())
    }

    /// Start the search typed in the search box on every machine in the
    /// machines column, each in the background. A machine that is not
    /// connected is skipped and marked. The archive is searched too when
    /// archived conversations are shown.
    fn run_search(&mut self, search: &mut Search) {
        self.searches += 1;
        search.run = self.searches;
        search.typing = false;
        search.want = search
            .selected()
            .map(|f| (f.machine.clone(), f.session.id.clone()));
        search.found.clear();
        search.machines.clear();
        let mut names = vec!["local".to_string()];
        names.extend(self.shown.iter().cloned());
        for name in names {
            let skip = match self.reach.get(&name) {
                _ if name == "local" => None,
                Some(Reach::Online) => None,
                Some(Reach::Checking) => Some("still being checked; search again".to_string()),
                Some(Reach::NeedsLogin(_)) => Some("needs a login: c connects".to_string()),
                Some(Reach::Offline(why)) => Some(format!("cannot reach: {why}")),
                None => Some("not checked: r checks it".to_string()),
            };
            if let Some(why) = skip {
                search.machines.push((name, Searched::Skipped(why)));
                continue;
            }
            search.machines.push((name.clone(), Searched::Running));
            let machine = self.machine_named(&name);
            let read = self.read_sessions(&name);
            let (tx, run) = (self.tx.clone(), self.searches);
            let (phrase, archived) = (search.phrase.clone(), self.show_archived);
            std::thread::spawn(move || {
                let result = search_machine(machine.as_ref(), &phrase, archived, read);
                let _ = tx.send(Msg::Searched(run, name, result.map_err(|e| e.to_string())));
            });
        }
        search.rebuild();
    }

    /// After an action, run the open search again so its results are current.
    fn search_again(&mut self) {
        if let Some(mut search) = self.search.take() {
            if !search.typing {
                self.run_search(&mut search);
            }
            self.search = Some(search);
        }
    }

    /// A key in the search box or the results.
    fn search_key(
        &mut self,
        terminal: &mut DefaultTerminal,
        mut search: Search,
        code: KeyCode,
    ) -> io::Result<()> {
        if search.typing {
            match code {
                KeyCode::Esc => return Ok(()),
                KeyCode::Enter if search.phrase.trim().is_empty() => return Ok(()),
                KeyCode::Enter => self.run_search(&mut search),
                code => edit_text(&mut search.phrase, code),
            }
            self.search = Some(search);
            return Ok(());
        }
        let selected = search
            .selected()
            .map(|f| (f.machine.clone(), f.session.clone()));
        let i = search.list.selected().unwrap_or(0);
        match code {
            KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
            KeyCode::Char('/') => search.typing = true,
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(next) = (i + 1..search.rows.len())
                    .find(|&n| matches!(search.rows[n], SearchRow::Found(_)))
                {
                    search.list.select(Some(next));
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(prev) = (0..i)
                    .rev()
                    .find(|&n| matches!(search.rows[n], SearchRow::Found(_)))
                {
                    search.list.select(Some(prev));
                }
            }
            KeyCode::Enter
            | KeyCode::Char('a')
            | KeyCode::Char('u')
            | KeyCode::Char('d')
            | KeyCode::Char('t') => {
                // The action may read the search again, so put it back first.
                self.search = Some(search);
                let Some((name, s)) = selected else {
                    return Ok(());
                };
                let machine = self.machine_named(&name);
                match code {
                    KeyCode::Enter => {
                        self.resume_session(terminal, &name, s)?;
                        self.search_again();
                    }
                    KeyCode::Char('a') => self.request_on(machine, Action::Archive, vec![s]),
                    KeyCode::Char('u') => self.request_on(machine, Action::Restore, vec![s]),
                    KeyCode::Char('t') => self.start_transfer_of(machine, vec![s]),
                    _ => self.request_on(machine, Action::Delete, vec![s]),
                }
                return Ok(());
            }
            _ => {}
        }
        self.search = Some(search);
        Ok(())
    }

    /// Resume on a remote machine over `ssh -t`.
    fn resume_remote(
        &mut self,
        terminal: &mut DefaultTerminal,
        alias: &str,
        s: &Session,
    ) -> io::Result<()> {
        let m = RemoteMachine::new(alias);
        let code = with_terminal(terminal, || {
            println!("sai: claude --resume on {alias}…");
            let code = m.resume(&s.project_path, &s.id);
            let why = match &code {
                Ok(Some(0)) => None,
                Ok(Some(127)) => Some(format!(
                    "claude was not found on {alias}. Is it installed and on the login PATH?"
                )),
                Ok(Some(255)) => Some(format!("ssh to {alias} failed.")),
                Ok(_) => None,
                Err(e) => Some(format!("cannot run ssh: {e}")),
            };
            if let Some(why) = why {
                println!("\nsai: {why} Press Enter to go back.");
                let _ = io::stdin().read_line(&mut String::new());
            }
            Ok(code)
        })?;
        self.refresh_machine(alias, &s.project_path);
        match code {
            Ok(Some(0)) => {
                self.set_status(&format!("Back from Claude on {alias}: {}", s.title), false)
            }
            Ok(Some(127)) => self.set_status(&format!("claude was not found on {alias}."), true),
            Ok(Some(c)) => {
                self.set_status(&format!("Claude on {alias} exited with code {c}."), true)
            }
            Ok(None) => self.set_status("Claude was stopped by a signal.", true),
            Err(e) => self.set_status(&format!("Cannot run ssh: {e}"), true),
        }
        Ok(())
    }

    /// Select or unselect the conversation under the cursor, or all
    /// conversations of the folder under the cursor.
    fn toggle_mark(&mut self) {
        let files: Vec<PathBuf> = match self.pane.rows.get(self.selected()) {
            Some(Row::Session { index, .. }) => vec![self.pane.sessions[*index].file.clone()],
            Some(Row::Folder { path, .. }) => self
                .pane
                .sessions
                .iter()
                .filter(|s| &s.project_path == path && (self.show_archived || !s.archived))
                .map(|s| s.file.clone())
                .collect(),
            None => Vec::new(),
        };
        if files.iter().all(|f| self.pane.marked.contains(f)) {
            for f in &files {
                self.pane.marked.remove(f);
            }
        } else {
            self.pane.marked.extend(files);
        }
        if matches!(
            self.pane.rows.get(self.selected()),
            Some(Row::Session { .. })
        ) {
            self.move_by(1);
        }
    }

    /// Select every conversation in projects whose folder is missing.
    fn mark_missing(&mut self) {
        let files: Vec<PathBuf> = self
            .pane
            .sessions
            .iter()
            .filter(|s| self.pane.missing.contains(&s.project_path))
            .filter(|s| self.show_archived || !s.archived)
            .map(|s| s.file.clone())
            .collect();
        let n = files.len();
        self.pane.marked.extend(files);
        self.set_status(
            &format!(
                "Selected {n} conversation{} in projects with a missing folder.",
                plural(n)
            ),
            false,
        );
    }

    /// Start a transfer of the selection, or of the conversation under the
    /// cursor: first choose the target machine.
    fn start_transfer(&mut self) {
        self.start_transfer_of(self.pane.machine.clone(), self.targets());
    }

    /// Start a transfer of `sessions` on `source`: first choose the target.
    fn start_transfer_of(&mut self, source: Arc<dyn Machine>, sessions: Vec<Session>) {
        let sessions: Vec<Session> = sessions.into_iter().filter(|s| !s.archived).collect();
        if sessions.is_empty() {
            self.set_status("Select a conversation that is not archived first.", true);
            return;
        }
        let mut machines = vec!["local".to_string()];
        machines.extend(self.shown.iter().cloned());
        let here = machines
            .iter()
            .position(|m| m == source.name())
            .unwrap_or(0);
        self.transfer = Some(Transfer {
            source,
            sessions,
            machines,
            machine_list: ListState::default().with_selected(Some(here)),
            target: None,
            folder: String::new(),
            entries: Vec::new(),
            list: ListState::default(),
            plans: None,
            memory: false,
        });
    }

    /// Open the folder browser on the chosen machine, at the project folder
    /// of the first conversation, or the nearest folder above it that exists.
    fn choose_target(&mut self, t: &mut Transfer) {
        let i = t.machine_list.selected().unwrap_or(0);
        let name = t.machines[i].clone();
        let target: Arc<dyn Machine> = if name == t.source.name() {
            t.source.clone()
        } else if name == "local" {
            self.local.clone()
        } else if self.reach.get(&name) == Some(&Reach::Online) {
            Arc::new(RemoteMachine::new(&name))
        } else {
            self.set_status(
                &format!("Connect to {name} first: c in the machines column."),
                true,
            );
            return;
        };
        let project = t.sessions[0].project_path.clone();
        let mut folder = Path::new(&project);
        while !folder.is_absolute() || !target.exists(folder) {
            match folder.parent() {
                Some(parent) => folder = parent,
                None => {
                    folder = Path::new("/");
                    break;
                }
            }
        }
        t.folder = folder.to_string_lossy().into_owned();
        t.target = Some(target);
        self.browse(t, None);
    }

    /// List the browser's folder, with the cursor on `select` if given.
    fn browse(&mut self, t: &mut Transfer, select: Option<&str>) {
        let Some(target) = t.target.clone() else {
            return;
        };
        match target.list_dir(Path::new(&t.folder)) {
            Ok(entries) => {
                let mut names: Vec<String> = entries
                    .into_iter()
                    .filter(|e| e.is_dir && !e.name.starts_with('.'))
                    .map(|e| e.name)
                    .collect();
                names.sort_by_key(|n| n.to_lowercase());
                t.entries = names;
            }
            Err(e) => {
                t.entries = Vec::new();
                self.set_status(&format!("Cannot list {}: {e}", t.folder), true);
            }
        }
        let i = select
            .and_then(|name| t.entries.iter().position(|n| n == name))
            .unwrap_or(0);
        t.list.select((!t.entries.is_empty()).then_some(i));
    }

    fn transfer_key(&mut self, mut t: Transfer, code: KeyCode) {
        if let Some(plans) = t.plans.take() {
            let target = t.target.clone().expect("a plan has a target");
            let memory = t.memory.then(|| t.folder.clone());
            let source = t.source.clone();
            match code {
                KeyCode::Char(' ') => {
                    t.memory = !t.memory;
                    t.plans = Some(plans);
                    self.transfer = Some(t);
                }
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.run_transfer(source, plans, target, false, memory)
                }
                KeyCode::Char('m') | KeyCode::Char('M') => {
                    self.run_transfer(source, plans, target, true, memory)
                }
                _ => self.set_status("Transfer cancelled.", false),
            }
            return;
        }
        if t.target.is_none() {
            let i = t.machine_list.selected().unwrap_or(0);
            match code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.set_status("Transfer cancelled.", false);
                    return;
                }
                KeyCode::Char('j') | KeyCode::Down if i + 1 < t.machines.len() => {
                    t.machine_list.select(Some(i + 1))
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    t.machine_list.select(Some(i.saturating_sub(1)))
                }
                KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => self.choose_target(&mut t),
                _ => {}
            }
            self.transfer = Some(t);
            return;
        }
        let i = t.list.selected().unwrap_or(0);
        match code {
            // Back to choosing the machine.
            KeyCode::Esc => t.target = None,
            KeyCode::Char('q') => {
                self.set_status("Transfer cancelled.", false);
                return;
            }
            KeyCode::Char('j') | KeyCode::Down if i + 1 < t.entries.len() => {
                t.list.select(Some(i + 1))
            }
            KeyCode::Char('k') | KeyCode::Up => t.list.select(Some(i.saturating_sub(1))),
            KeyCode::Char('l') | KeyCode::Right => {
                if let Some(name) = t.entries.get(i) {
                    t.folder = Path::new(&t.folder)
                        .join(name)
                        .to_string_lossy()
                        .into_owned();
                    self.browse(&mut t, None);
                }
            }
            KeyCode::Char('h') | KeyCode::Left => {
                let path = PathBuf::from(&t.folder);
                if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
                    let name = name.to_string_lossy().into_owned();
                    t.folder = parent.to_string_lossy().into_owned();
                    self.browse(&mut t, Some(&name));
                }
            }
            KeyCode::Enter => {
                let source = t.source.clone();
                let target = t.target.clone().expect("browsing has a target");
                t.plans = Some(
                    t.sessions
                        .iter()
                        .map(|s| {
                            let plan =
                                transfer::plan(source.as_ref(), s, target.as_ref(), &t.folder)
                                    .map_err(|e| e.to_string());
                            (s.clone(), plan)
                        })
                        .collect(),
                );
            }
            _ => {}
        }
        self.transfer = Some(t);
    }

    /// Carry out a confirmed plan, as a copy or a move, in the background,
    /// with a progress bar. The user saw any "older" warning in the plan.
    /// With `memory` (the target folder), the projects' memory is copied
    /// too, after the conversations; it is copied, never moved.
    fn run_transfer(
        &mut self,
        source: Arc<dyn Machine>,
        plans: Vec<(Session, Result<Plan, String>)>,
        target: Arc<dyn Machine>,
        move_it: bool,
        memory: Option<String>,
    ) {
        let tx = self.tx.clone();
        let count = plans.len();
        let first = Progress {
            move_it,
            index: 1,
            count,
            title: plans[0].0.title.clone(),
            done: 0,
            total: 0,
        };
        self.busy = Some(first.clone());
        std::thread::spawn(move || {
            let target_arc = target.clone();
            let (source, target) = (source.as_ref(), target.as_ref());
            let total = plans
                .iter()
                .filter(|(_, p)| p.is_ok())
                .map(|(s, _)| transfer::transfer_size(source, s))
                .sum();
            let done = std::cell::Cell::new(0u64);
            let mut results = Vec::new();
            for (i, (s, plan)) in plans.iter().enumerate() {
                let progress = |done: u64| Progress {
                    index: i + 1,
                    title: s.title.clone(),
                    done,
                    total,
                    ..first.clone()
                };
                let _ = tx.send(Msg::Progress(progress(done.get())));
                let on_bytes = |n: u64| {
                    done.set(done.get() + n);
                    let _ = tx.send(Msg::Progress(progress(done.get())));
                };
                let result = match plan {
                    Ok(p) if move_it => {
                        transfer::execute_move_with(source, p, target, true, &on_bytes)
                    }
                    Ok(p) => transfer::execute_with(source, p, target, true, &on_bytes),
                    Err(e) => Err(ops::OpError::Io(io::Error::other(e.clone()))),
                };
                results.push((s.title.clone(), result.map_err(|e| e.to_string())));
            }
            let memory = memory.map(|folder| copy_memory(source, &plans, target, &folder));
            let _ = tx.send(Msg::Transferred {
                results,
                source: source.name().to_string(),
                target: target_arc,
                move_it,
                memory,
            });
        });
    }

    /// Report a finished transfer and read the changed machines again.
    fn transferred(
        &mut self,
        results: Vec<(String, Result<Done, String>)>,
        source: &str,
        target_machine: Arc<dyn Machine>,
        move_it: bool,
        memory: Option<MemoryOutcome>,
    ) {
        let target = target_machine.name().to_string();
        let target = target.as_str();
        let done: Vec<&Done> = results
            .iter()
            .filter_map(|(_, r)| r.as_ref().ok())
            .collect();
        let failed: Vec<String> = results
            .iter()
            .filter_map(|(title, r)| r.as_ref().err().map(|e| format!("\"{title}\": {e}")))
            .collect();
        let count = |f: fn(&Done) -> bool| done.iter().filter(|d| f(d)).count();
        let mut parts = Vec::new();
        for (n, what) in [
            (count(|d| *d == Done::Copied), "copied"),
            (count(|d| *d == Done::Replaced), "replaced"),
            (count(|d| matches!(d, Done::KeptBoth(_))), "kept both"),
            (count(|d| *d == Done::Same), "already there"),
        ] {
            if n > 0 {
                parts.push(format!("{n} {what}"));
            }
        }
        let verb = if move_it { "Move" } else { "Transfer" };
        let mut message = format!("{verb} to {target}: {}.", parts.join(", "));
        if parts.is_empty() {
            message = "Nothing transferred.".to_string();
        } else if move_it {
            message.push_str(" Originals archived.");
        }
        if let Some(first) = failed.first() {
            message.push_str(&format!(" {} failed. First: {first}", failed.len()));
        }
        let mut memory_failed = false;
        if let Some(m) = memory {
            let mut parts = Vec::new();
            for (n, what) in [
                (m.copied, "copied"),
                (m.same, "already there"),
                (m.differ.len(), "differ"),
            ] {
                if n > 0 {
                    parts.push(format!("{n} {what}"));
                }
            }
            if parts.is_empty() {
                parts.push("none to copy".to_string());
            }
            message.push_str(&format!(" Memory: {}.", parts.join(", ")));
            if let Some(first) = m.failed.first() {
                memory_failed = true;
                message.push_str(&format!(" {} failed. First: {first}", m.failed.len()));
            }
            if !m.differ.is_empty() {
                self.review = Some(Review {
                    files: m.differ,
                    index: 0,
                    scroll: 0,
                    source: source.to_string(),
                    target: target_machine.clone(),
                    kept_both: 0,
                    kept_target: 0,
                    merged: 0,
                    failed: Vec::new(),
                    waiting: None,
                    asked: 0,
                    proposal: None,
                    draft: None,
                    note: None,
                });
            }
        }
        self.pane.marked.clear();
        let near = self.current_folder().unwrap_or_default();
        self.reload(&near);
        self.forget_target(target);
        self.forget_target(source);
        self.search_again();
        self.set_status(&message, !failed.is_empty() || memory_failed);
    }

    /// A key while choosing what happens to a memory file that differs.
    fn review_key(&mut self, mut r: Review, code: KeyCode) {
        let scroll = |r: &mut Review| match code {
            KeyCode::Char('j') | KeyCode::Down => r.scroll = r.scroll.saturating_add(1),
            KeyCode::Char('k') | KeyCode::Up => r.scroll = r.scroll.saturating_sub(1),
            _ => {}
        };
        if r.waiting.is_some() {
            // Only Esc: stop waiting for Claude.
            if code == KeyCode::Esc {
                r.waiting = None;
                r.note = Some("Stopped waiting for Claude.".to_string());
            }
            self.review = Some(r);
            return;
        }
        if let Some(mut p) = r.proposal.take() {
            match code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    let file = &r.files[r.index];
                    let stamp = memory::stamp(SystemTime::now());
                    match memory::save_merge(file, &r.source, r.target.as_ref(), &p.merged, &stamp)
                    {
                        Ok(_) => {
                            r.merged += 1;
                            r.next();
                        }
                        Err(e) => {
                            r.note = Some(format!("Not saved: {e}"));
                            r.proposal = Some(p);
                        }
                    }
                }
                KeyCode::Tab => {
                    p.vs_target = !p.vs_target;
                    r.scroll = 0;
                    r.proposal = Some(p);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    r.scroll = 0;
                    r.note = Some("Merge not saved.".to_string());
                }
                _ => {
                    scroll(&mut r);
                    r.proposal = Some(p);
                }
            }
            return self.end_review(r);
        }
        let file = &r.files[r.index];
        match code {
            KeyCode::Char('b') | KeyCode::Char('B') => {
                match memory::keep_both(file, &r.source, r.target.as_ref()) {
                    Ok(_) => r.kept_both += 1,
                    Err(e) => r.failed.push(format!("{}: {e}", file.name)),
                }
                r.next();
            }
            KeyCode::Char('t') | KeyCode::Char('T') => {
                r.kept_target += 1;
                r.next();
            }
            KeyCode::Char('c') | KeyCode::Char('C') => {
                r.asked += 1;
                r.waiting = Some(r.asked);
                r.note = None;
                let (id, tx) = (r.asked, self.tx.clone());
                let (name, source) = (file.name.clone(), r.source.clone());
                let target = r.target.name().to_string();
                let (ours, theirs) = (file.target_bytes.clone(), file.source_bytes.clone());
                std::thread::spawn(move || {
                    let result = memory::merge_with_claude(&name, &target, &ours, &source, &theirs);
                    let _ = tx.send(Msg::Merged(id, result.map_err(|e| e.to_string())));
                });
            }
            // Keep the target's version of this file and every one left.
            KeyCode::Esc => {
                r.kept_target += r.files.len() - r.index;
                r.index = r.files.len();
            }
            _ => scroll(&mut r),
        }
        self.end_review(r)
    }

    /// Merge by hand: both copies with markers in the user's editor. The
    /// result is shown as a diff and saved only after yes.
    fn merge_yourself(&mut self, terminal: &mut DefaultTerminal, mut r: Review) -> io::Result<()> {
        let file = &r.files[r.index];
        let text = match r.draft.take() {
            Some(draft) => draft,
            None => memory::conflict_text(
                &file.target_bytes,
                &file.source_bytes,
                &format!("{}'s copy", r.target.name()),
                &format!("the copy from {}", r.source),
            )
            .into_bytes(),
        };
        match edit_in_editor(terminal, &file.name, &text) {
            Ok(edited) if memory::has_markers(&edited) => {
                r.draft = Some(edited);
                r.note = Some(
                    "Markers (<<<<<<< or >>>>>>>) are still there. Press e to edit again."
                        .to_string(),
                );
            }
            Ok(edited) => {
                r.note = None;
                r.scroll = 0;
                r.proposal = Some(Proposal {
                    merged: edited,
                    by: "you",
                    vs_target: true,
                });
            }
            Err(e) => r.note = Some(format!("Could not run the editor: {e}")),
        }
        self.review = Some(r);
        Ok(())
    }

    /// Keep reviewing while files are left; else say what happened.
    fn end_review(&mut self, r: Review) {
        if r.index < r.files.len() {
            self.review = Some(r);
            return;
        }
        let target = r.target.name();
        let mut parts = Vec::new();
        if r.merged > 0 {
            parts.push(format!(
                "{} merged (originals archived on {target})",
                r.merged
            ));
        }
        if r.kept_both > 0 {
            parts.push(format!(
                "{} kept both (saved as sai-movefrom-{}-…)",
                r.kept_both, r.source
            ));
        }
        if r.kept_target > 0 {
            parts.push(format!("{} kept {target}'s", r.kept_target));
        }
        let mut message = format!("Memory: {}.", parts.join(", "));
        if let Some(first) = r.failed.first() {
            message.push_str(&format!(" {} failed. First: {first}", r.failed.len()));
        }
        self.set_status(&message, !r.failed.is_empty());
    }

    /// After a change on `machine`: read the shown machine again near
    /// `near`, or forget another machine's list so it is read when next shown.
    fn refresh_machine(&mut self, machine: &str, near: &str) {
        if machine == self.pane.machine.name() {
            self.pane.marked.clear();
            self.reload(near);
        } else {
            self.forget_target(machine);
        }
    }

    /// A machine by name: the shown one, `local`, a read one, or a new
    /// connection to a remote.
    fn machine_named(&self, name: &str) -> Arc<dyn Machine> {
        if name == self.pane.machine.name() {
            self.pane.machine.clone()
        } else if name == "local" {
            self.local.clone()
        } else if let Some(pane) = self.panes.get(name) {
            pane.machine.clone()
        } else {
            Arc::new(RemoteMachine::new(name))
        }
    }

    /// A machine's conversations, if they have been read.
    fn read_sessions(&self, name: &str) -> Option<Vec<Session>> {
        let pane = if name == self.pane.machine.name() {
            Some(&self.pane)
        } else {
            self.panes.get(name)
        };
        pane.filter(|p| p.loaded).map(|p| p.sessions.clone())
    }

    /// After a transfer, the target machine's list is out of date. A remote
    /// machine is read again when it is next shown; `local` is read now.
    fn forget_target(&mut self, name: &str) {
        if name == self.pane.machine.name() {
            return;
        }
        if name != "local" {
            self.panes.remove(name);
            return;
        }
        if let Ok(sessions) = claude_store::list_sessions(self.local.as_ref()) {
            let missing = missing_projects(self.local.as_ref(), &sessions);
            let pane = Pane::new(self.local.clone(), sessions, missing, self.show_archived);
            self.panes.insert(name.to_string(), pane);
        }
    }

    /// The folder under the cursor, or the project of the conversation under it.
    fn current_folder(&self) -> Option<String> {
        match self.pane.rows.get(self.selected())? {
            Row::Folder { path, .. } => Some(path.clone()),
            Row::Session { index, .. } => Some(self.pane.sessions[*index].project_path.clone()),
        }
    }

    fn set_status(&mut self, text: &str, error: bool) {
        self.status = Some((text.to_string(), error));
    }

    /// Check the selected machine again and re-read its conversations.
    /// A remote machine is read in the background.
    fn refresh(&mut self) {
        match self.selected_machine().map(str::to_string) {
            None => {
                let near = self.current_folder().unwrap_or_default();
                self.reload(&near);
                self.set_status("Refreshed.", false);
            }
            Some(alias) => {
                self.pane = Pane::unread(&alias);
                self.focus = Focus::Machines;
                self.check(&alias);
            }
        }
    }

    /// Read the sessions again after a change, keeping the cursor near `near`.
    fn reload(&mut self, near: &str) {
        match claude_store::list_sessions(self.pane.machine.as_ref()) {
            Ok(sessions) => {
                self.pane.missing = missing_projects(self.pane.machine.as_ref(), &sessions);
                self.pane.sessions = sessions;
                self.pane.root = tree::build(&self.pane.sessions, self.show_archived);
                self.refresh_rows(Some(near.to_string()));
            }
            Err(e) => self.set_status(&format!("Cannot read conversations: {e}"), true),
        }
    }

    fn selected(&self) -> usize {
        self.pane.list.selected().unwrap_or(0)
    }

    fn move_by(&mut self, delta: isize) {
        let last = self.pane.rows.len().saturating_sub(1) as isize;
        let next = (self.selected() as isize + delta).clamp(0, last);
        self.pane.list.select(Some(next as usize));
    }

    /// Rebuild the visible rows. Keep the cursor on folder `keep`, or go to the top.
    fn refresh_rows(&mut self, keep: Option<String>) {
        self.pane.rows = tree::rows(
            &self.pane.root,
            &View {
                collapsed: &self.pane.collapsed,
                missing: &self.pane.missing,
                only_missing: self.only_missing,
            },
        );
        let at = keep.and_then(|path| {
            self.pane
                .rows
                .iter()
                .position(|r| matches!(r, Row::Folder { path: p, .. } if *p == path))
        });
        self.pane.list.select(Some(at.unwrap_or(0)));
    }

    fn expand(&mut self) {
        if let Some(Row::Folder {
            path,
            expanded: false,
            ..
        }) = self.pane.rows.get(self.selected()).cloned()
        {
            self.pane.collapsed.remove(&path);
            self.refresh_rows(Some(path));
        }
    }

    fn collapse(&mut self) {
        let i = self.selected();
        match self.pane.rows.get(i).cloned() {
            Some(Row::Folder {
                path,
                expanded: true,
                ..
            }) => {
                self.pane.collapsed.insert(path.clone());
                self.refresh_rows(Some(path));
            }
            Some(row) => {
                // Go to the parent folder.
                let depth = row.depth();
                if let Some(parent) = self.pane.rows[..i].iter().rposition(|r| r.depth() < depth) {
                    self.pane.list.select(Some(parent));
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

        self.draw_machines(f, machines);
        if let Some(alias) = self.selected_machine()
            && !self.pane.loaded
        {
            let alias = alias.to_string();
            self.draw_remote(f, &alias, tree_area, preview);
            if let Some(dialog) = &self.dialog {
                self.draw_dialog(f, dialog);
            }
            if self.help {
                self.draw_help(f);
            }
            return;
        }

        let items: Vec<ListItem> = self.pane.rows.iter().map(|r| self.row_item(r)).collect();
        let mut filters = String::new();
        if self.only_missing {
            filters.push_str(" · missing only");
        }
        if self.show_archived {
            filters.push_str(" · with archived");
        }
        if !self.pane.marked.is_empty() {
            filters.push_str(&format!(" · {} selected", self.pane.marked.len()));
        }
        let active = self.pane.sessions.iter().filter(|s| !s.archived).count();
        let title = format!(
            " {}: {active} conversation{}{filters} · ? help ",
            self.pane.machine.name(),
            plural(active)
        );
        let mut block = Block::bordered().title(title);
        if let Some((text, error)) = &self.status {
            let color = if *error { Color::Red } else { Color::Green };
            block = block.title_bottom(Line::from(format!(" {text} ")).fg(color));
        }
        match &mut self.search {
            Some(search) if !search.typing => {
                draw_results(f, search, tree_area, self.status.as_ref());
            }
            _ => {
                let tree_list = List::new(items)
                    .block(block)
                    .highlight_style(cursor_style(self.focus == Focus::Tree));
                f.render_stateful_widget(tree_list, tree_area, &mut self.pane.list);
            }
        }

        let marks: Vec<Span<'static>> = match &self.transfer {
            Some(t) => t.machines.iter().map(|m| self.machine_mark(m)).collect(),
            None => Vec::new(),
        };
        match &mut self.transfer {
            Some(t) if t.target.is_none() => draw_machine_choice(f, t, marks, preview),
            Some(t) => draw_browser(f, t, preview),
            None => match &self.search {
                Some(search) if !search.typing => draw_snippets(f, search, preview),
                _ => f.render_widget(self.preview(), preview),
            },
        }
        if let Some(search) = &self.search
            && search.typing
        {
            draw_search_box(f, search, self.show_archived);
        }

        if let Some(Transfer {
            plans: Some(plans),
            folder,
            target: Some(target),
            ..
        }) = &self.transfer
        {
            let memory = self.transfer.as_ref().is_some_and(|t| t.memory);
            draw_plan(f, plans, target.name(), folder, memory);
        }
        if let Some(r) = &self.review {
            draw_review(f, r);
        }
        if let Some(confirm) = &self.confirm {
            draw_confirm(f, confirm);
        }
        if let Some(dialog) = &self.dialog {
            self.draw_dialog(f, dialog);
        }
        if self.help {
            self.draw_help(f);
        }
        if let Some(p) = &self.busy {
            draw_progress(f, p);
        }
    }

    /// `●` connected, `?` needs login, `✗` cannot reach, `…` checking.
    fn machine_mark(&self, alias: &str) -> Span<'static> {
        match self.reach.get(alias) {
            _ if alias == "local" => Span::raw("● ").fg(Color::Green),
            _ if self.ssh.get(alias).is_none() => Span::raw("✗ ").fg(Color::Red),
            _ if self.loading.contains(alias) => Span::raw("… ").dark_gray(),
            Some(Reach::Online) => Span::raw("● ").fg(Color::Green),
            Some(Reach::NeedsLogin(_)) => Span::raw("? ").fg(Color::Yellow),
            Some(Reach::Offline(_)) => Span::raw("✗ ").fg(Color::Red),
            Some(Reach::Checking) | None => Span::raw("… ").dark_gray(),
        }
    }

    fn draw_machines(&mut self, f: &mut ratatui::Frame, area: Rect) {
        let mut items = vec![ListItem::new(Line::from(vec![
            Span::raw("● ").fg(Color::Green),
            Span::raw(self.local.name().to_string()),
        ]))];
        for alias in &self.shown {
            items.push(ListItem::new(Line::from(vec![
                self.machine_mark(alias),
                Span::raw(alias.clone()),
            ])));
        }
        let list = List::new(items)
            .block(Block::bordered().title(" Machines "))
            .highlight_style(cursor_style(self.focus == Focus::Machines));
        f.render_stateful_widget(list, area, &mut self.machine_list);
    }

    /// The tree and preview columns for a remote machine: its ssh settings.
    fn draw_remote(&self, f: &mut ratatui::Frame, alias: &str, tree_area: Rect, preview: Rect) {
        let mut block = Block::bordered().title(format!(" {alias} · ? help "));
        if let Some((text, error)) = &self.status {
            let color = if *error { Color::Red } else { Color::Green };
            block = block.title_bottom(Line::from(format!(" {text} ")).fg(color));
        }
        let mut text = match self.reach.get(alias) {
            _ if self.loading.contains(alias) => vec![Line::from("Reading conversations…")],
            Some(Reach::Online) => vec![Line::from("Connected.")],
            Some(Reach::NeedsLogin(why)) => vec![
                Line::from("? ssh needs you to log in.").fg(Color::Yellow),
                Line::from(why.clone()).dim(),
                Line::default(),
                Line::from("Press c or Enter to connect. ssh asks for the password or to accept"),
                Line::from("the host key, and sai comes back when it is done."),
                Line::from("The connection is kept for 10 minutes, so you log in once.").dim(),
            ],
            Some(Reach::Offline(why)) => vec![
                Line::from("✗ Cannot reach this machine.").fg(Color::Red),
                Line::from(why.clone()).dim(),
                Line::default(),
                Line::from("r: check again · Enter: try connecting with the terminal"),
            ],
            Some(Reach::Checking) | None => vec![Line::from("Checking the machine…")],
        };
        text.push(Line::default());
        text.push(Line::from("n: add a machine · x: remove this one · r: check again").dim());
        f.render_widget(
            Paragraph::new(text).wrap(Wrap { trim: false }).block(block),
            tree_area,
        );

        let mut lines = vec![Line::from(alias.to_string()).bold(), Line::default()];
        match self.ssh.get(alias) {
            Some(host) => {
                lines.push(Line::from(format!("from ~/{}", host.file.display())).dim());
                lines.push(Line::default());
                lines.extend(host.options.iter().map(|o| Line::from(o.clone())));
            }
            None => lines
                .push(Line::from("✗ No ssh host with this name. Remove it with x.").fg(Color::Red)),
        }
        f.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(" ssh ")),
            preview,
        );
    }

    fn draw_dialog(&self, f: &mut ratatui::Frame, dialog: &Dialog) {
        let input = |text: &str| {
            Line::from(vec![
                Span::raw("› "),
                Span::raw(text.to_string()),
                Span::raw("█"),
            ])
        };
        let (title, lines, keys): (&str, Vec<Line>, &str) = match dialog {
            Dialog::Pick { hosts, list } => {
                let mut items = vec![ListItem::new("Type an address (user@host:port)…").italic()];
                items.extend(hosts.iter().map(|h| ListItem::new(h.clone())));
                let height = (items.len() as u16 + 2).min(f.area().height);
                let area = centered(f.area(), 60, height);
                let mut list = *list;
                f.render_widget(Clear, area);
                f.render_stateful_widget(
                    List::new(items)
                        .block(
                            Block::bordered()
                                .title(" Add a machine ")
                                .title_bottom(" Enter: choose · Esc: cancel "),
                        )
                        .highlight_style(cursor_style(true)),
                    area,
                    &mut list,
                );
                return;
            }
            Dialog::Address { text } => (
                " Add a machine ",
                vec![
                    Line::from("Address, as user@host:port (user and port optional):"),
                    Line::default(),
                    input(text),
                ],
                " Enter: next · Esc: cancel ",
            ),
            Dialog::Nickname { text, host, .. } => {
                let mut lines = vec![];
                match host {
                    Some(h) => {
                        lines.push(Line::from(format!("Nickname for {h}, for example desk.")));
                        lines.push(Line::from("Leave it empty to keep the ssh name.").dim());
                    }
                    None => lines.push(Line::from("Nickname for the machine, for example desk.")),
                }
                lines.push(
                    Line::from("It is saved as an ssh host, so `ssh <nickname>` works too.").dim(),
                );
                lines.push(Line::default());
                lines.push(input(text));
                (" Nickname ", lines, " Enter: add · Esc: cancel ")
            }
            Dialog::AskInclude { alias, .. } => (
                " Change ~/.ssh/config? ",
                vec![
                    Line::from(format!(
                        "To save \"{alias}\", sai writes it to ~/{}.",
                        machines::SAI_CONF
                    )),
                    Line::from("ssh reads that file only if ~/.ssh/config includes it."),
                    Line::default(),
                    Line::from("Add this line at the top of ~/.ssh/config?"),
                    Line::from(format!("  {}", machines::INCLUDE_LINE)).bold(),
                    Line::default(),
                    Line::from("A backup is made first: ~/.ssh/config.sai-backup-<time>.").dim(),
                    Line::from("Your own hosts are never edited.").dim(),
                ],
                " y: yes · any other key: no ",
            ),
            Dialog::OfferKey { alias } => (
                " Set up key login? ",
                vec![
                    Line::from(format!("{alias} asked for a password.")).bold(),
                    Line::default(),
                    Line::from("sai can run ssh-copy-id to put your public key on it."),
                    Line::from("Then ssh and sai log in without a password."),
                    Line::default(),
                    Line::from("Only the public key is copied. sai stores no password.").dim(),
                ],
                " y: yes · any other key: no ",
            ),
            Dialog::RemoveKey {
                alias,
                lines: found,
                warning,
                ..
            } => {
                let mut lines = vec![
                    Line::from(format!("Remove this computer's key from {alias}?")).bold(),
                    Line::default(),
                    Line::from("These lines of ~/.ssh/authorized_keys go:"),
                ];
                for l in found {
                    let short: String = l.chars().take(60).collect();
                    lines.push(Line::from(format!("  {short}…")).dim());
                }
                lines.push(Line::default());
                lines.push(Line::from("Other keys stay. A backup is made first."));
                lines.push(Line::from("After this, ssh asks for your password again."));
                if let Some(w) = warning {
                    lines.push(Line::default());
                    lines.push(Line::from(w.clone()).fg(Color::Red));
                }
                (" Remove key ", lines, " y: yes · any other key: cancel ")
            }
            Dialog::Remove { alias, by_sai } => {
                let mut lines = vec![
                    Line::from(format!("Remove {alias} from sai?")).bold(),
                    Line::default(),
                ];
                if *by_sai {
                    lines.push(Line::from(format!(
                        "Its Host entry in ~/{} is deleted too.",
                        machines::SAI_CONF
                    )));
                } else {
                    lines.push(Line::from("Your ssh config is not changed.").dim());
                }
                lines.push(Line::from("Conversations on the machine are not touched.").dim());
                (
                    " Remove machine ",
                    lines,
                    " y: yes · any other key: cancel ",
                )
            }
        };
        let area = centered(f.area(), 70, lines.len() as u16 + 2);
        f.render_widget(Clear, area);
        f.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(title).title_bottom(keys)),
            area,
        );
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
                let s = &self.pane.sessions[*index];
                let mut spans = vec![Span::raw(format!("{indent}  "))];
                if self.pane.marked.contains(&s.file) {
                    spans.push(Span::raw("✓ ").fg(Color::Yellow).bold());
                }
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
        let lines = match self.pane.rows.get(self.selected()) {
            Some(Row::Session { index, .. }) => self.session_preview(&self.pane.sessions[*index]),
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
        let missing = self.pane.missing.contains(&s.project_path);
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
        // Key column (9) and gap (2), the longest text, and the border (2).
        let longest = HELP
            .iter()
            .chain(LEGEND)
            .map(|(_, v)| v.chars().count())
            .max()
            .unwrap_or(0);
        let width = (9 + 2 + longest + 2) as u16;
        // Every line, a blank line between keys and legend, and the border.
        let height = (HELP.len() + LEGEND.len() + 3) as u16;
        let area = centered(f.area(), width, height);
        let lines: Vec<Line> = HELP
            .iter()
            .chain([("", "")].iter())
            .chain(LEGEND)
            .map(|(k, v)| Line::from(vec![Span::raw(format!("{k:>9}  ")).bold(), Span::raw(*v)]))
            .collect();
        f.render_widget(Clear, area);
        f.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(" Keys · any key to close ")),
            area,
        );
    }
}

/// The confirmation dialog, with the dry-run list of what will change.
fn draw_confirm(f: &mut ratatui::Frame, confirm: &Confirm) {
    let n = confirm.targets.len();
    let (question, color) = match confirm.action {
        Action::Delete => (
            format!(
                "Delete {n} conversation{} for good? This cannot be undone.",
                plural(n)
            ),
            Color::Red,
        ),
        Action::Archive => (
            format!(
                "Archive {n} conversation{}? You can restore them later.",
                plural(n)
            ),
            Color::Yellow,
        ),
        Action::Restore => (
            format!("Restore {n} conversation{}?", plural(n)),
            Color::Green,
        ),
    };
    let area = f.area();
    let width = area.width.saturating_sub(8).min(100);
    // Two lines per conversation, plus question, total, blank lines and border.
    let room = area.height.saturating_sub(10) as usize / 2;
    let shown = n.min(room.max(1));
    let height = (shown * 2 + 8).min(area.height as usize) as u16;
    let rect = centered(area, width, height);

    let mut lines = vec![Line::from(question).fg(color).bold(), Line::default()];
    for s in &confirm.targets[..shown] {
        let mut title = vec![Span::raw("• "), Span::raw(s.title.clone()).bold()];
        if s.open {
            title.push(Span::raw("  ● open, will be skipped").fg(Color::Green));
        }
        lines.push(Line::from(title));
        let first = s.first_prompt.as_deref().unwrap_or("(no prompt)");
        lines.push(
            Line::from(format!(
                "  {} · {} · {} · {first}",
                s.project_path,
                ago(s.modified),
                size(s.size)
            ))
            .dim(),
        );
    }
    if shown < n {
        lines.push(Line::from(format!("…and {} more", n - shown)).dim());
    }
    let total: u64 = confirm.targets.iter().map(|s| s.size).sum();
    lines.push(Line::default());
    lines.push(Line::from(format!("Total: {}", size(total))).dim());
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(format!(" {} ", confirm.action.verb()))
                .title_bottom(" y: yes · any other key: cancel "),
        ),
        rect,
    );
}

/// The progress bar of a running transfer.
fn draw_progress(f: &mut ratatui::Frame, p: &Progress) {
    let area = f.area();
    let rect = centered(area, area.width.saturating_sub(8).min(80), 7);
    let verb = if p.move_it { "Moving" } else { "Copying" };
    let ratio = if p.total == 0 {
        0.0
    } else {
        (p.done as f64 / p.total as f64).min(1.0)
    };
    let [text, bar] = Layout::vertical([Constraint::Length(2), Constraint::Length(1)])
        .areas(rect.inner(ratatui::layout::Margin::new(1, 1)));
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::bordered()
            .title(format!(" {verb} "))
            .title_bottom(" please wait "),
        rect,
    );
    f.render_widget(
        Paragraph::new(vec![
            Line::from(format!("{} of {}", p.index, p.count)),
            Line::from(format!("\"{}\"", p.title)).bold(),
        ]),
        text,
    );
    f.render_widget(
        Gauge::default()
            .ratio(ratio)
            .label(format!("{} of {}", size(p.done), size(p.total)))
            .gauge_style(Style::default().fg(Color::Cyan)),
        bar,
    );
}

/// What a transfer is of, for headings.
fn transfer_what(t: &Transfer) -> String {
    match t.sessions.as_slice() {
        [one] => format!("\"{}\"", one.title),
        many => format!("{} conversations", many.len()),
    }
}

/// Choosing the target machine, in place of the preview.
fn draw_machine_choice(
    f: &mut ratatui::Frame,
    t: &mut Transfer,
    marks: Vec<Span<'static>>,
    area: Rect,
) {
    let [head, body] = Layout::vertical([Constraint::Length(5), Constraint::Fill(1)]).areas(area);
    f.render_widget(
        Paragraph::new(vec![
            Line::from(format!("Transfer {}", transfer_what(t))),
            Line::from("to which machine?").bold().fg(Color::Cyan),
        ])
        .wrap(Wrap { trim: false })
        .block(Block::bordered().title(" Transfer ")),
        head,
    );
    let items: Vec<ListItem> = t
        .machines
        .iter()
        .zip(marks)
        .map(|(m, mark)| ListItem::new(Line::from(vec![mark, Span::raw(m.clone())])))
        .collect();
    let list = List::new(items)
        .block(
            Block::bordered()
                .title(" Machines ")
                .title_bottom(" Enter choose · Esc cancel "),
        )
        .highlight_style(cursor_style(true));
    f.render_stateful_widget(list, body, &mut t.machine_list);
}

/// The target folder browser, in place of the preview.
fn draw_browser(f: &mut ratatui::Frame, t: &mut Transfer, area: Rect) {
    let machine = t
        .target
        .as_ref()
        .map(|m| m.name().to_string())
        .unwrap_or_default();
    let [head, body] = Layout::vertical([Constraint::Length(5), Constraint::Fill(1)]).areas(area);
    let what = transfer_what(t);
    f.render_widget(
        Paragraph::new(vec![
            Line::from(format!("Transfer {what} into:")),
            Line::from(format!("{machine}:{}", t.folder))
                .bold()
                .fg(Color::Cyan),
        ])
        .wrap(Wrap { trim: false })
        .block(Block::bordered().title(" Transfer ")),
        head,
    );
    let items: Vec<ListItem> = t
        .entries
        .iter()
        .map(|e| ListItem::new(format!("{e}/")))
        .collect();
    let list = List::new(items)
        .block(
            Block::bordered()
                .title(" Folders ")
                .title_bottom(" l open · h up · Enter: into the folder above · Esc back "),
        )
        .highlight_style(cursor_style(true));
    f.render_stateful_widget(list, body, &mut t.list);
}

/// What a transfer will do, to confirm with y.
fn draw_plan(
    f: &mut ratatui::Frame,
    plans: &[(Session, Result<Plan, String>)],
    machine: &str,
    folder: &str,
    memory: bool,
) {
    let area = f.area();
    let width = area.width.saturating_sub(8).min(100);
    let room = area.height.saturating_sub(10) as usize / 2;
    let shown = plans.len().min(room.max(1));
    let height = (shown * 2 + 9).min(area.height as usize) as u16;
    let rect = centered(area, width, height);

    let older = plans
        .iter()
        .any(|(_, p)| matches!(p, Ok(p) if p.verdict == Verdict::Older));
    let mut lines = vec![
        Line::from(format!("Transfer into {machine}:{folder}?")).bold(),
        Line::default(),
    ];
    for (s, plan) in &plans[..shown] {
        lines.push(Line::from(vec![
            Span::raw("• "),
            Span::raw(s.title.clone()).bold(),
        ]));
        let (text, color) = match plan {
            Ok(p) => match p.verdict {
                Verdict::New => ("copy".to_string(), Color::Green),
                Verdict::Newer => (
                    "replace the older copy there (it is archived first)".to_string(),
                    Color::Green,
                ),
                Verdict::Older => (
                    "⚠ the copy there is NEWER; replacing it loses its new lines (it is archived first)"
                        .to_string(),
                    Color::Red,
                ),
                Verdict::Identical => ("already there; nothing to do".to_string(), Color::DarkGray),
                Verdict::Diverged => (
                    "the copies went different ways: keep both, the incoming one renamed sai-movefrom-…"
                        .to_string(),
                    Color::Yellow,
                ),
            },
            Err(e) => (format!("✗ skipped: {e}"), Color::Red),
        };
        lines.push(Line::from(format!("  {text}")).fg(color));
    }
    if shown < plans.len() {
        lines.push(Line::from(format!("…and {} more", plans.len() - shown)).dim());
    }
    lines.push(Line::default());
    lines.push(if memory {
        Line::from("[x] also copy the projects' memory (copied, never moved)").fg(Color::Cyan)
    } else {
        Line::from("[ ] also copy the projects' memory").dim()
    });
    let bottom = if older {
        " y: copy · m: move (archive the originals after) · space: memory · also replaces newer copies · other key: cancel "
    } else {
        " y: copy · m: move (archive the originals after) · space: memory · any other key: cancel "
    };
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title(" transfer ").title_bottom(bottom)),
        rect,
    );
}

/// The memory step of a transfer, in the background thread: compare the
/// memory of each source project with the target folder's, copy new files,
/// and return the ones that differ for the user to decide.
fn copy_memory(
    source: &dyn Machine,
    plans: &[(Session, Result<Plan, String>)],
    target: &dyn Machine,
    folder: &str,
) -> MemoryOutcome {
    let mut outcome = MemoryOutcome {
        copied: 0,
        same: 0,
        differ: Vec::new(),
        failed: Vec::new(),
    };
    let mut dirs: Vec<&str> = plans.iter().map(|(s, _)| s.project_dir.as_str()).collect();
    dirs.sort();
    dirs.dedup();
    for dir in dirs {
        let files = match memory::plan(source, dir, target, folder) {
            Ok(files) => files,
            Err(e) => {
                outcome.failed.push(format!("{dir}: {e}"));
                continue;
            }
        };
        for file in files {
            match file.verdict {
                MemoryVerdict::Identical => outcome.same += 1,
                MemoryVerdict::Differs => outcome.differ.push(file),
                MemoryVerdict::New => match memory::copy_new(&file, target) {
                    Ok(()) => outcome.copied += 1,
                    Err(e) => outcome.failed.push(format!("{}: {e}", file.name)),
                },
            }
        }
    }
    outcome
}

/// A memory file that differs: its diff and the choice, Claude at work,
/// or a merge to confirm.
fn draw_review(f: &mut ratatui::Frame, r: &Review) {
    let file = &r.files[r.index];
    let target = r.target.name();
    let theirs = format!("the copy from {}", r.source);
    let mut lines = vec![
        Line::from(format!(
            "{} differs between {} and {target}.",
            file.name, r.source
        ))
        .bold(),
    ];
    let (old, new, old_label, new_label, keys): (&[u8], &[u8], String, String, String) = match &r
        .proposal
    {
        Some(p) => {
            let (old, label) = if p.vs_target {
                (&file.target_bytes, format!("{target}'s copy"))
            } else {
                (&file.source_bytes, theirs.clone())
            };
            lines.push(
                Line::from(format!(
                    "Merged by {}. Showing the merge against {label} (Tab: against the other).",
                    p.by
                ))
                .fg(Color::Cyan),
            );
            lines.push(
                Line::from(format!(
                    "y saves it as {}; both originals are archived on {target} first.",
                    file.name
                ))
                .dim(),
            );
            (
                old,
                &p.merged,
                label,
                "the merge".to_string(),
                " y: save · Tab: other diff · n: back · j/k: scroll ".to_string(),
            )
        }
        None => {
            lines.push(
                Line::from(format!(
                    "Keep both saves the copy from {} as sai-movefrom-{}-{}.",
                    r.source, r.source, file.name
                ))
                .dim(),
            );
            let keys = if r.waiting.is_some() {
                " Claude is merging… · Esc: stop waiting ".to_string()
            } else {
                format!(
                    " b: keep both · t: keep {target}'s · c: merge with Claude · e: merge yourself · Esc: keep {target}'s for the rest "
                )
            };
            (
                &file.target_bytes,
                &file.source_bytes,
                format!("{target}'s copy"),
                theirs.clone(),
                keys,
            )
        }
    };
    if let Some(note) = &r.note {
        lines.push(Line::from(note.clone()).fg(Color::Yellow));
    }
    if r.waiting.is_some() {
        lines.push(Line::from("Claude is merging the two copies…").fg(Color::Cyan));
    }
    lines.push(Line::from(vec![
        Span::raw("- only in "),
        Span::raw(old_label).fg(Color::Red),
        Span::raw("   + only in "),
        Span::raw(new_label).fg(Color::Green),
    ]));
    lines.push(Line::default());
    for (sign, text) in memory::diff(old, new) {
        lines.push(match sign {
            Sign::Same => Line::from(format!("  {text}")),
            Sign::Removed => Line::from(format!("- {text}")).fg(Color::Red),
            Sign::Added => Line::from(format!("+ {text}")).fg(Color::Green),
        });
    }
    let area = f.area();
    let width = area.width.saturating_sub(8).min(120);
    // Room for the lines, counting long ones that wrap, up to the screen.
    let inner = width.saturating_sub(2).max(1) as usize;
    let rows: usize = lines.iter().map(|l| l.width().max(1).div_ceil(inner)).sum();
    let height = (rows as u16 + 2).min(area.height.saturating_sub(4));
    let rect = centered(area, width, height);
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((r.scroll, 0))
            .block(
                Block::bordered()
                    .title(format!(
                        " Memory differs ({} of {}) · j/k: scroll ",
                        r.index + 1,
                        r.files.len()
                    ))
                    .title_bottom(keys),
            ),
        rect,
    );
}

/// Let the user edit `text` in `$VISUAL`, `$EDITOR` or `vi`, in a file
/// only they can read, and return what they saved. The file is removed after.
fn edit_in_editor(terminal: &mut DefaultTerminal, name: &str, text: &[u8]) -> io::Result<Vec<u8>> {
    use std::io::Write;
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let path = dir.join(format!("sai-merge-{}-{name}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&path)?.write_all(text)?;
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".to_string());
    let status = with_terminal(terminal, || {
        // Through sh, so an editor with arguments ("code --wait") works.
        std::process::Command::new("sh")
            .args(["-c", &format!("{editor} \"$1\""), "sh"])
            .arg(&path)
            .status()
    });
    let edited = std::fs::read(&path);
    let _ = std::fs::remove_file(&path);
    match status? {
        s if s.success() => edited,
        s => Err(io::Error::other(format!("{editor} exited with {s}"))),
    }
}

/// Search one machine and match each hit to its conversation. `read` is
/// the machine's conversations if they were read already; they are read
/// again when a hit is not among them (a conversation that is new since).
fn search_machine(
    machine: &dyn Machine,
    phrase: &str,
    archived: bool,
    read: Option<Vec<Session>>,
) -> io::Result<Vec<(Session, Vec<Snippet>)>> {
    let hits = claude_store::search(machine, phrase, archived)?;
    if hits.is_empty() {
        return Ok(Vec::new());
    }
    let sessions = match read {
        Some(sessions)
            if hits
                .iter()
                .all(|h| sessions.iter().any(|s| s.file == h.file)) =>
        {
            sessions
        }
        _ => claude_store::list_sessions(machine)?,
    };
    Ok(hits
        .into_iter()
        .filter_map(|h| {
            let s = sessions.iter().find(|s| s.file == h.file)?;
            Some((s.clone(), h.snippets))
        })
        .collect())
}

/// The search phrase being typed.
fn draw_search_box(f: &mut ratatui::Frame, search: &Search, archived: bool) {
    let rect = centered(f.area(), 70, 3);
    let what = if archived {
        "conversations, archived too"
    } else {
        "conversations"
    };
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw("› "),
            Span::raw(search.phrase.clone()),
            Span::raw("█"),
        ]))
        .block(
            Block::bordered()
                .title(format!(" Search {what} on every machine (case ignored) "))
                .title_bottom(" Enter: search · Esc: cancel "),
        ),
        rect,
    );
}

/// The results, in place of the tree: projects, and their conversations.
fn draw_results(
    f: &mut ratatui::Frame,
    search: &mut Search,
    area: Rect,
    status: Option<&(String, bool)>,
) {
    let items: Vec<ListItem> = search
        .rows
        .iter()
        .map(|row| match row {
            SearchRow::Machine(m) => {
                let (name, state) = &search.machines[*m];
                let n = search.found.iter().filter(|f| &f.machine == name).count();
                let (mark, text) = match state {
                    Searched::Running => (Span::raw("… ").dark_gray(), "searching…".to_string()),
                    Searched::Done => (
                        Span::raw("● ").fg(Color::Green),
                        format!("{n} conversation{}", plural(n)),
                    ),
                    Searched::Skipped(why) => {
                        (Span::raw("✗ ").fg(Color::Red), format!("skipped: {why}"))
                    }
                };
                ListItem::new(Line::from(vec![
                    mark,
                    Span::raw(name.clone()).bold().fg(Color::Cyan),
                    Span::raw(format!("  {text}")).dim(),
                ]))
            }
            SearchRow::Project(path) => ListItem::new(Line::from(format!("  {path}")).bold()),
            SearchRow::Found(i) => {
                let f = &search.found[*i];
                let n = f.snippets.len();
                let mut line = Line::from(vec![
                    Span::raw(format!("    {}", f.session.title)),
                    Span::raw(format!(
                        "  {n} match{} · {}",
                        if n == 1 { "" } else { "es" },
                        ago(f.session.modified)
                    ))
                    .dim(),
                ]);
                if f.session.archived {
                    line = line.dark_gray();
                }
                ListItem::new(line)
            }
        })
        .collect();
    let n = search.found.len();
    let title = format!(
        " Search \"{}\": {n} conversation{}{} ",
        search.phrase,
        plural(n),
        if search.running() {
            " · searching…"
        } else {
            ""
        }
    );
    let mut block = Block::bordered().title(title);
    block = match status {
        Some((text, error)) => block.title_bottom(Line::from(format!(" {text} ")).fg(if *error {
            Color::Red
        } else {
            Color::Green
        })),
        None => block.title_bottom(
            " Enter resume · t transfer · a archive · u restore · d delete · / search · Esc back ",
        ),
    };
    let list = List::new(items)
        .block(block)
        .highlight_style(cursor_style(true));
    f.render_stateful_widget(list, area, &mut search.list);
}

/// The snippets of the conversation under the cursor, the phrase marked.
fn draw_snippets(f: &mut ratatui::Frame, search: &Search, area: Rect) {
    let mut lines = Vec::new();
    match search.selected() {
        Some(found) => {
            lines.push(Line::from(found.session.title.clone()).bold());
            lines.push(
                Line::from(format!("{}:{}", found.machine, found.session.project_path)).dim(),
            );
            if found.session.archived {
                lines.push(Line::from("archived: u restores it").dark_gray());
            }
            for s in &found.snippets {
                lines.push(Line::default());
                let who = if s.by_user {
                    Span::raw("you: ").fg(Color::Cyan).bold()
                } else {
                    Span::raw("claude: ").fg(Color::Magenta).bold()
                };
                let mut spans = vec![who];
                spans.extend(marked(&s.text, &search.phrase));
                lines.push(Line::from(spans));
            }
        }
        None if search.running() => lines.push(Line::from("Searching…").dim()),
        None => lines.push(Line::from("No conversation matched.").dim()),
    }
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title(" Matches ")),
        area,
    );
}

/// `text` with every match of `phrase` (case ignored) in yellow.
fn marked(text: &str, phrase: &str) -> Vec<Span<'static>> {
    let lower = text.to_lowercase();
    let needle = phrase.trim().to_lowercase();
    // Lowercasing can change byte lengths; then mark nothing.
    if needle.is_empty() || lower.len() != text.len() {
        return vec![Span::raw(text.to_string())];
    }
    let mut spans = Vec::new();
    let mut rest = 0;
    for (at, _) in lower.match_indices(&needle) {
        if at < rest || !text.is_char_boundary(at) || !text.is_char_boundary(at + needle.len()) {
            continue;
        }
        spans.push(Span::raw(text[rest..at].to_string()));
        spans.push(
            Span::raw(text[at..at + needle.len()].to_string())
                .fg(Color::Yellow)
                .bold(),
        );
        rest = at + needle.len();
    }
    spans.push(Span::raw(text[rest..].to_string()));
    spans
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

/// Give the terminal to another program, such as ssh or claude, while `run`
/// runs, then take it back.
fn with_terminal<T>(
    terminal: &mut DefaultTerminal,
    run: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    ratatui::try_restore()?;
    let result = run();
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen)?;
    terminal.clear()?;
    result
}

/// The cursor: reversed in the column the keys act on, bold in the other.
fn cursor_style(focused: bool) -> Style {
    if focused {
        Style::new().add_modifier(Modifier::REVERSED)
    } else {
        Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    }
}

/// Typing in a text field.
fn edit_text(text: &mut String, code: KeyCode) {
    match code {
        KeyCode::Char(c) => text.push(c),
        KeyCode::Backspace => {
            text.pop();
        }
        _ => {}
    }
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
