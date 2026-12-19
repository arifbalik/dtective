//! The terminal interface: Nodes, Sources, Files, Kconfig and Context blocks in one layout that
//! follows the terminal's width.

pub mod config;
mod context;
mod edit;
pub mod export;
mod files;
#[cfg(test)]
mod gallery;
mod kconfig;
mod link;
mod live;
mod nodes;
mod palette;
mod problems;
pub mod text;
mod used_by;
mod viewer;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::thread::{JoinHandle, spawn};
use std::time::{Duration, Instant};

use crate::tui::config::{Block as B, Colors, Config, NodeView, OriginComments};
use anyhow::Result;
use context::context_lines;
use dtective::project::{Done, Note, Project};
use dtective::report;
use dtective::source::{Node, Origin};
use dtective::usage::{self, Index};
use kconfig::kconfig_lines;
use ratatui::crossterm::clipboard::CopyToClipboard;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers as M, MouseButton, MouseEvent,
    MouseEventKind as Mk,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::layout::{Constraint as C, Layout, Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};
use tui_tree_widget::TreeState;
use viewer::Viewer;

const INFO: [B; 3] = [B::Files, B::Kconfig, B::Context];
/// Up to this many columns Kconfig and Context share one place under Files.
const NARROW: u16 = 100;

enum Popup {
    None,
    /// A build error explained, by its index in the build log's results.
    Build(usize),
    /// A node to go to, from a list; typing filters it. The `usize` counts in the filtered list.
    List(Vec<String>, usize, String),
    /// Lines to read, such as the Kconfig block's full entries, and their scroll.
    Info(Vec<Line<'static>>, u16),
    /// The command palette: the query and the picked row.
    Palette(String, usize),
    /// The `?` help and its scroll.
    Help(u16),
}

pub struct App {
    cfg: Config,
    /// The build or file and what the checks found.
    p: Project,
    /// The Sources block: the selected node in each file that writes it and merged, which it shows
    /// and never changes; `e` opens the editor.
    txt: Viewer,
    tree: TreeState<usize>,
    focus: B,
    /// Kconfig or Context, the one shown where the two share a place.
    tab: B,
    /// Node filter text and whether it is being typed.
    filter: Option<(String, bool)>,
    /// The tree's open nodes before the filter opened its own, restored when it closes.
    unfiltered: Vec<Vec<usize>>,
    scroll: [u16; 6],
    /// How far each block scrolls, from its last draw.
    scroll_max: [u16; 6],
    areas: Vec<(B, Rect)>,
    loading: Option<JoinHandle<Result<Index, String>>>,
    kloading: Option<JoinHandle<Result<dtective::kconfig::Index, String>>>,
    /// A reload came while the scans ran: they run again once they are done.
    rescan: bool,
    reports: RefCell<Reports>,
    popup: Popup,
    /// The view when the palette opened, put back unless Enter keeps the previewed row.
    before: Option<palette::Snapshot>,
    /// Where the last frame drew the popup.
    popup_at: Rect,
    /// How far the open popup scrolls, from its last draw.
    popup_max: std::cell::Cell<u16>,
    /// The editor command `e` asked for, run after the next frame: argv, file, line.
    launch: Option<(Vec<String>, PathBuf, usize)>,
    /// The note that the editor has a file open.
    opened: Option<String>,
    /// The nodes the last reload changed, marked for a few seconds from then.
    changed: (HashSet<String>, Instant),
    files: files::State,
    problems: problems::State,
    status: String,
    nodes: nodes::State,
    /// The links drawn in the last frame: where, and what a click on each does.
    links: Vec<(Rect, link::Target)>,
    /// Where the mouse pointer is; the link under it shows as one.
    pointer: Option<Position>,
    /// The views left by each jump, the last one last, and the views back left.
    history: Vec<link::View>,
    /// The last event moved the Nodes selection with a key, and the one before it did not: a run
    /// of moves is one step back.
    moving: bool,
    was_moving: bool,
    ahead: Vec<link::View>,
    /// The picked link line of the focused block, by `pick_id`.
    pick: (String, usize),
    /// What `y` copied last, so that the next `y` copies the other form.
    copied: String,
    /// The file stem and format the next frame saves the screen in.
    save: Option<(PathBuf, export::Format)>,
    quit: bool,
}

/// The selected node's Kconfig and Context reports by its path, kept until the checks or the
/// scans change.
#[derive(Default)]
struct Reports {
    kconfig: Option<(String, Rc<report::Kconfig>)>,
    context: Option<(String, Rc<report::Context>)>,
}

/// The report in `slot` when it is the node at `path`'s, else `make`'s, kept there.
fn kept<T>(slot: &mut Option<(String, Rc<T>)>, path: &str, make: impl FnOnce() -> T) -> Rc<T> {
    match slot {
        Some((p, t)) if p == path => t.clone(),
        _ => slot.insert((path.into(), Rc::new(make()))).1.clone(),
    }
}

impl App {
    /// A build or application directory opens the merged tree; a file opens alone. `log` is a build
    /// log to explain, else the build directory's `build.log` when there is one.
    #[cfg(test)]
    pub fn open(arg: &Path, log: Option<PathBuf>, cfg: Config) -> Result<Self> {
        let p = Project::open(arg, log, &cfg.zephyr)?;
        Ok(Self::with(p, cfg))
    }

    /// The explorer on project `p`.
    pub fn with(p: Project, cfg: Config) -> Self {
        let mut app = App {
            p,
            nodes: nodes::State::default(),
            launch: None,
            opened: None,
            changed: (HashSet::new(), Instant::now()),
            files: files::State::default(),
            problems: problems::State::default(),
            cfg,
            txt: Viewer::default(),
            tree: TreeState::default(),
            focus: B::Nodes,
            tab: B::Kconfig,
            filter: None,
            unfiltered: Vec::new(),
            scroll: [0; 6],
            scroll_max: [0; 6],
            areas: Vec::new(),
            loading: None,
            kloading: None,
            rescan: false,
            reports: RefCell::default(),
            popup: Popup::None,
            before: None,
            popup_at: Rect::default(),
            popup_max: Default::default(),
            status: String::new(),
            links: Vec::new(),
            pointer: None,
            history: Vec::new(),
            moving: false,
            was_moving: false,
            ahead: Vec::new(),
            pick: (String::new(), 0),
            copied: String::new(),
            save: None,
            quit: false,
        };
        app.tree.open(vec![0]);
        app.tree.select(vec![0]);
        let l = &app.cfg.layout;
        (app.nodes.view, app.nodes.filters) = (l.nodes, l.filters());
        // Checked first, so the text does not wait for the kernel bindings check() scans.
        app.scan();
        app.check();
        app.goto_selected();
        app
    }

    /// Scan the build's sources and Kconfig files in the background, once the scans running are
    /// done.
    fn scan(&mut self) {
        if self.loading.is_some() || self.kloading.is_some() {
            self.rescan = true;
            return;
        }
        let Some(s) = self.p.scan_args() else {
            return;
        };
        let k = s.clone();
        self.loading = Some(spawn(move || s.index()));
        self.kloading = Some(spawn(move || k.kconfig()));
    }

    /// Take what the background scans and checks have done, and start the scans a reload asked
    /// for; true when anything came.
    fn landed(&mut self) -> bool {
        let checked = |p: &Project| {
            let done = (p.dtc.is_some(), p.schema.is_some());
            (done, p.explained.is_some(), p.drivers.is_some())
        };
        let before = checked(&self.p);
        self.poll_checks();
        let mut new = checked(&self.p) != before;
        let index = joined(&mut self.loading).map(Done::Index);
        let kconfig = joined(&mut self.kloading).map(Done::Kconfig);
        for d in index.into_iter().chain(kconfig) {
            self.p.take(d);
            self.refresh();
            new = true;
        }
        if dtective::linux_used::landed(&self.p) {
            self.refresh();
            new = true;
        }
        if self.rescan && self.loading.is_none() && self.kloading.is_none() {
            self.rescan = false;
            self.scan();
        }
        new
    }

    // ---- views ----

    /// The text cursor's row while the Sources block has the focus, unless it is blank.
    fn text_at(&self) -> Option<&viewer::At> {
        let at = self.txt.at.get(self.txt.row());
        at.filter(|a| self.focus == B::Sources && a.line > 0)
    }

    /// The origin of the property or node under the cursor in the merged node, else the selected
    /// node's.
    fn origin(&self) -> Option<Origin> {
        let at = self.text_at().filter(|a| a.file == self.p.dts);
        let o = at.and_then(|a| self.p.merged.origin_at(a.line - 1));
        o.cloned().or_else(|| self.selected()?.origin.clone())
    }

    /// The file and 1-based line of what is under the cursor: the picked row of Files, else a rule
    /// or a source line, else the origin comment's, else (a file opened alone) the line in that file.
    fn edit_target(&self) -> Result<(PathBuf, usize), String> {
        if self.focus == B::Files {
            return self.files_target().ok_or("no file on this row".into());
        }
        let at = self.text_at();
        if let Some(a) = at.filter(|a| a.rule || a.file != self.p.dts) {
            return Ok((a.file.clone(), a.line));
        }
        match (self.origin(), &self.p.root) {
            (Some(o), Some(root)) => Ok((root.join(&o.file), o.line.max(1))),
            _ if self.p.build().is_none() => {
                let line = at.map(|a| a.line);
                let line = line.or(self.selected().map(|n| n.row + 1));
                Ok((self.p.dts.clone(), line.unwrap_or(1)))
            }
            (None, _) => Err("no origin comment here".into()),
            (_, None) => {
                Err("no west workspace found: set [zephyr] workspace in the config".into())
            }
        }
    }

    /// `e`: open the user's editor at what is under the cursor, after the next frame.
    fn open_editor(&mut self) {
        match self.edit_target() {
            Ok((file, line)) => self.edit_at(file, line),
            Err(e) => self.status = e,
        }
    }

    /// `y`: the macros shown for the cursor's line to the clipboard in turn, one per `y`: the
    /// property's under it, else the node's over its block with `&x` second; on a property whose
    /// helpers show as a table, the macros of the entry under the cursor.
    fn copy(&mut self) {
        let forms = self.copies();
        if forms.is_empty() {
            return;
        }
        let at = |i: usize| forms[i % forms.len()].clone();
        let i = (forms.iter().position(|f| *f == self.copied)).map_or(0, |i| i + 1);
        let (text, other) = (at(i), at(i + 1));
        self.clip(&text);
        if !self.status.starts_with("cannot") {
            self.status = format!("copied {text}; y again copies {other}");
        }
    }

    /// `text` to the clipboard; the terminal sets it when it reads OSC 52.
    fn clip(&mut self, text: &str) {
        self.status = match execute!(io::stdout(), CopyToClipboard::to_clipboard_from(text)) {
            Ok(()) => format!("copied {text}"),
            Err(e) => format!("cannot copy: {e}"),
        };
        self.copied = text.into();
    }

    /// What `y` copies in turn.
    fn copies(&self) -> Vec<String> {
        let Some(n) = self.selected() else {
            return Vec::new();
        };
        if let Some(e) = self.entry_copies() {
            return e;
        }
        let prop = self.cursor_name();
        let api = report::api(&self.p, n, prop.as_deref());
        let [names, prop] = api.map(|a| files::macros(&a)).unwrap_or_default();
        if !prop.is_empty() {
            return prop;
        }
        let mut out: Vec<String> = usage::refs(n).into();
        for m in names {
            if !out.contains(&m) {
                out.push(m);
            }
        }
        out
    }

    /// The macros the Sources block shows for the selected node and the cursor's property.
    fn drawn_macros(&self) -> Vec<String> {
        let prop = self.cursor_name();
        let api = (self.selected()).and_then(|n| report::api(&self.p, n, prop.as_deref()));
        api.map_or(Vec::new(), |a| files::macros(&a).concat())
    }

    /// The macros of the table entry the cursor's line holds, one entry per `< … >` group of the
    /// property's lines.
    fn entry_copies(&self) -> Option<Vec<String>> {
        let prop = self.cursor_name()?;
        let api = report::api(&self.p, self.selected()?, Some(&prop))?;
        api.table.as_ref()?;
        let groups = |l: &str| l.matches('<').count() - 2 * l.matches("<<").count();
        let before = self.txt.prop_start()..self.txt.row();
        let entry = before.map(|r| groups(self.txt.line(r))).sum();
        Some(api.entry_calls(entry)).filter(|c| !c.is_empty())
    }

    fn edit_at(&mut self, file: PathBuf, line: usize) {
        let env = ["VISUAL", "EDITOR"]
            .into_iter()
            .find_map(|v| std::env::var(v).ok());
        match editor_argv(self.cfg.editor.as_deref(), env, &file, line) {
            Some(argv) => self.launch = Some((argv, file, line)),
            None => {
                self.status = "no editor: set editor in the config, or $VISUAL or $EDITOR".into()
            }
        }
    }

    /// Run the editor `e` asked for outside the alternate screen, then watch its file. A terminal
    /// editor returns when it is closed, a GUI editor at once; either way a save reloads the views.
    fn run_editor(&mut self, term: &mut DefaultTerminal) -> Result<()> {
        let Some((argv, file, line)) = self.launch.take() else {
            return Ok(());
        };
        // Watched from before the editor runs, so that a save in a terminal editor reloads.
        self.p.watch.add([file.clone()]);
        let mut cmd = Command::new(program(&argv[0]));
        cmd.args(&argv[1..]);
        // A window editor returns at once and needs no terminal: the screen stays as it is.
        let run = if gui_editor(&argv) {
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
        } else {
            terminal::disable_raw_mode()?;
            execute!(
                io::stdout(),
                DisableMouseCapture,
                DisableBracketedPaste,
                LeaveAlternateScreen
            )?;
            let run = cmd.status();
            terminal::enable_raw_mode()?;
            execute!(
                io::stdout(),
                EnterAlternateScreen,
                EnableMouseCapture,
                EnableBracketedPaste
            )?;
            term.clear()?;
            run
        };
        let name = |p: &Path| {
            p.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string()
        };
        let cmd = name(Path::new(&argv[0]));
        match run {
            Ok(s) if s.success() => {
                let note = format!("opened {}:{line} in {cmd}; reloads on save", name(&file));
                self.opened = Some(note);
                self.check_watch();
            }
            Ok(s) => self.status = format!("{cmd}: {s}"),
            Err(e) => self.status = format!("cannot run {cmd}: {e}"),
        }
        Ok(())
    }

    /// Reload when a watched file changed on disk, and when it reloaded.
    fn check_watch(&mut self) -> bool {
        let Some(file) = self.p.watch.look() else {
            return false;
        };
        self.status.clear();
        self.reload();
        if self.status.is_empty() {
            let n = self.changed.0.len();
            let s = if n == 1 { "" } else { "s" };
            self.status = format!(
                "{} changed: reloaded, {n} node{s} changed",
                self.p.rel(&file)
            );
        }
        true
    }

    /// Read the merged tree and the shown text again and scan the build anew, keeping the
    /// selected node and the cursor line; the nodes that changed are marked for a while.
    fn reload(&mut self) {
        // Under the palette the reload starts from the view it opened on, not from a preview, and
        // the palette opens again over it as it was.
        let palette = match &self.popup {
            Popup::Palette(q, sel) => Some((q.clone(), *sel)),
            _ => None,
        };
        self.close_palette();
        let node = self.selected().map(|n| n.path.clone());
        match self.p.reload() {
            Ok(changed) => self.changed = (changed, Instant::now()),
            Err(e) => self.status = e,
        }
        let doc = &self.p.merged;
        if let Some(n) = node.and_then(|p| doc.find_path(&p)) {
            self.reveal(doc.path_at(n.row));
        }
        self.scan();
        self.files = files::State::default();
        self.retext();
        self.nodes.synced.clear();
        self.check();
        if let Some((q, sel)) = palette {
            self.palette();
            let sel = sel.min(self.palette_items(&q).len().saturating_sub(1));
            self.palette_pick(q, sel);
        }
    }

    /// A dot in the accent colour, to go after the name, for a few seconds after a reload changed
    /// the node at `path`.
    fn fresh_dot(&self, path: &str) -> Option<Span<'static>> {
        let fresh = self.changed.1.elapsed() < Duration::from_secs(3);
        (fresh && self.changed.0.contains(path)).then(|| " •".fg(self.cfg.colors.accent))
    }

    // ---- selection ----

    fn selected(&self) -> Option<&Node> {
        self.sel_chain().pop()
    }

    /// The selected node with its parents, root first.
    fn sel_chain(&self) -> Vec<&Node> {
        self.p.merged.chain(self.tree.selected())
    }

    /// The Sources block shows the selected node from its first row; the other blocks start at
    /// their top when the node is another.
    fn goto_selected(&mut self) {
        let txt = self.node_text();
        if txt.node != self.txt.node {
            self.scroll = [0; 6];
        }
        self.txt = txt;
    }

    /// The selected node's text made again, the cursor and scroll kept.
    fn retext(&mut self) {
        let (row, top) = (self.txt.row(), self.txt.top);
        self.goto_selected();
        self.txt.jump(row);
        self.txt.top = top;
    }

    /// The selected node in the Sources block, and the Files block's first row picked.
    fn on_select(&mut self) {
        self.files.pick = 0;
        self.goto_selected();
    }

    /// Select the node at row `r` of the merged text, the text cursor on that row of it.
    #[cfg(test)]
    fn goto_row(&mut self, r: usize) {
        self.reveal(self.p.merged.path_at(r));
        self.goto_selected();
        let mut at = self.txt.at.iter();
        let at = at.rposition(|a| !a.rule && a.file == self.p.dts && a.line == r + 1);
        self.txt.jump(at.unwrap_or(0));
    }

    /// Select the node at `p` with its parents open.
    fn reveal(&mut self, p: Vec<usize>) {
        for i in 1..p.len() {
            self.tree.open(p[..i].to_vec());
        }
        self.tree.select(p);
    }

    fn start_filter(&mut self) {
        if self.filter.is_none() {
            self.unfiltered = self.tree.opened().iter().cloned().collect();
        }
        self.filter = Some((String::new(), true));
    }

    /// The open nodes as they were before the filter, and the selected node still in view.
    fn clear_filter(&mut self) {
        if self.filter.take().is_none() {
            return;
        }
        self.tree.close_all();
        for p in std::mem::take(&mut self.unfiltered) {
            self.tree.open(p);
        }
        self.reveal(self.tree.selected().to_vec());
    }

    /// After the filter text changed: the first match selected when the selected node is not one,
    /// shown from the top of the shorter list.
    fn follow_filter(&mut self) {
        let Some((q, _)) = &self.filter else { return };
        self.tree.scroll_up(usize::MAX);
        let all = self.found(q);
        let found =
            |n: &Node| all.as_ref().is_none_or(|f| f.contains_key(&n.path)) && self.picks(n);
        if q.is_empty() || self.selected().is_some_and(found) {
            self.tree.select(self.tree.selected().to_vec());
            return;
        }
        let mut at = Vec::new();
        if first_hit(&self.p.merged.nodes, &found, &mut at) {
            self.reveal(at);
            self.on_select();
        }
    }

    /// Each row of the Sources block that a problem points at, with the mark of its worst one.
    fn text_problems(&self) -> Vec<(usize, Span<'static>)> {
        let mut worst = HashMap::new();
        for p in self.p.all_problems() {
            for k in self.problem_lines(p).into_iter().flatten() {
                let w = worst.entry(k).or_insert(p.severity);
                *w = (*w).min(p.severity);
            }
        }
        let rows = self.txt.at.iter().enumerate().filter(|(_, a)| !a.rule);
        let mark = |(r, a): (usize, &viewer::At)| {
            let w = worst.get(&(a.file.clone(), a.line))?;
            Some((r, problems::mark(&self.cfg.colors, *w)))
        };
        rows.filter_map(mark).collect()
    }

    /// The name of the property under the text cursor.
    fn cursor_name(&self) -> Option<String> {
        self.txt.at.get(self.txt.row())?.prop.clone()
    }

    /// The node's Kconfig report, built once until the checks or the scans change.
    fn kconfig_report(&self, n: &Node) -> Rc<report::Kconfig> {
        let slot = &mut self.reports.borrow_mut().kconfig;
        kept(slot, &n.path, || report::kconfig(&self.p, n))
    }

    /// The node's Context report with its users, built once until the checks or the scans change.
    fn context_report(&self, n: &Node) -> Rc<report::Context> {
        let slot = &mut self.reports.borrow_mut().context;
        kept(slot, &n.path, || {
            report::context(&self.p, n, &self.p.uses_of(n))
        })
    }

    // ---- block contents ----

    /// The lines of info block `b`, broken to fit `width` columns with the words naming a node
    /// underlined as links, and the file and line that each line naming one opens.
    fn lines_opens(&self, b: B, width: u16) -> (Vec<Line<'static>>, Vec<link::Open>) {
        let (lines, opens, plain) = match b {
            B::Files => {
                let rows = self.files_rows(width).into_iter().map(|r| r.0);
                return (self.link_lines(rows.collect()), Vec::new());
            }
            B::Kconfig => (
                (self.selected()).map_or(Vec::new(), |n| {
                    kconfig_lines(&self.cfg.colors, &self.kconfig_report(n)).0
                }),
                Vec::new(),
                0..0,
            ),
            _ if self.on_pin() => (self.pin_context(), Vec::new(), 0..0),
            _ => match self.selected() {
                Some(n) => context_lines(&self.cfg.colors, &self.context_report(n)),
                None => (Vec::new(), Vec::new(), 0..0),
            },
        };
        // Words naming a node are links, except in lines that open a file.
        let (mut out, mut starts) = (Vec::new(), Vec::new());
        for (k, l) in lines.into_iter().enumerate() {
            starts.push(out.len());
            let l = if plain.contains(&k) {
                l
            } else {
                self.link_line(l)
            };
            out.extend(wrap(l, usize::from(width), None));
        }
        let opens = opens.into_iter().map(|(i, f, at)| (starts[i], f, at));
        (out, opens.collect())
    }

    /// The width inside info block `b` as last drawn, 58 when it is not in the layout.
    fn inner_width(&self, b: B) -> u16 {
        let r = self.areas.iter().find(|(x, _)| *x == b);
        r.map_or(60, |(_, r)| r.width).saturating_sub(2)
    }

    /// The block that shares `b`'s place as its other tab, when Kconfig and Context share one.
    fn tab_other(&self, b: B) -> Option<B> {
        let other = match b {
            B::Kconfig => B::Context,
            B::Context => B::Kconfig,
            _ => return None,
        };
        let drawn = |x| self.areas.iter().any(|a| a.0 == x);
        (drawn(b) && !drawn(other) && self.cfg.layout.blocks.contains(&other)).then_some(other)
    }

    /// The full Kconfig entries of the selected node in a popup.
    fn kconfig_info(&mut self) {
        if let Some(n) = self.selected() {
            let k = report::kconfig(&self.p, n);
            self.popup = Popup::Info(Self::kconfig_entry(&self.cfg.colors, &k), 0);
        }
    }

    // ---- drawing ----

    /// Over [`NARROW`] columns: Nodes, Sources and Kconfig over Context side by side, Files under
    /// the last two. Narrower: Nodes and Sources on top, Files under them, then Kconfig or Context.
    fn layout(&self, body: Rect) -> Vec<(B, Rect)> {
        let l = &self.cfg.layout;
        let on = |b: B| l.blocks.contains(&b);
        let weight = |show: bool, w: u8| {
            if show {
                C::Fill(w.into())
            } else {
                C::Length(0)
            }
        };
        let row = |cs: Vec<C>, a: Rect| Layout::horizontal(cs).split(a);
        let col = |cs: Vec<C>, a: Rect| Layout::vertical(cs).split(a);
        let info = INFO.map(on);
        let mut out = Vec::new();
        if body.width <= NARROW {
            let top = on(B::Nodes) || on(B::Sources);
            let v = col(
                vec![
                    weight(top, 8),
                    weight(info[0], 7),
                    weight(info[1] || info[2], 5),
                ],
                body,
            );
            let top = row(
                vec![weight(on(B::Nodes), 2), weight(on(B::Sources), 3)],
                v[0],
            );
            let tab = [self.tab, B::Kconfig, B::Context]
                .into_iter()
                .find(|b| on(*b));
            out.extend([(B::Nodes, top[0]), (B::Sources, top[1]), (B::Files, v[1])]);
            out.extend(tab.map(|b| (b, v[2])));
        } else {
            let (nw, tw) = (l.nodes_width.0, l.text_width.0);
            let rest = 100u8.saturating_sub(nw).saturating_sub(tw);
            let n = match on(B::Nodes) {
                true => C::Percentage(nw.into()),
                false => C::Length(0),
            };
            // Files under Text and the info column, as tall as its rows: from three tenths to
            // half of the screen.
            let c = row(vec![n, C::Fill(1)], body);
            let h = body.height;
            let rows = self.files_rows(c[1].width.saturating_sub(2)).len() as u16 + 2;
            let files = rows.clamp(h * 3 / 10, h / 2);
            let v = col(
                vec![C::Fill(1), C::Length(if info[0] { files } else { 0 })],
                c[1],
            );
            let top = row(
                vec![weight(on(B::Sources), tw), weight(info[1] || info[2], rest)],
                v[0],
            );
            let k = col(vec![weight(info[1], 1), weight(info[2], 1)], top[1]);
            out.extend([
                (B::Nodes, c[0]),
                (B::Sources, top[0]),
                (B::Files, v[1]),
                (B::Kconfig, k[0]),
                (B::Context, k[1]),
            ]);
        }
        out.retain(|(b, r)| on(*b) && r.area() > 0);
        out
    }

    pub fn draw(&mut self, f: &mut Frame) {
        let c = self.cfg.colors;
        if self.selected().is_some_and(|n| n.path != self.txt.node) {
            self.goto_selected();
        }
        let [title, body, status, keys] =
            Layout::vertical([C::Length(1), C::Fill(1), C::Length(1), C::Length(1)])
                .areas(f.area());

        let file = match &self.p.live {
            Some(_) => dtective::live::FDT.into(),
            None => (self.p.dts.file_name()).map_or(String::new(), |n| n.to_string_lossy().into()),
        };
        let head = Line::from(vec![
            format!(" {} ", dtective::NAME).bold(),
            format!(" {file}  ").into(),
        ]);
        // The app, board and build dir right of the rest, cut when there is no room.
        let [left, right] = Layout::horizontal([C::Length(head.width() as u16), C::Fill(1)])
            .spacing(1)
            .areas(title);
        f.render_widget(head, left);
        // The values alone: app, board, the build dir's last two parts.
        let last = |p: &Path, n: usize| {
            let parts: Vec<_> = p.iter().map(|c| c.to_string_lossy()).collect();
            parts[parts.len().saturating_sub(n)..].join("/")
        };
        let what = match self.p.build() {
            Some(b) => Line::from(vec![
                last(&b.app_dir, 1).into(),
                " · ".fg(c.muted),
                b.board.clone().bold(),
                " · ".fg(c.muted),
                format!("{} ", last(Path::new(&self.p.rel(&b.dir)), 2)).into(),
            ]),
            None if self.p.live.is_some() => self.live_title(),
            // The dtb's name, the kernel release and the build dir.
            None => match &self.p.context {
                dtective::project::Context::Kernel(k) => Line::from(vec![
                    self.p
                        .dts
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .bold(),
                    " · ".fg(c.muted),
                    dtective::linux_used::release(k).into(),
                    " · ".fg(c.muted),
                    format!("{} ", last(&k.dir, 1)).into(),
                ]),
                _ => Line::default(),
            },
        };
        let fits = what.width() <= usize::from(right.width);
        f.render_widget(if fits { what.right_aligned() } else { what }, right);

        let errors = &self.p.merged.errors;
        // The problem on the cursor's line, and the key that fixes it.
        let problem = self.cursor_problem(false).map(|p| {
            let fix = (p.edit.is_some() && self.p.build().is_some())
                .then_some("  f fixes it in the overlay");
            Line::from(vec![
                problems::mark(&c, p.severity),
                format!(" {}", p.message).into(),
                fix.unwrap_or_default().fg(c.muted),
            ])
        });
        let mut msg = match (&self.txt.search, problem, errors.first()) {
            (Some(q), ..) => format!("find: {q}▏ (Enter next, Esc close)").into(),
            _ if !self.status.is_empty() => Line::from(self.status.clone()),
            (_, Some(p), _) => p,
            (.., None) => (self.live_note())
                .unwrap_or("no syntax errors".into())
                .into(),
            (.., Some((r, m))) => format!(
                "{} syntax errors, first at line {}: {m}",
                errors.len(),
                r + 1
            )
            .into(),
        };
        let quiet = msg
            .spans
            .first()
            .is_some_and(|s| s.content.starts_with("no syntax"));
        msg.spans.insert(0, " ".into());
        f.render_widget(msg, status);
        if let (Some(note), true) = (&self.opened, self.status.is_empty() && quiet) {
            f.render_widget(Line::from(note.clone()).fg(c.muted).centered(), status);
        }
        let mut right = self.problem_counts();
        if self.p.stale > 0 {
            right.push(format!("{} sources newer than build ", self.p.stale).fg(c.warning));
        }
        f.render_widget(Line::from(right).right_aligned(), status);
        let mut k = vec![Span::raw(" ")];
        // Only the keys that fit whole.
        let mut room = usize::from(keys.width).saturating_sub(1);
        for (key, what) in self.keys() {
            let w = chars(&key) + chars(&what) + 1;
            if w > room {
                break;
            }
            room = room.saturating_sub(w + 2);
            k.push(key.fg(c.accent).bold());
            k.push(format!(" {what}  ").fg(c.muted));
        }
        f.render_widget(Line::from(k), keys);

        if matches!(self.focus, B::Kconfig | B::Context) {
            self.tab = self.focus;
        }
        self.areas = self.layout(body);
        for (b, r) in self.areas.clone() {
            self.draw_block(f, b, r);
        }
        if self.problems.open {
            // Beside the tree, so the marks there stay in view.
            let nodes = self.areas.iter().find(|(b, _)| *b == B::Nodes);
            let x = nodes.map_or(body.x, |(_, r)| r.right());
            self.draw_problems(f, Rect::new(x, body.y, body.right() - x, body.height));
        }
        // With a popup open only its own links count.
        let shown = self.draw_popup(f, body).unwrap_or(body);
        self.popup_at = shown;
        let buf = f.buffer_mut();
        self.links = match shown != body || self.problems.open {
            true => {
                let named = self.named_over();
                link::scan(buf, shown, |w, under| self.word_target(&named, w, under))
            }
            false => (self.areas.iter())
                .flat_map(|&(b, r)| {
                    let (r, named) = (r.inner(Margin::new(1, 1)), self.named(b));
                    let mut l = link::scan(buf, r, |w, under| self.word_target(&named, w, under));
                    if b == B::Sources {
                        l.extend(link::find(buf, r, &self.drawn_macros()));
                    }
                    l
                })
                .collect(),
        };
        // The title bar names the merged devicetree.
        let named = self.named(B::Nodes);
        let to = |w: &str, under| self.word_target(&named, w, under);
        self.links.extend(link::scan(f.buffer_mut(), title, to));
        if let Some((stem, to)) = self.save.take() {
            let file = to.file(&export::screen(f.buffer_mut()));
            self.status = match export::save(&stem, to.ext(), &file) {
                Ok(f) => format!(
                    "saved {}",
                    dtective::slashed(&std::path::absolute(&f).unwrap_or(f))
                ),
                Err(e) => format!("cannot save {}.{}: {e}", dtective::slashed(&stem), to.ext()),
            };
        }
        // The word under the pointer that a click acts on, drawn as a link while the pointer is on it.
        if let Some(r) = self.hovered() {
            let buf = f.buffer_mut();
            for x in r.left()..r.right() {
                let cell = &mut buf[(x, r.y)];
                if !cell.modifier.contains(Modifier::UNDERLINED) {
                    cell.set_style(Style::new().fg(c.reference).underlined());
                }
            }
        }
    }

    /// The screen as the next frame draws it, into `NAME-<the selected node's label or name>`
    /// in the current directory.
    fn save_as(&mut self, to: export::Format) {
        let node = self.selected().map(|n| n.labels.first().unwrap_or(&n.name));
        let node = node.map(|n| n.replace(['/', '\\'], "")).unwrap_or_default();
        let stem = match node.is_empty() {
            true => dtective::NAME.to_string(),
            false => format!("{}-{node}", dtective::NAME),
        };
        self.save = Some((stem.into(), to));
    }

    fn draw_block(&mut self, f: &mut Frame, b: B, r: Rect) {
        let c = self.cfg.colors;
        let who = self.selected().map_or(Span::default(), |n| {
            let name = n.labels.first().unwrap_or(&n.name).clone();
            name.fg(hue(&c, &self.p, &n.path))
        });
        let title = match b {
            B::Nodes => self.nodes_title().into(),
            B::Sources => " Sources ".into(),
            B::Files => Line::from(vec![" Files · ".into(), who, " ".into()]),
            _ => format!(" {b:?} ").into(),
        };
        let block = frame(&c, title, self.focus == b);
        let inner = block.inner(r);
        f.render_widget(block, r);
        match b {
            B::Nodes => self.draw_nodes(f, inner),
            B::Sources => {
                self.txt.marks = self.text_problems();
                self.api_notes(inner.width, inner.height);
                self.txt.render(inner, f.buffer_mut());
            }
            _ => {
                let (mut lines, opens) = match b {
                    B::Files => (Vec::new(), Vec::new()),
                    _ => self.lines_opens(b, inner.width),
                };
                let picked = match b {
                    B::Files => {
                        self.files_drawn(&mut lines, inner);
                        None
                    }
                    // On a line with more than one link, the picked one alone.
                    _ => self.link_pick(b, &lines, opens).map(|(i, t)| {
                        let alone = t.iter().filter(|x| x.0 == t[i].0).count() > 1;
                        (t[i].0, alone.then_some(t[i].2))
                    }),
                };
                if let (true, Some((i, None))) = (self.focus == b, picked) {
                    let l = &mut lines[i];
                    *l = std::mem::take(l).reversed();
                }
                // Kconfig and Context sharing a place: the two names, as the Nodes views show.
                if self.tab_other(b).is_some() {
                    let tab = |t: B| match format!(" {t:?} ") {
                        s if t == b => s.fg(c.accent).reversed().bold(),
                        s => s.fg(c.muted),
                    };
                    let bar = vec![
                        tab(B::Kconfig),
                        "·".fg(c.muted),
                        tab(B::Context),
                        "      ←→ switch".fg(c.muted),
                    ];
                    lines.splice(0..0, [Line::from(bar), Line::default()]);
                }
                let p = Paragraph::new(lines).wrap(Wrap { trim: false });
                let max = max_scroll(&p, inner);
                self.scroll_max[b as usize] = max;
                let s = &mut self.scroll[b as usize];
                *s = (*s).min(max);
                f.render_widget(p.scroll((*s, 0)), inner);
                let (top, bar) = (
                    usize::from(*s),
                    if self.tab_other(b).is_some() { 2 } else { 0 },
                );
                let row = picked.and_then(|(i, r)| Some(((i + bar).checked_sub(top)?, r?)));
                if let (true, Some((y, r))) = (self.focus == b, row) {
                    let r = Rect::new(inner.x + r.x, inner.y + y as u16, r.width, 1);
                    f.buffer_mut()
                        .set_style(r.intersection(inner), Style::new().reversed());
                }
            }
        }
    }

    /// The popup, when one is open, and where it is.
    fn draw_popup(&self, f: &mut Frame, body: Rect) -> Option<Rect> {
        let (title, lines, scroll) = match &self.popup {
            Popup::None => return None,
            Popup::Palette(q, sel) => return Some(self.draw_palette(f, body, q, *sel)),
            Popup::Help(s) => return Some(self.draw_help(f, body, *s)),
            Popup::Build(i) => {
                let lines = self.link_lines(self.build_lines(*i));
                match self.p.zephyr() {
                    true => (" Build error explained ", lines, 0),
                    false => (" Kernel log line explained ", lines, 0),
                }
            }
            Popup::Info(lines, s) => {
                let lines = self.link_lines(lines.clone());
                (" Info · ↑↓ scroll · Esc close ", lines, *s)
            }
            Popup::List(items, i, q) => {
                let lines = filtered(items, q).into_iter().enumerate().map(|(j, p)| {
                    let line = Line::from(p.clone());
                    if j == *i { line.reversed() } else { line }
                });
                let mut lines: Vec<Line> = lines.collect();
                if !q.is_empty() {
                    lines.insert(
                        0,
                        Line::from(format!("find: {q}▏")).fg(self.cfg.colors.accent),
                    );
                }
                (" jump to a node · type to filter ", lines, 0)
            }
        };
        let mut area = body.centered(C::Percentage(70), C::Percentage(60));
        if let Popup::Build(_) | Popup::Info(..) = self.popup {
            area = body.centered(C::Percentage(80), C::Percentage(80));
        }
        f.render_widget(Clear, area);
        let p = Paragraph::new(wrap_all(lines, area.width.saturating_sub(2)))
            .wrap(Wrap { trim: false });
        let max = max_scroll(&p, area.inner(ratatui::layout::Margin::new(1, 1)));
        self.popup_max.set(max);
        let p = p.scroll((scroll.min(max), 0));
        f.render_widget(p.block(frame(&self.cfg.colors, title.into(), true)), area);
        Some(area)
    }

    /// The footer: the six keys from the action table, or the keys of what is open.
    fn keys(&self) -> Vec<(String, String)> {
        let own = if let Some(k) = self.problem_keys() {
            k
        } else if !matches!(self.popup, Popup::None) {
            vec![("Esc".into(), "close")]
        } else {
            let (nodes, live) = (self.focus == B::Nodes, self.p.live.is_some());
            let all = self.cfg.keys.footer(nodes, live).into_iter();
            return all.map(|(k, w)| (k.into(), w)).collect();
        };
        own.into_iter().map(|(k, w)| (k, w.into())).collect()
    }

    // ---- input ----

    /// Popups first, then text being typed, then the keys the focused block owns, then the
    /// action table. Blocks own plain keys only: Ctrl and Alt keys are actions everywhere.
    pub fn handle(&mut self, ev: Event) {
        use palette::Scope::{Always, Any, Live, Nodes};
        let key = match &ev {
            Event::Key(k) if k.kind == KeyEventKind::Press => *k,
            Event::Mouse(m) => return self.mouse(&ev, *m),
            Event::Paste(s) => return self.paste(s),
            _ => return,
        };
        self.was_moving = std::mem::take(&mut self.moving);
        self.status.clear();
        let (ctrl, plain) = (
            key.modifiers.contains(M::CONTROL),
            !key.modifiers.intersects(M::CONTROL | M::ALT),
        );
        if ctrl && let Some(run) = self.cfg.keys.action_for(key, &[Always]) {
            return run(self);
        }
        if self.popup_key(key) {
            return;
        }
        let owned = plain
            && (self.typing_key(&ev, key)
                || match self.problems.open {
                    true => self.problems_key(key),
                    false => self.block_key(&ev, key),
                });
        if owned {
            return;
        }
        // Esc in Nodes once there is nothing left to close.
        if plain && key.code == K::Esc && self.focus == B::Nodes {
            self.quit = true;
            return;
        }
        let nodes = self.focus == B::Nodes && !self.problems.open;
        let scopes = if nodes {
            &[Any, Always, Nodes][..]
        } else {
            &[Any, Always]
        };
        let live = self.p.live.as_ref().map(|_| Live);
        let scopes = [scopes, live.as_slice()].concat();
        if let Some(run) = self.cfg.keys.action_for(key, &scopes) {
            return run(self);
        }
        let text = self.focus == B::Sources && !self.problems.open;
        if text && plain && matches!(key.code, K::Char(_) | K::Delete) {
            self.status = format!(
                "the text is view-only: {} opens your editor here",
                self.edit_key()
            );
        }
    }

    /// The first key of Open in editor, for the hints that name it.
    fn edit_key(&self) -> &str {
        let k = self.cfg.keys.named("Open in editor").next();
        k.unwrap_or("the command palette")
    }

    /// Pasted text goes where text is typed, as if typed; anywhere else it is dropped, so that
    /// it runs no keys.
    fn paste(&mut self, s: &str) {
        let typing = match &self.popup {
            Popup::List(..) | Popup::Palette(..) => true,
            Popup::None => {
                matches!(self.filter, Some((_, true)))
                    || (self.focus == B::Sources && self.txt.search.is_some())
            }
            _ => false,
        };
        for c in s.chars().filter(|c| typing && !c.is_control()) {
            self.handle(Event::Key(KeyEvent::from(K::Char(c))));
        }
    }

    /// Keys while text is typed: the tree filter, the find in the text.
    fn typing_key(&mut self, ev: &Event, key: KeyEvent) -> bool {
        if let Some((q, typing @ true)) = &mut self.filter {
            match key.code {
                K::Esc => self.clear_filter(),
                K::Enter | K::Down => *typing = false,
                K::Backspace => drop(q.pop()),
                K::Char(c) => q.push(c),
                _ => {}
            }
            self.follow_filter();
        } else if self.focus == B::Sources && self.txt.search.is_some() {
            self.txt.handle(ev);
        } else {
            return false;
        }
        true
    }

    /// Keys the focused block owns; false leaves the key to the action table.
    fn block_key(&mut self, ev: &Event, key: KeyEvent) -> bool {
        match self.focus {
            B::Nodes => self.tree_key(key),
            B::Sources => self.text_key(ev, key),
            B::Files => self.files_key(key) || self.info_key(B::Files, key),
            b => self.info_key(b, key),
        }
    }

    fn tree_key(&mut self, key: KeyEvent) -> bool {
        let start = (!self.was_moving).then(|| self.view());
        let rows = self.nodes.view != NodeView::Tree;
        // In the Kind and Board views: whether the row folds others, and whether it is a pin.
        let (folds, pin) = match self.outline_to() {
            Some((to, folds)) => (folds, matches!(to, nodes::To::Pin(_))),
            None => (false, false),
        };
        let t = self.node_tree();
        let changed = match key.code {
            K::Up => t.key_up(),
            K::Down => t.key_down(),
            K::Left => t.key_left(),
            K::Right => t.key_right(),
            K::Home => t.select_first(),
            K::End => t.select_last(),
            K::PageUp => t.select_relative(|i| i.map_or(0, |i| i.saturating_sub(20))),
            K::PageDown => t.select_relative(|i| i.map_or(0, |i| i + 20)),
            // A row of the Kind or Board view that folds others.
            K::Enter if folds => t.toggle_selected(),
            // The users of a pin are links in Context.
            K::Enter if pin => {
                self.remember();
                if self.cfg.layout.blocks.contains(&B::Context) {
                    self.focus = B::Context;
                }
                false
            }
            K::Enter => {
                self.focus = B::Sources;
                false
            }
            K::Esc if self.filter.is_some() => {
                self.clear_filter();
                false
            }
            _ => return false,
        };
        if changed {
            if rows {
                self.outline_moved();
            }
            self.on_select();
            self.moving = true;
            if let Some(v) = start {
                self.left(v);
            }
        }
        true
    }

    /// The Sources block never changes the text: Enter follows the link on the cursor line; Esc goes
    /// back to Nodes; the rest moves.
    fn text_key(&mut self, ev: &Event, key: KeyEvent) -> bool {
        match key.code {
            // A rule opens its file, a child leads to its node.
            K::Enter => {
                let a = self.txt.at.get(self.txt.row()).cloned().unwrap_or_default();
                let link = self.txt.link(self.txt.row());
                let to = a
                    .child
                    .or(link.and_then(|t| link::target(&self.p.merged, t)));
                match to {
                    _ if a.rule => self.edit_at(a.file, a.line),
                    Some(p) => self.follow(&p),
                    None => {
                        let e = self.edit_key();
                        self.status = format!("no link on this line: {e} opens your editor here");
                    }
                }
            }
            K::Esc => self.focus = B::Nodes,
            K::Up | K::Down | K::Left | K::Right | K::PageUp | K::PageDown | K::Home | K::End => {
                self.txt.handle(ev);
                // The rows under the cursor's new property in view too.
                self.api_notes(self.inner_width(B::Sources), self.txt.area.height);
                self.txt.show_cursor();
            }
            _ => return false,
        }
        true
    }

    /// Files, Kconfig, Context: ↑↓ pick a link (else scroll) and Enter follows it, ←→ switch
    /// between Kconfig and Context where they share a place, Esc goes back to Nodes; `?` in Kconfig shows the full entries.
    fn info_key(&mut self, b: B, key: KeyEvent) -> bool {
        if self.link_key(key) {
            return true;
        }
        if (b, key.code) == (B::Kconfig, K::Char('?')) {
            self.kconfig_info();
            return true;
        }
        if let (K::Left | K::Right, Some(o)) = (key.code, self.tab_other(b)) {
            (self.focus, self.tab) = (o, o);
            return true;
        }
        let s = &mut self.scroll[b as usize];
        match (
            scrolled(*s, key.code, self.scroll_max[b as usize]),
            key.code,
        ) {
            (Some(n), _) => *s = n,
            (None, K::Esc) => self.focus = B::Nodes,
            _ => return false,
        }
        true
    }

    /// Where the link under the pointer is drawn, from the last frame.
    fn hovered(&self) -> Option<Rect> {
        let p = self.pointer?;
        self.links.iter().find(|(r, _)| r.contains(p)).map(|l| l.0)
    }

    fn mouse(&mut self, ev: &Event, m: MouseEvent) {
        self.pointer = Some(Position::new(m.column, m.row));
        if let Popup::Palette(..) = self.popup {
            return self.palette_mouse(m);
        }
        let pos = Position::new(m.column, m.row);
        let link = self.links.iter().find(|(r, _)| r.contains(pos));
        if let (Mk::Down(MouseButton::Left), Some((_, t))) = (m.kind, link) {
            let t = t.clone();
            let text = self
                .areas
                .iter()
                .any(|(b, r)| *b == B::Sources && r.contains(pos));
            if text && !self.problems.open && matches!(self.popup, Popup::None) {
                self.focus = B::Sources;
            }
            return self.act(t);
        }
        let Some(&(b, _)) = self.areas.iter().find(|(_, r)| r.contains(pos)) else {
            return;
        };
        if !matches!(self.popup, Popup::None) {
            return;
        }
        if self.problems.open {
            let code = match m.kind {
                Mk::ScrollDown => K::Down,
                Mk::ScrollUp => K::Up,
                _ => return,
            };
            self.problems_key(KeyEvent::from(code));
            return;
        }
        let click = matches!(m.kind, Mk::Down(MouseButton::Left));
        if click {
            self.focus = b;
        }
        match (b, m.kind) {
            (B::Nodes, kind) => self.nodes_mouse(kind, pos),
            (B::Sources, _) => self.txt.handle(ev),
            (B::Files, _) if click => {
                let top = self
                    .areas
                    .iter()
                    .find(|(b, _)| *b == B::Files)
                    .map_or(0, |a| a.1.y);
                let row = self.scroll[B::Files as usize] + pos.y.saturating_sub(top + 1);
                self.files_click(usize::from(row));
            }
            (_, Mk::ScrollDown) => {
                let s = self.scroll[b as usize].saturating_add(3);
                self.scroll[b as usize] = s.min(self.scroll_max[b as usize])
            }
            (_, Mk::ScrollUp) => {
                self.scroll[b as usize] = self.scroll[b as usize].saturating_sub(3)
            }
            _ => {}
        }
    }

    fn popup_key(&mut self, key: KeyEvent) -> bool {
        let mut pick = None;
        match &mut self.popup {
            Popup::None => return false,
            Popup::Palette(..) => self.palette_key(key),
            Popup::Help(s) | Popup::Info(_, s) => {
                match scrolled(*s, key.code, self.popup_max.get()) {
                    Some(n) => *s = n,
                    None => self.popup = Popup::None,
                }
            }
            Popup::Build(i) => {
                let i = *i;
                self.build_key(i, key);
            }
            Popup::List(items, i, q) => match key.code {
                K::Up => *i = i.saturating_sub(1),
                K::Down => *i = (*i + 1).min(filtered(items, q).len().saturating_sub(1)),
                K::Enter => pick = filtered(items, q).get(*i).map(|s| (*s).clone()),
                K::Char(c) => (*q, *i) = (format!("{q}{c}"), 0),
                K::Backspace => drop(q.pop()),
                _ => self.popup = Popup::None,
            },
        }
        if let Some(item) = pick {
            self.popup = Popup::None;
            // The item is `label: name  /path`.
            self.follow(item.rsplit(' ').next().unwrap_or_default());
        }
        true
    }

    /// A frame after the events waiting, a reload, what the background work gives, and when the
    /// marks of a reload's changes go; none while nothing changes.
    fn event_loop(&mut self, term: &mut DefaultTerminal) -> Result<()> {
        let mut stale = true;
        while !self.quit {
            // A frame that saves the screen sets the status line, which the next one shows.
            let saving = self.save.is_some();
            if stale {
                term.draw(|f| self.draw(f))?;
            }
            stale = self.launch.is_some() || saving;
            self.run_editor(term)?;
            if self.p.watch.due() {
                stale |= self.check_watch();
            }
            stale |= self.landed();
            if !self.changed.0.is_empty() && self.changed.1.elapsed() >= Duration::from_secs(3) {
                self.changed.0.clear();
                stale = true;
            }
            let mut wait = Duration::from_millis(200);
            while !self.quit && event::poll(wait)? {
                wait = Duration::ZERO;
                let ev = event::read()?;
                // A pointer move that keeps the same link under it, or none, needs no frame.
                let (moved, was) = (
                    matches!(ev, Event::Mouse(m) if m.kind == Mk::Moved),
                    self.hovered(),
                );
                self.handle(ev);
                stale |= !moved || self.hovered() != was;
            }
        }
        Ok(())
    }
}

/// Run the app; the terminal is restored on exit and on panic.
pub fn run(mut app: App) -> Result<()> {
    let mut term = ratatui::init();
    // A scan thread's panic leaves the terminal alone: joined() reports it.
    let main = std::thread::current().id();
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == main {
            let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
            hook(info);
        }
    }));
    let result = execute!(io::stdout(), EnableMouseCapture, EnableBracketedPaste)
        .map_err(Into::into)
        .and_then(|()| app.event_loop(&mut term));
    let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    result
}

/// The result of a finished background scan.
fn joined<T>(h: &mut Option<JoinHandle<Result<T, String>>>) -> Option<Result<T, String>> {
    let h = h.take_if(|h| h.is_finished())?;
    Some(
        h.join()
            .unwrap_or_else(|_| Err("the build scan failed".into())),
    )
}

/// A note why a block has nothing to show: in the error colour for an error, else muted.
fn note(c: &Colors, n: &Note) -> Line<'static> {
    match n.error {
        true => Line::from(n.text.clone()).fg(c.error),
        false => dim(c, n.text.clone()),
    }
}

/// `s` moved by a scroll key (↑↓, PageUp, PageDown, Home), at most to `max`; `None` for other keys.
fn scrolled(s: u16, code: K, max: u16) -> Option<u16> {
    Some(match code {
        K::Up => s.saturating_sub(1),
        K::Down => s.saturating_add(1).min(max),
        K::PageUp => s.saturating_sub(10),
        K::PageDown => s.saturating_add(10).min(max),
        K::Home => 0,
        _ => return None,
    })
}

/// The item after `cur` in `all`, wrapping round.
fn next<T: Copy + PartialEq>(all: &[T], cur: T) -> T {
    let i = all.iter().position(|x| *x == cur).unwrap_or(0);
    all[(i + 1) % all.len()]
}

/// The command that opens `file` at `line`: `config` with `{file}` and `{line}` filled in, else
/// `env` (`$VISUAL` or `$EDITOR`) with the line in the form that editor takes: `-g file:line` for
/// VS Code and its forks, `file:line` for Zed, Sublime Text and Helix, `+line file` for the rest.
/// Double quotes keep a path with spaces in one word.
/// Editors that take `-g file:line`, all of them window editors.
const VS_CODES: [&str; 5] = ["code", "code-insiders", "codium", "cursor", "windsurf"];

/// Whether `argv` opens a window of its own and returns at once, so that it needs no terminal:
/// VS Code and its forks, Zed and Sublime Text, unless told to wait for the file to close.
fn gui_editor(argv: &[String]) -> bool {
    let name = Path::new(&argv[0])
        .file_stem()
        .map(|n| n.to_string_lossy().to_lowercase());
    let name = name.unwrap_or_default();
    let window =
        VS_CODES.contains(&name.as_str()) || ["zed", "zeditor", "subl"].contains(&name.as_str());
    window && !argv[1..].iter().any(|a| a == "--wait" || a == "-w")
}

fn editor_argv(
    config: Option<&str>,
    env: Option<String>,
    file: &Path,
    line: usize,
) -> Option<Vec<String>> {
    let (file, line) = (file.to_string_lossy(), line.to_string());
    let argv: Vec<String> = match config {
        Some(c) => (words(c).iter())
            .map(|w| w.replace("{file}", &file).replace("{line}", &line))
            .collect(),
        None => {
            let env = env.filter(|e| !e.trim().is_empty())?;
            let mut argv = words(&env);
            let at = format!("{file}:{line}");
            let name = Path::new(&argv[0])
                .file_stem()
                .map(|n| n.to_string_lossy().to_lowercase());
            match name.as_deref().unwrap_or_default() {
                n if VS_CODES.contains(&n) => argv.extend(["-g".into(), at]),
                "zed" | "zeditor" | "subl" | "hx" | "helix" => argv.push(at),
                // Notepad takes `+7` for a file name.
                "notepad" => argv.push(file.into()),
                _ => argv.extend([format!("+{line}"), file.into()]),
            }
            argv
        }
    };
    (!argv.is_empty()).then_some(argv)
}

/// `cmd` split at whitespace outside double quotes, the quotes dropped; a backslash is kept.
fn words(cmd: &str) -> Vec<String> {
    let (mut out, mut word, mut quoted) = (Vec::new(), None::<String>, false);
    for c in cmd.chars().chain([' ']) {
        match c {
            '"' => {
                quoted = !quoted;
                word.get_or_insert_default();
            }
            c if c.is_whitespace() && !quoted => out.extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    out
}

/// The program `name` runs. On Windows a bare name is looked up in PATH with the extensions of
/// PATHEXT, as a shell does: Command tries only `.exe`, and VS Code installs `code.cmd`.
fn program(name: &str) -> PathBuf {
    #[cfg(windows)]
    if Path::new(name).extension().is_none() && !name.contains(['/', '\\']) {
        let exts = std::env::var("PATHEXT").unwrap_or(".COM;.EXE;.BAT;.CMD".into());
        let path = std::env::var_os("PATH").unwrap_or_default();
        let found = (std::env::split_paths(&path))
            .flat_map(|d| exts.split(';').map(move |e| d.join(format!("{name}{e}"))))
            .find(|p| p.is_file());
        if let Some(p) = found {
            return p;
        }
    }
    name.into()
}

/// The items that contain `q`: first those whose text before a double space (a node's
/// `label: name` before its path) does, then the rest, each in list order.
fn filtered<'a>(items: &'a [String], q: &str) -> Vec<&'a String> {
    let (mut named, rest): (Vec<_>, Vec<_>) = (items.iter())
        .filter(|i| i.contains(q))
        .partition(|i| i.split("  ").next().is_some_and(|h| h.contains(q)));
    named.extend(rest);
    named
}

/// The tree path of the first node, in tree order, that `found` holds for, left in `at`.
fn first_hit(nodes: &[Node], found: &dyn Fn(&Node) -> bool, at: &mut Vec<usize>) -> bool {
    for (i, n) in nodes.iter().enumerate() {
        at.push(i);
        if found(n) || first_hit(&n.children, found, at) {
            return true;
        }
        at.pop();
    }
    false
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// `s` cut to `n` characters, with `…` when cut.
fn fit(s: &str, n: usize) -> String {
    if chars(s) <= n {
        return s.to_string();
    }
    let cut: String = s.chars().take(n.saturating_sub(1)).collect();
    format!("{cut}…")
}

/// `s` as a line in the muted colour.
fn dim(c: &Colors, s: impl Into<String>) -> Line<'static> {
    Line::from(s.into()).fg(c.muted)
}

/// `lines` broken to fit `width` columns, each as [`wrap`] breaks it.
fn wrap_all(lines: Vec<Line<'static>>, width: u16) -> Vec<Line<'static>> {
    let w = usize::from(width);
    lines.into_iter().flat_map(|l| wrap(l, w, None)).collect()
}

/// `line` broken at spaces (a word too long for a line after a `/`, `,` or `(`) into lines at most `width`
/// columns wide, trailing spaces dropped, so a line that fits never wraps. The lines after the
/// first start `hang` columns in when that is in the left two thirds and the next word fits there;
/// `None` picks the column of the text after the last run of two or more spaces before the break
/// (the value of `name  value`, a table column) on the same terms, else where a sentence starts;
/// else they start two columns in from where the line starts.
fn wrap(line: Line<'static>, width: usize, hang: Option<usize>) -> Vec<Line<'static>> {
    use unicode_width::UnicodeWidthChar;
    let cw = |c: char| c.width().unwrap_or(0);
    if line.width() <= width || width < 8 {
        return vec![line];
    }
    let all: Vec<(char, Style)> = (line.spans.iter())
        .flat_map(|s| s.content.chars().map(|c| (c, s.style)))
        .collect();
    let cells = &all[..all.iter().rposition(|c| c.0 != ' ').map_or(0, |i| i + 1)];
    let cols = |r: &[(char, Style)]| r.iter().map(|c| cw(c.0)).sum::<usize>();
    let rebuild = |r: &[(char, Style)], indent: usize| {
        let mut spans = vec![Span::raw(" ".repeat(indent))];
        for &(c, style) in r {
            match spans.last_mut() {
                Some(s) if s.style == style => s.content.to_mut().push(c),
                _ => spans.push(Span::styled(c.to_string(), style)),
            }
        }
        Line::from(spans).style(line.style)
    };
    if cols(cells) <= width {
        return vec![rebuild(cells, 0)];
    }
    let lead = cells.iter().take_while(|c| c.0 == ' ').count();
    let (mut out, mut start, mut indent) = (Vec::new(), 0, 0);
    while start < cells.len() {
        let room = width - indent;
        let (mut k, mut used) = (start, 0);
        while k < cells.len() && used + cw(cells[k].0) <= room {
            used += cw(cells[k].0);
            k += 1;
        }
        let mut brk = k.max(start + 1);
        if k < cells.len() && cells[k].0 != ' ' {
            let floor = if out.is_empty() { lead } else { start };
            if let Some(s) = (floor + 1..k).rev().find(|&i| cells[i].0 == ' ') {
                brk = s;
            } else if let Some(s) = (start + 1..k)
                .rev()
                .find(|&i| matches!(cells[i - 1].0, '/' | ',' | '('))
            {
                brk = s; // a path or macro call too long for a line breaks after `/`, `,` or `(`
            }
            // Not inside a link, which only resolves whole: before it, when text comes first.
            let link = |i: usize| {
                cells[i].1 == cells[i - 1].1
                    && (cells[i].1.add_modifier).contains(ratatui::style::Modifier::UNDERLINED)
            };
            if brk < cells.len() && link(brk) {
                let first = (start + 1..brk).rev().find(|&i| !link(i));
                if let Some(s) = first.filter(|&s| cells[start..s].iter().any(|c| c.0 != ' ')) {
                    brk = s;
                }
            }
        }
        let piece = &cells[start..brk];
        let piece = &piece[..piece.iter().rposition(|c| c.0 != ' ').map_or(0, |i| i + 1)];
        out.push(rebuild(piece, indent));
        start = brk + cells[brk..].iter().take_while(|c| c.0 == ' ').count();
        if out.len() == 1 {
            let rest = &cells[start..];
            let word = cols(&rest[..rest.iter().position(|c| c.0 == ' ').unwrap_or(rest.len())]);
            let gap = (lead + 2..=start.min(cells.len() - 1))
                .rev()
                .find(|&g| cells[g].0 != ' ' && cells[g - 1].0 == ' ' && cells[g - 2].0 == ' ');
            let at = gap.map(|g| cols(&cells[..g]));
            let sentence = cells.last().is_some_and(|c| c.0 == '.');
            indent = match (hang, at) {
                // Not a column so far right that the words break inside it.
                (Some(h), _) if h <= width * 2 / 3 && h + word <= width => h,
                (None, Some(c)) if c <= width * 2 / 3 && c + word <= width => c,
                (None, None) if sentence => lead,
                _ => lead + 2,
            }
            .min(width - 1);
        }
    }
    out
}

/// The colour of the node at `path`: its family's, else the node colour.
fn hue(c: &Colors, p: &Project, path: &str) -> Color {
    c.family(p.kinds().get(path).map(|k| k.family))
}

fn frame(c: &Colors, title: Line<'static>, focused: bool) -> Block<'static> {
    let b = Block::bordered();
    if focused {
        b.title(title.bold()).border_style(c.accent)
    } else {
        b.title(title).border_style(c.muted)
    }
}

/// A line of the merged text with its origin comment in the configured form.
fn origins(l: &str, form: OriginComments) -> String {
    let at = l.find("/* in ").or_else(|| l.find("/* node '"));
    let Some(i) = at.filter(|_| form != OriginComments::Full) else {
        return l.to_string();
    };
    let (code, comment) = l.split_at(i);
    if form == OriginComments::Hidden {
        return code.trim_end().to_string();
    }
    let mut words: Vec<&str> = comment.split(' ').collect();
    let n = words.len();
    if n >= 3 {
        words[n - 2] = words[n - 2].rsplit('/').next().unwrap_or_default();
    }
    format!("{code}{}", words.join(" "))
}

/// The furthest `p` scrolls in `area`: until one empty row follows its last line.
fn max_scroll(p: &Paragraph, area: Rect) -> u16 {
    let n = u16::try_from(p.line_count(area.width)).unwrap_or(u16::MAX);
    n.saturating_add(1).saturating_sub(area.height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::style::{Color, Modifier};
    use std::fs;
    use std::time::SystemTime;

    pub(super) const FIXTURE: &str =
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/zephyr.dts");

    /// The west workspace the fixture's origin comments name files in (see
    /// [`dtective::workspace`]); `None` when it holds no Zephyr tree.
    pub(super) fn workspace() -> Option<PathBuf> {
        dtective::workspace().filter(|ws| ws.join("zephyr/dts/bindings").is_dir())
    }

    /// `dir` in the workspace, such as `zephyr/build`, as text; an absolute `dir` as it is.
    pub(super) fn in_workspace(dir: &str) -> String {
        let ws = dtective::workspace().unwrap_or_default();
        ws.join(dir).to_string_lossy().into()
    }

    /// The fixture opened alone with the workspace's Zephyr bindings in the merged view, uart4
    /// selected, the cursor on its current-speed.
    pub(super) fn uart4() -> App {
        let mut cfg = Config::default();
        cfg.zephyr.workspace = workspace();
        let mut app = App::open(Path::new(FIXTURE), None, cfg).unwrap();
        let row = app
            .p
            .merged
            .find_label("uart4")
            .unwrap()
            .prop("current-speed")
            .unwrap()
            .row;
        app.focus = B::Sources;
        app.goto_row(row);
        app
    }

    /// The workspace's `tsc` test build: the stm32u083c_dk tsc_keys test, whose tsc node
    /// three files write; `None`, with a note, without it.
    pub(super) fn tsc() -> Option<App> {
        let dir = workspace()?.join(dtective::build_dir("tsc"));
        if !dir.join("zephyr/zephyr.dts.pre").exists() {
            eprintln!("skipped: no build at {}", dir.display());
            return None;
        }
        App::open(&dir, None, Config::default()).ok()
    }

    pub(super) fn draw(app: &mut App, w: u16, h: u16) -> Buffer {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        t.backend().buffer().clone()
    }

    pub(super) fn text(buf: &Buffer, r: Rect) -> String {
        // No-break spaces, which keep words together when lines wrap, read as spaces.
        let row = |y| {
            (r.left()..r.right())
                .map(|x| buf[(x, y)].symbol().replace('\u{a0}', " "))
                .collect::<String>()
        };
        (r.top()..r.bottom())
            .map(row)
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) fn key(app: &mut App, code: K, m: M) {
        app.handle(Event::Key(KeyEvent::new(code, m)));
    }

    /// Wait for dtc and the build log, which run in the background.
    /// On a kernel build, the explorer redraws when the compiled drivers land and again when the
    /// search for the selected node lands, with no key pressed.
    #[test]
    fn kernel_scans_land_without_a_key() {
        let dtb = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/linux/used-by/build/arch/arm/boot/dts/acme.dtb"
        );
        let mut app = App::open(Path::new(dtb), None, Config::default()).unwrap();
        let row = app.p.find("/card@3000").unwrap().row;
        app.focus = B::Sources;
        app.goto_row(row);
        let shown = |app: &App| {
            let x = app.context_report(app.selected().unwrap());
            let items = x
                .sections
                .iter()
                .flat_map(|s| &s.groups)
                .flat_map(|g| &g.items);
            let notes = x.notes.iter().map(|n| n.text.clone());
            notes
                .chain(items.map(|i| i.what.clone()))
                .collect::<Vec<_>>()
        };
        let (start, mut seen) = (std::time::Instant::now(), vec![shown(&app)]);
        while seen.len() < 3 && start.elapsed() < Duration::from_secs(60) {
            let new = app.landed();
            let now = shown(&app);
            if Some(&now) != seen.last() {
                assert!(new, "no redraw for {now:?}");
                seen.push(now);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let want = [
            vec!["scanning the build…"],
            vec!["searching the kernel tree…"],
            vec!["mmc-core.c:23"],
        ];
        assert_eq!(seen, want);
    }

    /// On a kernel tree the Kconfig block traces why a driver is not built as on Zephyr, a
    /// Makefile line that does not enter the driver's directory among the steps; that step's
    /// symbol jumps to the Makefile line.
    #[test]
    fn kernel_kconfig_block_traces_why_not_built() {
        let dtb = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/linux/kconfig-trace/build/arch/arm/boot/dts/acme.dtb"
        );
        let editor = Some("vi +{line} {file}".into());
        let cfg = Config {
            editor,
            ..Config::default()
        };
        let mut app = App::open(Path::new(dtb), None, cfg).unwrap();
        let block = |app: &mut App, key: &str| {
            app.focus = B::Sources;
            app.goto_row(app.p.find(key).unwrap().row);
            let start = std::time::Instant::now();
            while app.kconfig_report(app.selected().unwrap()).note.is_some()
                && start.elapsed() < Duration::from_secs(60)
            {
                app.landed();
                std::thread::sleep(Duration::from_millis(10));
            }
            let buf = draw(app, 200, 50);
            text(&buf, area(app, B::Kconfig))
        };
        has(
            &block(&mut app, "/clock-controller@3000"),
            &[
                "✗ ACME_CLK not built · Acme clock of another SoC",
                "│  └ depends on ARCH_OTHER || COMPILE_TEST  ",
                "│    ├ needs ARCH_OTHER not in .config  ",
                "│    └ needs COMPILE_TEST not set · .config:5  ",
            ],
        );
        let k = block(&mut app, "/alarm@6000");
        has(
            &k,
            &[
                "│  └ inside directory on ACME_TSENS not in .config  ",
                "│  =y · .config:10  ",
            ],
        );
        let r = app.kconfig_report(app.selected().unwrap());
        let jumps =
            super::used_by::kconfig_lines(&app.cfg.colors, r.kernel.as_ref().unwrap(), false).1;
        let (name, file, line) = &jumps[1];
        assert!(name == "ACME_TSENS" && file.ends_with("drivers/thermal/Makefile") && *line == 3);
        has(
            &block(&mut app, "/serial@1000"),
            &["│● ACME_UART y · Acme UART  "],
        );
    }

    /// On a kernel tree the kinds wait for the bindings scan, which a second check replaces; the
    /// Sources text takes the kinds of the scan that lands, with no key pressed.
    #[test]
    fn kernel_bindings_colour_the_text_when_they_land() {
        use dtective::project::{Context, Tree};
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux");
        let dtb = fixtures.join("live/board.dtb");
        let mut p = Project::open(&dtb, None, &Default::default()).unwrap();
        p.merged_text = "/ {\n\tserial@1000 { compatible = \"st,stm32h7-uart\"; };\n};\n".into();
        p.merged = dtective::source::parse(&p.merged_text);
        let (dir, source) = (fixtures.clone(), fixtures.join("linux_binding"));
        let arch = "arm".into();
        let kernel = dtective::kernel::Kernel { dir, source, arch };
        (p.tree, p.context) = (Tree::Annotated, Context::Kernel(kernel));
        let mut app = App::with(p, Config::default());
        app.goto_row(app.p.find("/serial@1000").unwrap().row);
        let colour = |app: &mut App| {
            let buf = draw(app, 120, 30);
            let r = area(app, B::Sources);
            let lines = text(&buf, r);
            let (y, line) = (lines.lines().enumerate())
                .find(|(_, l)| l.contains("serial@1000"))
                .unwrap();
            let x = line.chars().position(|c| c == 's').unwrap();
            buf[(r.x + x as u16, r.y + y as u16)].fg
        };
        let before = colour(&mut app);
        assert!(app.p.kinds().get("/serial@1000").is_none());
        app.check();
        settle(&mut app);
        assert_eq!(app.p.kinds()["/serial@1000"].word, "serial");
        assert_ne!(colour(&mut app), before);
    }

    pub(super) fn settle(app: &mut App) {
        let start = std::time::Instant::now();
        while app.problems.running.is_some() && start.elapsed() < Duration::from_secs(60) {
            app.poll_checks();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn press(app: &mut App, code: K) {
        key(app, code, M::NONE);
    }

    /// Runs the action or goes to the node that the palette puts first for `q`, as typed.
    pub(super) fn command(app: &mut App, q: &str) {
        key(app, K::Char('p'), M::CONTROL);
        q.chars().for_each(|c| press(app, K::Char(c)));
        press(app, K::Enter);
    }

    /// Fails naming the first of `all` that `s` lacks.
    pub(super) fn has(s: &str, all: &[&str]) {
        for a in all {
            assert!(s.contains(a), "{a:?} missing in\n{s}");
        }
    }

    pub(super) fn area(app: &App, b: B) -> Rect {
        app.areas.iter().find(|(x, _)| *x == b).unwrap().1
    }

    #[test]
    fn columns() {
        let mut app = uart4();
        let buf = draw(&mut app, 160, 45);
        assert!(text(&buf, area(&app, B::Nodes)).contains("uart4: serial@40010000"));
        assert!(text(&buf, area(&app, B::Sources)).contains("current-speed = < 0x1c200 >"));
        // Where the list wraps depends on the length of the checkout's path.
        let files = text(&buf, area(&app, B::Files)).replace('│', " ");
        let files = files.split_whitespace().collect::<Vec<_>>().join(" ");
        has(
            &files,
            &["Files · uart4 ", "current-speed < 0x1c200 > ← in effect"],
        );
        assert!(text(&buf, area(&app, B::Context)).contains("/chosen zephyr,console"));
        assert!(text(&buf, area(&app, B::Kconfig)).contains("needs a build"));
        // Files under Text and the column of Kconfig over Context.
        let (t, f, c, k) = (
            area(&app, B::Sources),
            area(&app, B::Files),
            area(&app, B::Context),
            area(&app, B::Kconfig),
        );
        assert!(c.x == k.x && k.bottom() <= c.top() && t.right() <= k.left());
        assert!(f.x == t.x && f.right() == c.right() && c.bottom() <= f.top());

        // Blocks left out of the config are not drawn.
        app.cfg.layout.blocks = vec![B::Nodes, B::Sources];
        draw(&mut app, 160, 45);
        assert_eq!(
            app.areas.iter().map(|a| a.0).collect::<Vec<_>>(),
            [B::Nodes, B::Sources]
        );
    }

    /// At 100 columns: Nodes and Sources on top, Files under them, then Kconfig or Context, which
    /// ←→ switch between and Enter on a pin shows.
    #[test]
    fn narrow() {
        let mut app = uart4();
        let buf = draw(&mut app, 100, 40);
        let (n, t, f, k) = (
            area(&app, B::Nodes),
            area(&app, B::Sources),
            area(&app, B::Files),
            area(&app, B::Kconfig),
        );
        assert!(n.y == t.y && n.right() <= t.left() && t.right() == 100);
        assert!(t.bottom() <= f.top() && f.width == 100 && f.bottom() <= k.top());
        assert!(!app.areas.iter().any(|(b, _)| *b == B::Context));
        let s = text(&buf, k);
        has(
            &s,
            &[
                " Kconfig ",
                "Kconfig · Context",
                "←→ switch",
                "needs a build",
            ],
        );
        app.focus = B::Kconfig;
        press(&mut app, K::Right);
        assert_eq!(app.focus, B::Context);
        let buf = draw(&mut app, 100, 40);
        assert!(text(&buf, area(&app, B::Context)).contains("/chosen zephyr,console"));
        press(&mut app, K::Left);
        assert_eq!(app.focus, B::Kconfig);
        // Wider, the two stand apart and ←→ do not switch.
        draw(&mut app, 101, 40);
        assert!(app.areas.iter().any(|(b, _)| *b == B::Context));
        press(&mut app, K::Right);
        assert_eq!(app.focus, B::Kconfig);
        // Context left out of the config: Kconfig alone, no names line.
        app.cfg.layout.blocks.retain(|b| *b != B::Context);
        let buf = draw(&mut app, 100, 40);
        assert!(!text(&buf, area(&app, B::Kconfig)).contains("←→ switch"));
        // Enter on a pin shows its users in Context.
        app.cfg.layout.blocks.push(B::Context);
        app.set_view(NodeView::Board);
        gallery::pick_pin(&mut app, 100, 40);
        press(&mut app, K::Enter);
        draw(&mut app, 100, 40);
        assert_eq!(app.focus, B::Context);
        assert!(app.areas.iter().any(|(b, _)| *b == B::Context));
    }

    /// Odd files open and draw wide and narrow, with keys pressed, and nothing panics.
    #[test]
    fn odd_files_draw() {
        let dir =
            std::env::temp_dir().join(format!("{}-odd-{}", dtective::NAME, std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let files = [
            "",
            "/* only a comment */\n",
            "&nosuch { p = <1>; };\n",
            "/ { a { b = <&{/nowhere} (1 + ) 'x>; c = [0]; d = /bits/ 7 <1>; }; \n",
            "/ { a@1 { reg = <0xffffffff 0xffffffff 0xffffffff>; ranges = <1>; x-map = <1 &a 2>; };",
            "/ { é: n { s = \"\\\"\"; }; };\n",
        ];
        for (i, text) in files.iter().enumerate() {
            let file = dir.join(format!("{i}.dts"));
            fs::write(&file, text).unwrap();
            let mut app = App::open(&file, None, Config::default()).unwrap();
            for w in [160, 100] {
                draw(&mut app, w, 30);
                for k in [K::Down, K::Enter, K::Tab, K::Down, K::Enter, K::End, K::Esc] {
                    key(&mut app, k, M::NONE);
                    draw(&mut app, w, 30);
                }
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Broken lines go on under the value of `name  value`, under the start of a sentence, two
    /// columns in otherwise; spaces that only pad never wrap.
    #[test]
    fn wrap_hangs_under_the_value() {
        let text = |l: Vec<Line>| l.iter().map(|l| l.to_string()).collect::<Vec<_>>();
        let line = Line::from("string  a string much longer than the block is wide");
        assert_eq!(
            text(wrap(line, 30, None)),
            [
                "string  a string much longer",
                "        than the block is wide"
            ]
        );
        let line = Line::from("Nothing uses this node at all, not even once.");
        assert_eq!(
            text(wrap(line, 30, None)),
            ["Nothing uses this node at all,", "not even once."]
        );
        let line = Line::from("  select A if B || C || D || E");
        assert_eq!(
            text(wrap(line, 20, None)),
            ["  select A if B || C", "    || D || E"]
        );
        let line = Line::from("= NAME=y  .config:9  ");
        assert_eq!(text(wrap(line, 19, None)), ["= NAME=y  .config:9"]);
        let line = Line::from("  edit  /a/very/long/path/to/a/file.overlay:4");
        assert_eq!(
            text(wrap(line, 24, None)),
            [
                "  edit",
                "    /a/very/long/path/",
                "    to/a/file.overlay:4"
            ]
        );
        // A column too far right for the words to fit: two columns in.
        let line = Line::from("stop-bits   string         one of 0_5, 1, 1_5, 2");
        assert_eq!(
            text(wrap(line, 30, Some(27))),
            ["stop-bits   string         one", "  of 0_5, 1, 1_5, 2"]
        );
        // A link that fits on a line of its own moves there whole.
        let link = Span::raw("/soc/spi@40013000/sdhc@0/mmc").underlined();
        let line = Line::from(vec![Span::raw("  phandle=<"), link.clone(), Span::raw(">")]);
        let lines = wrap(line, 34, None);
        assert!(lines.iter().any(|l| l.spans.contains(&link)), "{lines:?}");
    }

    /// The jump list shows the nodes whose label or name match before those whose path does.
    #[test]
    fn jump_list_puts_name_matches_first() {
        let items = [
            "iomuxc: iomuxc@1  /soc/iomuxc@1",
            "PIN_A  /soc/iomuxc@1/PIN_A",
            "lpuart1: uart@2  /soc/uart@2",
            "lpuart1_tx: PIN_B  /soc/iomuxc@1/PIN_B",
        ]
        .map(String::from);
        let found = |q| {
            filtered(&items, q)
                .into_iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
        };
        assert_eq!(found("lpuart1"), [&items[2], &items[3]]);
        assert_eq!(found("iomuxc"), [&items[0], &items[1], &items[3]]);
    }

    /// A node nothing refers to says so in a sentence, without the legend.
    #[test]
    fn context_of_a_node_nothing_uses() {
        let mut app = uart4();
        let cpus = app.p.merged.find_path("/cpus").unwrap().row;
        app.reveal(app.p.merged.path_at(cpus));
        let c: Vec<String> = app
            .lines_opens(B::Context, 60)
            .0
            .iter()
            .map(|l| l.to_string())
            .collect();
        assert_eq!(c.len(), 2, "{c:#?}");
        assert!(
            c[0].starts_with("No other node refers to this one."),
            "{c:#?}"
        );
    }

    /// Context of `key` (a label or a path) on the scanned build in `dir`, one string per line.
    fn context_of(dir: &str, keys: &[&str]) -> Option<Vec<String>> {
        let mut app = super::gallery::scanned(dir)?;
        let mut out = Vec::new();
        for key in keys {
            let n = match key.starts_with('/') {
                true => app.p.merged.find_path(key),
                false => app.p.merged.find_label(key),
            };
            app.reveal(app.p.merged.path_at(n.unwrap().row));
            let lines: Vec<String> = (app.lines_opens(B::Context, 200).0.iter())
                .map(|l| l.to_string())
                .collect();
            out.push(lines.join("\n"));
            eprintln!("── {key}\n{}", out.last().unwrap());
        }
        Some(out)
    }

    /// The build tooling in Context on the TSC build: CMake calls run and not run, the linker
    /// region and the flash runner of the chosen memory, the test filter.
    #[test]
    fn tooling_on_the_tsc_build() {
        let Some(dir) = workspace().map(|w| w.join(dtective::build_dir("tsc"))) else {
            return;
        };
        let keys = ["sram0", "flash0", "tsc", "slot0_partition"];
        let Some(c) = context_of(dir.to_str().unwrap(), &keys) else {
            eprintln!("skipped: no build at {}", dir.display());
            return;
        };
        has(
            &c[0],
            &[
                "used in CMake\n  zephyr/cmake/linker_script/arm\n",
                "    = linker.cmake:70 · dt_chosen(… \"zephyr,sram\") · RAM_ADDR, RAM_SIZE\n",
                "    ○ CMakeLists.txt:1910 · dt_chosen(… \"zephyr,sram\") · ram_addr · not run: \
                 if(CONFIG_BUILD_OUTPUT_UF2), BUILD_OUTPUT_UF2 is not set · .config:",
                "used in the linker script\n  = zephyr/linker.cmd:6 · RAM (wx) : ORIGIN = 0x20000000, \
                 LENGTH = 32 KiB\n  = zephyr/linker.cmd:7 · SRAM1 (rw) : ORIGIN = 0x20000000",
                "○ not run",
            ],
        );
        has(
            &c[1],
            &[
                "  = zephyr/linker.cmd:5 · FLASH (rx) : ORIGIN = 0x8000000, LENGTH = 256 KiB",
                "used by the flash runner\n  = zephyr/runners.yaml:32 · west flash -r pyocd or -r jlink \
                 writes at 0x8000000",
            ],
        );
        has(
            &c[2],
            &[
                "used in tests and samples\n  = tsc_keys/tests.yaml:8 · drivers.input.stm32_tsc · \
               dt_compat_enabled(\"st,stm32-tsc\")",
            ],
        );
        // The FLASH region and the runner's address are flash0's: the partition is not mapped.
        assert!(!c[3].contains("linker script") && !c[3].contains("flash runner"));
    }

    /// The workspace's `sysbuild` test build (hello_world with MCUboot on stm32u083c_dk): its top
    /// directory opens the default image, and a partition shows in which other image it is chosen.
    #[test]
    fn tooling_on_a_sysbuild_build() {
        let Some(dir) = workspace().map(|w| w.join(dtective::build_dir("sysbuild"))) else {
            return;
        };
        let Some(c) = context_of(
            dir.to_str().unwrap(),
            &["slot0_partition", "boot_partition"],
        ) else {
            eprintln!("skipped: no build at {}", dir.display());
            return;
        };
        has(
            &c[0],
            &[
                "  = zephyr/linker.cmd:5 · FLASH (rx) : ORIGIN = 0x800c000, LENGTH = 0x186b0",
                "west flash -r pyocd or -r jlink writes at 0x800c000",
                "used by other images\n  = mcuboot · okay\n",
            ],
        );
        has(
            &c[1],
            &["used by other images\n  = mcuboot · okay · chosen zephyr,code-partition"],
        );
    }

    /// The Kconfig block on the real MP135 build: uart4's symbols and values, uart7's reason.
    #[test]
    fn kconfig_block_on_the_mp135_build() {
        let build = &in_workspace("zephyr/build");
        let build = Path::new(build);
        if !build.join("zephyr/.config").exists() {
            return eprintln!("skipped: no build at {}", build.display());
        }
        let mut app = App::open(
            build,
            None,
            Config {
                editor: Some("vi +{line} {file}".into()),
                ..Config::default()
            },
        )
        .unwrap();
        let h = app.kloading.take().unwrap();
        app.p.kconfig = Some(h.join().unwrap().map_err(|e| e.to_string()));
        let mut block = |label: &str| {
            let row = app.p.merged.find_label(label).unwrap().row;
            app.reveal(app.p.merged.path_at(row));
            let buf = draw(&mut app, 200, 50);
            text(&buf, area(&app, B::Kconfig))
        };
        let k = block("uart4");
        for s in [
            "● UART_STM32 y · STM32 MCU serial driver",
            "  zephyr/drivers/serial/Kconfig.stm32:6 · .config:",
            "from DT_HAS_ST_STM32_UART_ENABLED y · .config:",
        ] {
            assert!(k.contains(s), "{s}\n{k}");
        }
        // Selects, defaults and conditions that hold are in the full entry only.
        assert!(!k.contains("default y") && !k.contains("no device"), "{k}");
        let k = block("uart7");
        assert!(
            k.contains("○ built, but uart7 is disabled: no device · used by uart4"),
            "{k}"
        );
        // The driver is off because VIDEO_DRIVERS is, and the line that turns it on.
        let k = block("mipid02");
        for s in [
            "✗ VIDEO_ST_MIPID02 not built",
            "  └ inside menuconfig VIDEO_DRIVERS not set · .config:",
            "      zephyr/drivers/video/Kconfig:4 · nothing selects it",
            "  fix CONFIG_VIDEO_DRIVERS=y in prj.conf",
            "▲ GPIO off: selected by VIDEO_ST_MIPID02 once built, since an",
            "  zephyr/drivers/video/Kconfig.st_mipid02:4",
        ] {
            assert!(k.contains(s), "{s}\n{k}");
        }
        // Enter on the symbol opens its Kconfig line, `?` shows the full entry.
        app.focus = B::Kconfig;
        press(&mut app, K::Enter);
        let (_, file, line) = app.launch.clone().expect("an editor to launch");
        assert!(file.ends_with("drivers/video/Kconfig.st_mipid02") && line == 4);
        press(&mut app, K::Char('?'));
        let buf = draw(&mut app, 200, 50);
        let t = text(&buf, buf.area);
        assert!(t.contains("depends on DT_HAS_ST_MIPID02_ENABLED"), "{t}");
    }

    #[test]
    fn origin_forms() {
        let src = fs::read_to_string(FIXTURE).unwrap();
        let out = |form| src.lines().map(move |l| origins(l, form));
        for form in [OriginComments::Short, OriginComments::Hidden] {
            assert!(!out(form).any(|l| l.contains("zephyr/dts/arm/st/mp13/")));
        }
        let short = out(OriginComments::Short);
        assert!(
            short
                .into_iter()
                .any(|l| l.contains("/* in stm32mp13.dtsi:254 */"))
        );
    }

    /// Typing, cutting, pasting, undo and Enter change nothing; `/` finds in the node's text.
    #[test]
    fn text_is_view_only() {
        let mut app = uart4();
        let before = app.txt.text();
        for c in ['x', 'u', '9'] {
            key(&mut app, K::Char(c), M::NONE);
        }
        for c in ['x', 'v', 'z', 'y'] {
            key(&mut app, K::Char(c), M::CONTROL);
        }
        key(&mut app, K::Backspace, M::NONE);
        key(&mut app, K::Delete, M::NONE);
        assert_eq!(app.txt.text(), before);
        assert!(matches!(app.popup, Popup::None));

        let mut app = uart4();
        key(&mut app, K::Char('/'), M::NONE);
        "resets"
            .chars()
            .for_each(|c| key(&mut app, K::Char(c), M::NONE));
        let line = app.txt.text().lines().nth(app.txt.row()).map(String::from);
        assert!(line.unwrap().contains("resets = "));
        assert_eq!(app.selected().unwrap().labels, ["uart4"]);
        key(&mut app, K::Esc, M::NONE);
        assert!(app.txt.search.is_none());

        // Enter on a property line without a link stays on it and says what e does.
        let mut app = uart4();
        let row = app.txt.row();
        key(&mut app, K::Enter, M::NONE);
        assert_eq!((app.txt.row(), app.focus), (row, B::Sources));
        assert!(app.status.contains("e opens your editor"), "{}", app.status);
    }

    /// The property under the cursor is bold on the highlight colour in every block that holds
    /// it; the merged node of a build is on the generated colour across the whole width.
    #[test]
    fn cursor_property_is_bold_and_merged_node_tinted() {
        let cells = |app: &mut App, s: &str| {
            let buf = draw(app, 160, 90);
            let t = area(app, B::Sources);
            let shown = text(&buf, t);
            let rows = shown.lines().enumerate().filter(|(_, l)| l.contains(s));
            let rows: Vec<u16> = rows.map(|(y, _)| t.y + y as u16).collect();
            assert!(!rows.is_empty(), "{s} not shown");
            rows.into_iter()
                .map(|y| buf[(t.right() - 2, y)].clone())
                .collect::<Vec<_>>()
        };
        let mut app = uart4();
        let bg = Color::Blue;
        app.cfg.colors.highlight = bg;
        app.goto_row(
            app.p
                .merged
                .find_label("uart4")
                .unwrap()
                .prop("current-speed")
                .unwrap()
                .row,
        );
        let speed = cells(&mut app, "current-speed = < 0x1c200 >");
        assert!(
            speed
                .iter()
                .all(|c| c.bg == bg && c.modifier.contains(Modifier::BOLD))
        );
        let status = cells(&mut app, "status = \"okay\"");
        assert!(
            status
                .iter()
                .all(|c| c.bg != bg && !c.modifier.contains(Modifier::BOLD))
        );
        // Only the selected node is shown, the root's children as one line each.
        app.goto_row(app.p.merged.nodes[0].prop("model").unwrap().row);
        assert!(!cells(&mut app, "soc { … };").is_empty());
        assert!(
            cells(&mut app, "model = ")[0]
                .modifier
                .contains(Modifier::BOLD)
        );

        let Some(mut app) = tsc() else { return };
        // The default keeps the terminal's background; a set colour tints the merged node.
        assert_eq!(app.cfg.colors.generated, ratatui::style::Color::Reset);
        let generated = ratatui::style::Color::Rgb(0x1e, 0x2d, 0x25);
        app.cfg.colors.generated = generated;
        let tsc = app.p.merged.find_label("tsc").unwrap();
        app.goto_row(tsc.prop("st,max-count-value").unwrap().row);
        app.txt.top = 0;
        let rows = cells(&mut app, "st,max-count-value");
        // One for each block: the board, the test's overlay and the merged node.
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|c| c.modifier.contains(Modifier::BOLD)));
        assert_eq!(rows[2].bg, generated);
        assert_ne!(rows[0].bg, generated);
    }

    /// With a build, the merged node opens under its API names and the cursor's property shows
    /// its API macros under it; the cursor steps over both, and a node named there is a link.
    #[test]
    fn api_macros_in_the_text() {
        let Some(dir) = workspace().map(|w| w.join(dtective::build_dir("tsc"))) else {
            return;
        };
        let Some(mut app) = super::gallery::scanned(dir.to_str().unwrap()) else {
            return eprintln!("skipped: no build at {}", dir.display());
        };
        let n = app.p.merged.find_label("usart2").unwrap();
        let row = |p: &str| n.prop(p).unwrap().row;
        let (reg, clocks, resets) = (row("reg"), row("clocks"), row("resets"));
        app.focus = B::Sources;
        app.goto_row(clocks);
        app.txt.top = 0;
        let shown = |app: &mut App, w| text(&draw(app, w, 90), area(app, B::Sources));
        let t = shown(&mut app, 200);
        let lines: Vec<&str> = t.lines().map(|l| l.trim_matches(['│', ' '])).collect();
        let at = |s: &str| lines.iter().position(|l| l.contains(s)).expect(&t);
        let (c, cmake) = (
            at("C      node = DT_NODELABEL(usart2)"),
            at("CMake  dt_nodelabel(node NODELABEL usart2) → /soc/serial@40004400"),
        );
        assert!(c < cmake && cmake < at("221 usart2:"), "{t}");
        // Clocks, a phandle-array, has no CMake call.
        let clk = at("clocks = < &rcc 0x58 0x20000 >");
        assert_eq!(
            lines[clk + 1..clk + 5],
            [
                "C     DT_CLOCKS_CTLR(node) = DT_NODELABEL(rcc)",
                "DT_PHA_BY_IDX(node, clocks, 0, bus) = 0x58",
                "DT_PHA_BY_IDX(node, clocks, 0, bits) = 0x20000",
                "DT_NUM_CLOCKS(node) = 1",
            ]
        );
        assert!(lines[clk + 5].contains("resets = < &rctl 0x711 >"), "{t}");
        assert!(!t.contains("DT_N_"), "{t}");
        let rcc = link::Target::Node("/soc/rcc@40021000".into());
        assert!(app.links.iter().any(|(_, t)| *t == rcc));
        press(&mut app, K::Down);
        assert_eq!(app.txt.at[app.txt.row()].line, resets + 1);
        // Narrow, the names take at most their share of a quarter of the block and end in `…`.
        app.goto_row(app.p.merged.find_label("usart2").unwrap().row);
        app.txt.top = 0;
        let t = shown(&mut app, 60);
        let head: Vec<&str> = t.lines().filter(|l| l.contains("DT_")).collect();
        assert!(
            head.len() >= 2
                && (head.last().unwrap())
                    .trim_end_matches(['│', ' '])
                    .ends_with('…'),
            "{t}"
        );
        // Down from reg onto clocks in a short block scrolls the clocks rows into view.
        app.goto_row(reg);
        draw(&mut app, 80, 40);
        press(&mut app, K::Down);
        let t = text(&draw(&mut app, 80, 40), area(&app, B::Sources));
        assert!(t.contains("DT_NUM_CLOCKS(node) = 1"), "{t}");
    }

    /// On a long gpio-map the macros show as a table under the property's first line; `y` on the
    /// line of entry 12 copies that entry's parent first, then its first parent specifier cell.
    #[test]
    fn a_long_map_shows_as_a_table() {
        let Some(dir) = workspace().map(|w| w.join(dtective::build_dir("big/mimxrt1170_evk-all")))
        else {
            return;
        };
        let Some(mut app) = super::gallery::scanned(dir.to_str().unwrap()) else {
            return eprintln!("skipped: no build at {}", dir.display());
        };
        let row = app
            .p
            .merged
            .find_label("arduino_header")
            .unwrap()
            .prop("gpio-map")
            .unwrap()
            .row;
        app.focus = B::Sources;
        app.goto_row(row);
        let t = text(&draw(&mut app, 200, 60), area(&app, B::Sources));
        let lines: Vec<&str> = t.lines().map(|l| l.trim_matches(['│', ' '])).collect();
        let at = |s: &str| lines.iter().position(|l| l.contains(s)).expect(&t);
        let first = at("gpio-map = < 0x0 0x0 &gpio9 0x9 0x0 >");
        assert_eq!(lines[first + 1], "C     DT_MAP_LEN(node, gpio_map) = 22");
        assert!(
            lines[first + 3].starts_with("i  CHILD_SPECIFIER  PARENT  PARENT_SPECIFIER  source")
        );
        assert_eq!(
            lines[first + 4],
            "0  0 0              gpio9   9 0               A0"
        );
        assert_eq!(lines[first + 12], "… 14 more");
        draw(&mut app, 120, 30);
        for _ in 0..12 {
            press(&mut app, K::Down);
        }
        let entry = app.entry_copies().unwrap();
        assert_eq!(
            entry[..2],
            [
                "DT_MAP_ENTRY_PARENT_BY_IDX(DT_NODELABEL(arduino_header), gpio_map, 12)",
                "DT_MAP_ENTRY_PARENT_SPECIFIER_BY_IDX(DT_NODELABEL(arduino_header), gpio_map, 12, 0)",
            ]
        );
        // The cursor's line stays in view.
        let t = text(&draw(&mut app, 120, 30), area(&app, B::Sources));
        assert!(t.contains("< 0xc 0x0 &gpio8 0x1f"), "{t}");
    }

    /// Picking nodes in the tree is history too: a click is a step, a run of arrow keys one step.
    #[test]
    fn tree_picks_go_back() {
        let mut app = uart4();
        app.focus = B::Nodes;
        let go = |app: &mut App, code: K, m: M| {
            draw(app, 160, 45);
            key(app, code, m);
            app.selected().unwrap().path.clone()
        };
        let start = app.selected().unwrap().path.clone();
        go(&mut app, K::Down, M::NONE);
        go(&mut app, K::Down, M::NONE);
        let after_run = go(&mut app, K::Down, M::NONE);
        assert_ne!(start, after_run);
        go(&mut app, K::Tab, M::NONE);
        go(&mut app, K::BackTab, M::SHIFT);
        let last = go(&mut app, K::Down, M::NONE);
        assert_eq!(
            go(&mut app, K::Backspace, M::NONE),
            after_run,
            "{}",
            app.status
        );
        assert_eq!(go(&mut app, K::Backspace, M::NONE), start, "{}", app.status);
        go(&mut app, K::Right, M::ALT);
        assert_eq!(go(&mut app, K::Right, M::ALT), last, "{}", app.status);
    }

    /// q, Ctrl-Q and Ctrl-C quit; Esc quits from Nodes once a filter is cleared; a find typing q
    /// does not.
    #[test]
    fn ways_to_quit() {
        for (code, m) in [
            (K::Char('q'), M::NONE),
            (K::Char('q'), M::CONTROL),
            (K::Char('c'), M::CONTROL),
        ] {
            let mut app = uart4();
            key(&mut app, code, m);
            assert!(app.quit, "{code:?} {m:?}");
        }
        let mut app = uart4();
        app.focus = B::Sources;
        press(&mut app, K::Esc);
        assert!(!app.quit && app.focus == B::Nodes);
        press(&mut app, K::Char('/'));
        press(&mut app, K::Char('q'));
        press(&mut app, K::Esc);
        assert!(!app.quit, "the first Esc clears the filter");
        press(&mut app, K::Esc);
        assert!(app.quit);
    }

    /// Another node starts the info blocks at their top.
    #[test]
    fn another_node_scrolls_to_the_top() {
        let mut app = uart4();
        app.focus = B::Nodes;
        app.scroll = [3; 6];
        press(&mut app, K::Down);
        assert_eq!(app.scroll, [0; 6]);
    }

    /// Down held in an info block stops with the last line still in view, one empty row below it.
    #[test]
    fn scrolling_stops_after_the_last_line() {
        let Some(dir) = workspace().map(|w| w.join("zephyr/build")) else {
            return;
        };
        let Some(mut app) = gallery::scanned(&dir.to_string_lossy()) else {
            return;
        };
        let row = app.p.merged.find_label("uart4").unwrap().row;
        app.reveal(app.p.merged.path_at(row));
        for b in [B::Kconfig, B::Context] {
            app.focus = b;
            for _ in 0..300 {
                press(&mut app, K::Down);
                draw(&mut app, 160, 24);
            }
            let buf = draw(&mut app, 160, 24);
            let shown = text(&buf, area(&app, b));
            let empty = |l: &&&str| !l.chars().any(char::is_alphanumeric);
            let rows: Vec<&str> = shown.lines().skip(1).collect();
            let rows = &rows[..rows.len() - 1];
            let trailing = rows.iter().rev().take_while(empty).count();
            let s = app.scroll[b as usize];
            assert!(
                s == 0 || trailing <= 1,
                "{b:?} scrolled past its end:\n{shown}"
            );
        }
        assert!(
            app.scroll[B::Context as usize] > 0,
            "Context had nothing to scroll"
        );
    }

    /// Wheel and keys arriving between two frames stop at the end the last frame drew.
    #[test]
    fn scrolling_between_frames_stops_at_the_end() {
        let mut app = uart4();
        app.focus = B::Context;
        app.scroll[B::Context as usize] = u16::MAX;
        draw(&mut app, 100, 12);
        let end = app.scroll[B::Context as usize];
        assert!(end >= 6, "Context had too little to scroll");
        let r = area(&app, B::Context);
        let wheel = |app: &mut App, kind| {
            let (column, row, modifiers) = (r.x + 1, r.y + 1, M::NONE);
            let m = MouseEvent {
                kind,
                column,
                row,
                modifiers,
            };
            app.handle(Event::Mouse(m));
        };
        (0..2).for_each(|_| wheel(&mut app, Mk::ScrollDown));
        (0..2).for_each(|_| wheel(&mut app, Mk::ScrollUp));
        assert_eq!(app.scroll[B::Context as usize], end - 6);
        (0..3).for_each(|_| press(&mut app, K::PageDown));
        assert_eq!(app.scroll[B::Context as usize], end);
    }

    /// A built node: each file's block under a rule in build order, the merged node last. Enter
    /// on a rule and `e` on a source line open that file there; Enter on a child goes to it.
    /// Files shows what each file changes and opens the binding's includes.
    #[test]
    fn text_and_files_of_a_built_node() {
        let Some(mut app) = tsc() else { return };
        app.goto_row(app.p.merged.find_label("tsc").unwrap().row);
        (app.focus, app.cfg.editor) = (B::Sources, Some("ed {line} {file}".into()));
        let name = |a: &viewer::At| a.file.file_name().unwrap().to_string_lossy().to_string();
        let rules: Vec<String> = app.txt.at.iter().filter(|a| a.rule).map(name).collect();
        let files = [
            "stm32u0.dtsi",
            "stm32u083c_dk.dts",
            "stm32u083c_dk.overlay",
            "zephyr.dts",
        ];
        assert_eq!(rules, files);
        let opened = |app: &mut App, row: usize, k: K| {
            app.txt.jump(row);
            press(app, k);
            let a = &app.txt.at[row];
            assert_eq!(
                app.launch.take().map(|l| (l.1, l.2)),
                Some((a.file.clone(), a.line))
            );
        };
        opened(&mut app, 0, K::Enter);
        opened(&mut app, 2, K::Char('e'));
        let g1 = app.txt.at.iter().position(|a| a.child.is_some()).unwrap();
        app.txt.jump(g1);
        press(&mut app, K::Enter);
        assert!(app.selected().unwrap().path.ends_with("/tsc@40024000/g1"));
        press(&mut app, K::Backspace);

        let files = text(&draw(&mut app, 200, 60), area(&app, B::Files));
        has(
            &files,
            &[
                "st,stm32-tsc.yaml  include: base.yaml · pm.yaml",
                "required: reg · clocks",
                "~ status \"disabled\" → \"okay\"",
                "overlay:15  + st,synced-acquisition · st,syncpol-rising",
            ],
        );
        // The overlay writes pinctrl-names as the board did: left out.
        let overlay = files.lines().skip_while(|l| !l.contains("overlay:15"));
        assert!(!overlay.into_iter().any(|l| l.contains("pinctrl-names")));
        app.focus = B::Files;
        press(&mut app, K::Down);
        press(&mut app, K::Enter);
        let yaml = app
            .launch
            .take()
            .map(|l| l.1.file_name().unwrap().to_owned());
        assert_eq!(yaml.unwrap(), "base.yaml");
    }

    /// Syntax colours stop at the Sources block's edge on lines longer than the block.
    #[test]
    fn colours_stay_in_the_text_block() {
        let mut app = uart4();
        app.cfg.colors.comment = Color::LightRed;
        app.goto_selected();
        let buf = draw(&mut app, 160, 45);
        let t = area(&app, B::Sources);
        let outside = buf.area.positions().filter(|p| !t.contains(*p));
        assert!(!outside.into_iter().any(|p| buf[p].fg == Color::LightRed));
    }

    /// A node's label has its family's colour in Nodes and in the Sources text alike, and so
    /// has its name in the text.
    #[test]
    fn a_node_keeps_its_colour() {
        // The family comes from the binding's folder, so this needs Zephyr's bindings.
        if !workspace().is_some_and(|w| w.join("zephyr/dts/bindings").is_dir()) {
            return eprintln!("skipped: no Zephyr bindings in the workspace");
        }
        let mut app = uart4();
        app.goto_selected();
        let buf = draw(&mut app, 160, 45);
        let cases = [
            (B::Nodes, "uart4:"),
            (B::Sources, "uart4:"),
            (B::Sources, "serial@"),
        ];
        for (b, word) in cases {
            let r = area(&app, b);
            let s = text(&buf, r);
            let at = s.lines().enumerate().find(|l| l.1.contains(word));
            let (y, l) = at.unwrap_or_else(|| panic!("{b:?}\n{s}"));
            let x = l[..l.find(word).unwrap()].chars().count() as u16;
            let fg = buf[(r.x + x, r.y + y as u16)].fg;
            assert_eq!(fg, app.cfg.colors.communication, "{b:?}\n{s}");
        }
    }

    /// `e` asks for the editor at the origin comment's file and line (line 0 is the first line),
    /// at the cursor line in a file opened alone without a workspace.
    #[test]
    fn e_opens_the_editor_at_file_and_line() {
        let dir =
            std::env::temp_dir().join(format!("{}-origin-{}", dtective::NAME, std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.p.dts");
        fs::write(&file, "/* node '/' defined in a.p.dts:0 */\n/ { };\n").unwrap();
        let mut cfg = Config::default();
        cfg.zephyr.workspace = Some(dir.clone());
        cfg.editor = Some("zeditor {file}:{line} --new".into());
        let mut app = App::open(&file, None, cfg).unwrap();
        app.focus = B::Nodes;
        key(&mut app, K::Char('e'), M::NONE);
        let at = format!("{}:1", file.display());
        assert_eq!(
            app.launch,
            Some((vec!["zeditor".into(), at, "--new".into()], file, 1))
        );
        fs::remove_dir_all(&dir).unwrap();

        let mut app = uart4();
        app.cfg.editor = Some("ed {line} {file}".into());
        app.p.root = Some("/ws".into());
        key(&mut app, K::Char('e'), M::NONE);
        let board = "/ws/zephyr/boards/st/stm32mp135f_dk/stm32mp135f_dk.dts";
        assert_eq!(app.launch.take().unwrap().1, Path::new(board));
        app.p.root = None;
        key(&mut app, K::Char('e'), M::NONE);
        let (argv, file, line) = app.launch.unwrap();
        let fixture = dunce::canonicalize(FIXTURE).unwrap();
        assert_eq!((file.as_path(), line), (fixture.as_path(), 271));
        assert_eq!(argv, ["ed", "271", &fixture.display().to_string()]);

        let vim = editor_argv(None, Some("vim -u NONE".into()), Path::new("/a b.dts"), 7);
        assert_eq!(vim.unwrap(), ["vim", "-u", "NONE", "+7", "/a b.dts"]);
        let notepad = editor_argv(None, Some("notepad.exe".into()), Path::new("/a b.dts"), 7);
        assert_eq!(notepad.unwrap(), ["notepad.exe", "/a b.dts"]);
        assert_eq!(
            editor_argv(None, Some(" ".into()), Path::new("/a"), 1),
            None
        );
        assert_eq!(editor_argv(None, None, Path::new("/a"), 1), None);
        let argv = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert!(gui_editor(&argv("zeditor /a.dts:7")) && gui_editor(&argv("/usr/bin/code -g a:1")));
        assert!(!gui_editor(&argv("code --wait -g a:1")) && !gui_editor(&argv("vim +7 /a")));
        let code = editor_argv(None, Some("code --wait".into()), Path::new("/a.p.dts"), 7);
        assert_eq!(code.unwrap(), ["code", "--wait", "-g", "/a.p.dts:7"]);
        let zed = editor_argv(
            None,
            Some("/usr/bin/zeditor".into()),
            Path::new("/a.p.dts"),
            7,
        );
        assert_eq!(zed.unwrap(), ["/usr/bin/zeditor", "/a.p.dts:7"]);
        let quoted = r#""C:\My Tools\code.cmd" -n "" x"#;
        let code = editor_argv(None, Some(quoted.into()), Path::new("/a b.dts"), 7).unwrap();
        assert_eq!(code[..3], [r"C:\My Tools\code.cmd", "-n", ""]);
        let config = editor_argv(Some(r#""/My Ed/ed" {file}"#), None, Path::new("/a b"), 1);
        assert_eq!(config.unwrap(), ["/My Ed/ed", "/a b"]);
    }

    /// A save in the editor (the watched file changes on disk) reloads the text and the tree.
    #[test]
    fn a_changed_file_reloads() {
        let dir =
            std::env::temp_dir().join(format!("{}-reload-{}", dtective::NAME, std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let copy = dir.join("zephyr.dts");
        fs::copy(FIXTURE, &copy).unwrap();
        let mut app = App::open(&copy, None, Config::default()).unwrap();
        app.goto_row(app.p.merged.find_label("uart4").unwrap().row);
        app.check_watch();
        assert!(app.status.is_empty());
        // A node before uart4 is gone, so the tree path changes but uart4 stays selected.
        let text = fs::read_to_string(&copy).unwrap();
        let text = text.replace("< 0x1c200 >", "< 0x2a >");
        let (cut, end) = (
            text.find("\tchosen {").unwrap(),
            text.find("\taliases {").unwrap(),
        );
        fs::write(&copy, [&text[..cut], &text[end..]].concat()).unwrap();
        let later = SystemTime::now() + Duration::from_secs(60);
        let f = fs::File::options().write(true).open(&copy).unwrap();
        f.set_modified(later).unwrap();
        app.check_watch();
        assert!(
            app.status.contains("reloaded, 1 node changed"),
            "{}",
            app.status
        );
        let uart4 = app.p.merged.find_label("uart4").unwrap();
        assert_eq!(uart4.prop("current-speed").unwrap().raw, "< 0x2a >");
        assert_eq!(app.selected().unwrap().path, uart4.path);
        assert!(app.changed.0.contains(&uart4.path) && !app.changed.0.contains("/soc"));
        // The tree draws a dot after the changed node's name, which keeps its colour.
        let all = self::text(&draw(&mut app, 160, 45), Rect::new(0, 0, 160, 45));
        assert!(all.contains("uart4: serial@40010000 •"), "{all}");
        assert!(app.fresh_dot("/soc").is_none());
        assert!(app.txt.text().contains("current-speed = < 0x2a >"));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A filter the selected node does not match selects the first match, in view, so the keys
    /// move from it; Esc brings back the open nodes from before and keeps the selected node.
    #[test]
    fn filter_selects_the_first_match_and_esc_restores_the_tree() {
        let mut app = uart4();
        app.focus = B::Nodes;
        app.tree.open(vec![0, 1]);
        let before = app.tree.opened().clone();
        press(&mut app, K::Char('/'));
        "uart7".chars().for_each(|c| press(&mut app, K::Char(c)));
        let uart7 = app.p.merged.find_label("uart7").unwrap().path.clone();
        assert_eq!(app.selected().unwrap().path, uart7);
        let buf = draw(&mut app, 160, 45);
        let nodes = text(&buf, area(&app, B::Nodes));
        has(&nodes, &["find: uart7", "uart7: serial@40018000"]);
        press(&mut app, K::Enter);
        press(&mut app, K::Up);
        assert_eq!(app.selected().unwrap().path, "/soc");
        press(&mut app, K::Down);
        assert_eq!(app.selected().unwrap().path, uart7);
        press(&mut app, K::Esc);
        assert!(app.filter.is_none());
        assert_eq!(app.selected().unwrap().path, uart7);
        let mut after = app.tree.opened().clone();
        after.retain(|p| !app.tree.selected().starts_with(p));
        let mut kept = before.clone();
        kept.retain(|p| !app.tree.selected().starts_with(p));
        assert_eq!(after, kept);
        // Esc with no filter leaves the tree as it is.
        let open = app.tree.opened().clone();
        press(&mut app, K::Esc);
        assert_eq!(app.tree.opened().clone(), open);
        // A selected node far down that matches: the short list shows from its top.
        let row = app.p.merged.find_label("uart4_tx_pd6").unwrap().row;
        app.reveal(app.p.merged.path_at(row));
        draw(&mut app, 160, 14);
        press(&mut app, K::Char('/'));
        "tx_pd6".chars().for_each(|c| press(&mut app, K::Char(c)));
        let buf = draw(&mut app, 160, 14);
        let nodes = text(&buf, area(&app, B::Nodes));
        let mut lines = nodes.lines().skip_while(|l| !l.contains("find:"));
        assert!(lines.nth(1).unwrap().contains("▾ /"), "{nodes}");
    }

    /// A build in a new temporary directory `dir`: the fixture as its `zephyr.dts`, with uart4's
    /// `current-speed` misspelt `current_speed` in the application's overlay, a `zephyr.dts.pre`
    /// of uart4's three files, and the workspace's Zephyr for bindings. The text cursor is on the
    /// misspelt line. `None` without a Zephyr tree.
    pub(super) fn overlaid(dir: &Path) -> Option<App> {
        let ws = workspace()?;
        let _ = fs::remove_dir_all(dir);
        let (build, boards) = (dir.join("build/zephyr"), dir.join("app/boards"));
        fs::create_dir_all(&build).unwrap();
        fs::create_dir_all(&boards).unwrap();
        let overlay = boards.join("stm32mp135f_dk.overlay");
        fs::write(&overlay, "&uart4 {\n\tcurrent_speed = <921600>;\n};\n").unwrap();
        let speed = "current-speed = < 0x1c200 >;";
        let typo = format!(
            "current_speed = < 0xe1000 >; /* in {}:2 */",
            overlay.display()
        );
        let line = |s: &str| {
            fs::read_to_string(FIXTURE)
                .unwrap()
                .lines()
                .find(|l| l.contains(s))
                .unwrap()
                .to_string()
        };
        let dts = fs::read_to_string(FIXTURE).unwrap();
        let at = line(speed);
        let dts = dts.replace(&at, &format!("{at}\n\t\t\t{typo}"));
        fs::write(build.join("zephyr.dts"), dts).unwrap();
        let z = ws.join("zephyr");
        let pre = format!(
            "# 1 {soc:?} 1\n/ {{ soc {{ uart4: serial@40010000 {{ compatible = \"st,stm32-uart\"; \
             status = \"disabled\"; }}; }}; }};\n# 1 {board:?} 1\n&uart4 {{ current-speed = <115200>; \
             status = \"okay\"; }};\n# 1 {:?} 1\n&uart4 {{\n\tcurrent_speed = <921600>;\n}};\n",
            overlay,
            soc = z.join("dts/arm/st/mp13/stm32mp13.dtsi"),
            board = z.join("boards/st/stm32mp135f_dk/stm32mp135f_dk.dts"),
        );
        fs::write(build.join("zephyr.dts.pre"), pre).unwrap();
        let cache = format!(
            "ZEPHYR_BASE:PATH={}\nAPPLICATION_SOURCE_DIR:PATH={}\nCACHED_BOARD:STRING=stm32mp135f_dk\n",
            z.display(),
            dir.join("app").display()
        );
        fs::write(dir.join("build/CMakeCache.txt"), cache).unwrap();
        let mut app = App::open(&dir.join("build"), None, Config::default()).unwrap();
        let row = app.p.merged.find_label("uart4")?.prop("current_speed")?.row;
        (app.focus, app.cfg.editor) = (B::Sources, Some("ed {line} {file}".into()));
        app.goto_row(row);
        Some(app)
    }

    /// A problem marks its line in the Text gutter and, with the cursor there, the status line
    /// says what it is and that `f` fixes it; Files shows it on the overlay's row. `f` writes the
    /// fix to the overlay: a misspelt property renamed, a disabled node enabled.
    #[test]
    fn problems_on_the_text_and_f_fixes_them() {
        let dir =
            std::env::temp_dir().join(format!("{}-fix-{}", dtective::NAME, std::process::id()));
        let Some(mut app) = overlaid(&dir) else {
            return eprintln!("skipped: no Zephyr tree");
        };
        let buf = draw(&mut app, 160, 45);
        let t = area(&app, B::Sources);
        let rows = text(&buf, t);
        let y = rows
            .lines()
            .position(|l| l.contains("current_speed"))
            .unwrap();
        assert_eq!(buf[(t.x + 1, t.y + y as u16)].symbol(), "✗");
        let status = text(&buf, Rect::new(0, 43, 160, 1));
        let what =
            "✗ current_speed not declared in st,stm32-uart.yaml: did you mean current-speed?";
        has(&status, &[what, "f fixes it in the overlay"]);
        // Read as one line, since a long temporary directory, as on macOS, wraps the overlay's row.
        let flat = |s: &str| {
            s.replace('│', " ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        let files = flat(&text(&buf, area(&app, B::Files)));
        let want = [
            "st,stm32-uart.yaml include: st,stm32-uart-base.yaml · uart-controller.yaml",
            "└─┬ zephyr/dts/arm/st/mp13/stm32mp13.dtsi:1 + compatible · status",
            "└─┬ zephyr/boards/st/stm32mp135f_dk/stm32mp135f_dk.dts:1 + current-speed ~ status",
            "stm32mp135f_dk.overlay:1 + current_speed <921600> ← in effect ✗",
            "current_speed not declared in st,stm32-uart.yaml: did you mean current-speed?",
        ];
        has(&files, &want);
        // Enter on the overlay's row, the last file, opens it at its line.
        let overlay = dir.join("app/boards/stm32mp135f_dk.overlay");
        app.focus = B::Files;
        (0..20).for_each(|_| press(&mut app, K::Down));
        press(&mut app, K::Enter);
        assert_eq!(
            app.launch.take().map(|l| (l.1, l.2)),
            Some((overlay.clone(), 1))
        );

        app.focus = B::Sources;
        press(&mut app, K::Char('f'));
        assert!(app.status.starts_with("fixed in "), "{}", app.status);
        let fixed = fs::read_to_string(&overlay).unwrap();
        assert_eq!(fixed, "&uart4 {\n\tcurrent-speed = <921600>;\n};\n");
        // Until the next build the problem stays, and its fix is in the overlay already.
        press(&mut app, K::Char('f'));
        assert!(
            app.status.ends_with("holds the fix already"),
            "{}",
            app.status
        );
        assert_eq!(fs::read_to_string(&overlay).unwrap(), fixed);
        // The chosen zephyr,crc names the disabled crc, and an unknown label, which has no fix: f
        // enables crc.
        let dts = dir.join("build/zephyr/zephyr.dts");
        let crc = fs::read_to_string(&dts).unwrap();
        fs::write(&dts, crc.replace("= &crc;", "= &crc, &nosuch;")).unwrap();
        app.reload();
        let row = app
            .p
            .merged
            .find_path("/chosen")
            .unwrap()
            .prop("zephyr,crc")
            .unwrap()
            .row;
        app.goto_row(row);
        press(&mut app, K::Char('f'));
        let fixed = fs::read_to_string(&overlay).unwrap();
        assert!(
            fixed.ends_with("\n&crc {\n\tstatus = \"okay\";\n};\n"),
            "{fixed}"
        );
        // A line without a problem has nothing to fix.
        app.txt.jump(0);
        press(&mut app, K::Char('f'));
        assert!(app.status.contains("no fix"), "{}", app.status);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A build writes its files over a while: the first change reloads at once, one right after
    /// it waits until a look finds the files still; the palette stays open with its query.
    #[test]
    fn changes_in_a_row_reload_once_still() {
        let name = format!("{}-settle-{}", dtective::NAME, std::process::id());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        let copy = dir.join("zephyr.dts");
        fs::copy(FIXTURE, &copy).unwrap();
        let mut app = App::open(&copy, None, Config::default()).unwrap();
        let text = fs::read_to_string(&copy).unwrap();
        let write = |speed: &str, secs| {
            fs::write(&copy, text.replace("< 0x1c200 >", speed)).unwrap();
            let f = fs::File::options().write(true).open(&copy).unwrap();
            f.set_modified(SystemTime::now() + Duration::from_secs(secs))
                .unwrap();
        };
        let speed = |app: &App| {
            let uart4 = app.p.merged.find_label("uart4").unwrap();
            uart4.prop("current-speed").unwrap().raw.clone()
        };
        assert!(!app.check_watch());
        key(&mut app, K::Char('p'), M::CONTROL);
        "rel".chars().for_each(|c| press(&mut app, K::Char(c)));
        write("< 0x2a >", 60);
        assert!(app.check_watch());
        assert_eq!(speed(&app), "< 0x2a >");
        assert!(matches!(&app.popup, Popup::Palette(q, _) if q == "rel"));
        write("< 0x2b >", 120);
        assert!(!app.check_watch());
        assert_eq!(speed(&app), "< 0x2a >");
        assert!(app.check_watch());
        assert_eq!(speed(&app), "< 0x2b >");
        assert!(!app.check_watch());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A reload that leaves the palette fewer rows keeps its pick on the last one.
    #[test]
    fn a_reload_keeps_the_palette_pick_in_its_rows() {
        let mut app = uart4();
        key(&mut app, K::Char('p'), M::CONTROL);
        "uart".chars().for_each(|c| press(&mut app, K::Char(c)));
        let n = app.palette_items("uart").len();
        app.popup = Popup::Palette("uart".into(), n + 5);
        app.reload();
        assert!(matches!(&app.popup, Popup::Palette(q, sel) if q == "uart" && *sel == n - 1));
    }

    /// Pasted text goes into the filter, the find, the palette and the jump list as if typed, and
    /// nowhere else.
    #[test]
    fn paste_types_only_where_text_is_typed() {
        let paste = |app: &mut App, s: &str| app.handle(Event::Paste(s.into()));
        let mut app = uart4();
        app.focus = B::Nodes;
        paste(&mut app, "qv+");
        assert!(!app.quit && app.nodes.view == NodeView::Tree && app.status.is_empty());
        press(&mut app, K::Char('/'));
        paste(&mut app, "uart7");
        let uart7 = app.p.merged.find_label("uart7").unwrap().path.clone();
        assert_eq!(app.selected().unwrap().path, uart7);
        press(&mut app, K::Esc);
        key(&mut app, K::Char('p'), M::CONTROL);
        paste(&mut app, "go to");
        assert!(matches!(&app.popup, Popup::Palette(q, _) if q == "go to"));
        press(&mut app, K::Enter);
        paste(&mut app, "uart7");
        assert!(matches!(&app.popup, Popup::List(_, _, q) if q == "uart7"));
        press(&mut app, K::Esc);
        app.focus = B::Sources;
        press(&mut app, K::Char('/'));
        paste(&mut app, "current-speed\n");
        assert_eq!(app.txt.search.as_deref(), Some("current-speed"));
    }

    /// Ctrl-Q quits over the palette; q there is typed.
    #[test]
    fn ctrl_q_quits_over_the_palette() {
        let mut app = uart4();
        key(&mut app, K::Char('p'), M::CONTROL);
        press(&mut app, K::Char('q'));
        assert!(!app.quit);
        key(&mut app, K::Char('q'), M::CONTROL);
        assert!(app.quit);
    }

    /// The Problems panel's footer takes its quit and close keys from the Quit, Problems and
    /// Close actions.
    #[test]
    fn problems_footer_keys_from_the_table() {
        let mut app = uart4();
        app.problems.open = true;
        let keys = app.keys();
        assert_eq!(keys.first(), Some(&("Ctrl-Q".into(), "quit".into())));
        assert_eq!(keys.last(), Some(&("p Esc".into(), "close".into())));
    }

    /// The Kconfig and Context reports are built once for a node, until the checks change.
    #[test]
    fn reports_are_kept_until_the_checks_change() {
        let app = uart4();
        let n = app.selected().unwrap();
        let (k, c) = (app.kconfig_report(n), app.context_report(n));
        assert!(Rc::ptr_eq(&k, &app.kconfig_report(n)));
        assert!(Rc::ptr_eq(&c, &app.context_report(n)));
        let soc = app.p.merged.find_path("/soc").unwrap();
        assert!(!Rc::ptr_eq(&c, &app.context_report(soc)));
        let mut app = app;
        app.refresh();
        let n = app.selected().unwrap();
        assert!(!Rc::ptr_eq(&k, &app.kconfig_report(n)));
    }

    /// A reload while the build scans run waits for them, then scans again; each scan lands
    /// through the model, which checks the devices again.
    #[test]
    fn a_reload_while_scanning_scans_again_after() {
        let Some(mut app) = tsc() else { return };
        let id = app.loading.as_ref().unwrap().thread().id();
        app.reload();
        assert!(app.rescan);
        assert_eq!(app.loading.as_ref().unwrap().thread().id(), id);
        let start = Instant::now();
        while (app.rescan || app.loading.is_some() || app.kloading.is_some())
            && start.elapsed() < Duration::from_secs(300)
        {
            app.landed();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!app.rescan);
        assert!(matches!(app.p.index, Some(Ok(_))) && matches!(app.p.kconfig, Some(Ok(_))));
    }
}
