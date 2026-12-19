//! The Nodes block in one of three views, named on its top line and picked with `v` or a click:
//! the node tree, the nodes by family and kind, or the board (memory map, buses, pins, roles).
//! Three filters apply to every view: `o` keeps the nodes with status okay, `d` the nodes that
//! become a device in the build, `!` the nodes with a problem.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use crate::tui::config::NodeView::{self, Board, Tree};
use crate::tui::config::{Colors, Filters};
use dtective::check::Severity;
use dtective::kind::Family;
use dtective::project::Project;
use dtective::report::{self, KindNode, PinRow, PinUser, Problems};
use dtective::source::Node;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{MouseButton, MouseEventKind as Mk};
use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::StatefulWidget;
use tui_tree_widget::{Tree as TreeWidget, TreeItem, TreeState};

use super::{App, dim, next, problems};

pub(super) const VIEWS: [(NodeView, &str); 3] =
    [(Tree, "Tree"), (NodeView::Kind, "Kind"), (Board, "Board")];

/// The filters: their key, and their word in the title and on the top line.
const FILTERS: [(char, &str); 3] = [('o', "okay"), ('d', "devices"), ('!', "problems")];

/// What a click on the top line does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Word {
    View(NodeView),
    Filter(char),
}

#[derive(Default)]
pub(super) struct State {
    pub(super) view: NodeView,
    pub(super) filters: Filters,
    /// The Kind and Board views' trees of rows.
    pub(super) kind: TreeState<usize>,
    pub(super) board: TreeState<usize>,
    /// The tree path the Kind or Board tree last showed selected.
    pub(super) synced: Vec<usize>,
    /// Where the last frame drew each view's name and each key.
    words: Vec<(Rect, Word)>,
    /// The rows the last frame gave the tree, and its left column and width.
    height: u16,
    left: u16,
    width: u16,
    /// The Kind or Board view's rows, kept until the project or its problems change.
    outline: RefCell<Option<Rc<Outline>>>,
    /// The worst severity of each node's problems, until the problems change.
    worst: OnceCell<HashMap<String, Severity>>,
    /// The find text and the nodes it finds, each with its reason, until either changes.
    found: RefCell<Option<(String, Rc<Found>)>>,
}

/// The nodes a find text finds, by path, each with why when not by name, label or compatible.
pub(super) type Found = HashMap<String, Option<String>>;

impl State {
    /// Forget what was built from the project and its problems, after either changed.
    pub(super) fn forget(&mut self) {
        (self.outline, self.worst, self.found) = Default::default();
    }
}

/// The rows of the Kind or Board view and the Board view's pin rows, with the view, filters
/// and width they were built for.
pub(super) struct Outline {
    key: (NodeView, Filters, u16),
    rows: Vec<Row>,
    pins: Vec<PinRow>,
}

/// A row of the Kind or Board view: its line, what it stands for, and the rows it folds.
#[derive(Clone)]
pub(super) struct Row {
    pub(super) line: Line<'static>,
    to: To,
    pub(super) kids: Vec<Row>,
}

#[derive(Clone, PartialEq)]
pub(super) enum To {
    None,
    Node(String),
    Pin(String),
    /// A line of the pin grid, its label this wide.
    Grid(usize),
}

fn row(line: Line<'static>, to: To) -> Row {
    let kids = Vec::new();
    Row { line, to, kids }
}

/// A node name of family `f` in the Tree and Kind views: its colour, bold when board-local.
fn family_style(c: &Colors, f: Option<Family>) -> Style {
    let s = Style::new().fg(c.family(f));
    match f {
        Some(Family::Local) => s.bold(),
        _ => s,
    }
}

/// A filter's switch in `f`.
fn flag(f: &mut Filters, c: char) -> &mut bool {
    match c {
        'o' => &mut f.okay,
        'd' => &mut f.devices,
        _ => &mut f.problems,
    }
}

/// The node as people name it: its first label, else its name.
fn who(n: &Node) -> &str {
    n.labels.first().unwrap_or(&n.name)
}

impl App {
    /// Whether filter `c` is on.
    fn on(&self, c: char) -> bool {
        *flag(&mut { self.nodes.filters }, c)
    }

    /// Whether the filters keep node `n` for itself, not only as the parent of one they keep.
    pub(super) fn picks(&self, n: &Node) -> bool {
        let f = self.nodes.filters;
        (n.okay() || !f.okay)
            && (!f.devices
                || self.p.index().is_some_and(|i| i.device(&n.path).is_some())
                || (self.p.live.as_ref())
                    .is_some_and(|l| l.snap.state(&n.path) != dtective::live::State::NoDevice))
            && (!f.problems || self.problem_mark(&n.path).is_some())
    }

    /// The nodes find text `q` finds; `None` while there is no text.
    pub(super) fn found(&self, q: &str) -> Option<Rc<Found>> {
        let mut f = self.nodes.found.borrow_mut();
        if q.is_empty() {
            return None;
        }
        if f.as_ref().is_none_or(|(k, _)| k != q) {
            let all = report::find(&self.p, q).into_iter();
            *f = Some((q.into(), Rc::new(all.map(|f| (f.node, f.reason)).collect())));
        }
        f.as_ref().map(|(_, m)| m.clone())
    }

    /// The tree items of `nodes`, at tree path `at`, that the filters pick and `found` holds,
    /// with their parents; `keep`, the selected node, shows even when the filters leave it out.
    /// The parents of found nodes go into `open`.
    pub(super) fn items(
        &self,
        nodes: &[Node],
        found: Option<&Found>,
        keep: &[usize],
        at: &mut Vec<usize>,
        open: &mut Vec<Vec<usize>>,
    ) -> Vec<TreeItem<'static, usize>> {
        let mut out = Vec::new();
        for (i, n) in nodes.iter().enumerate() {
            at.push(i);
            let children = self.items(&n.children, found, keep, at, open);
            if found.is_some() && !children.is_empty() {
                open.push(at.clone());
            }
            let picked = self.picks(n);
            let why = found.map(|f| f.get(&n.path));
            if why.is_none_or(|w| w.is_some()) && (picked || at == keep) || !children.is_empty() {
                let why = why.flatten().and_then(Option::as_deref);
                let line = self.node_line(n, picked, why);
                let item = TreeItem::new(i, line, children);
                out.push(item.expect("child identifiers are their unique indices"));
            }
            at.pop();
        }
        out
    }

    /// The node's label (else its name) in its family's colour, then the name, compatible and bus
    /// muted, the fact in the family's colour, and the problem and device state marks; dim when
    /// disabled or not picked. Why find found it, `why`, takes the place of the compatible, fact
    /// and bus.
    fn node_line(&self, n: &Node, picked: bool, why: Option<&str>) -> Line<'static> {
        let c = &self.cfg.colors;
        let k = self.p.kinds().get(&n.path);
        let tint = family_style(c, k.map(|k| k.family));
        let mut sp = Vec::new();
        match n.labels.first() {
            // A label that only repeats the name, as on pin nodes, once.
            Some(l) if l.eq_ignore_ascii_case(&n.name) => sp.push(Span::styled(l.clone(), tint)),
            Some(l) => sp.extend([
                Span::styled(l.clone(), tint),
                format!(": {}", n.name).fg(c.muted),
            ]),
            None => sp.push(Span::styled(n.name.clone(), tint)),
        }
        sp.extend(self.fresh_dot(&n.path));
        // A live tree's state takes the place of the problem mark.
        sp.extend(match self.p.live {
            Some(_) => self.live_mark(n),
            None => self.problem_mark(&n.path),
        });
        // Why find found the node, in place of what the row says about it otherwise.
        if let Some(w) = why {
            sp.push(format!("  {w}").into());
        } else {
            // Where a board-local binding lives, before the compatible that a narrow block cuts.
            sp.extend(k.and_then(|k| k.home).map(|h| format!("  {h}").fg(c.muted)));
            if let Some(compatible) = n.compatibles().next() {
                sp.push(format!("  {compatible}").fg(c.muted));
            }
            if let Some(k) = k {
                sp.extend(k.fact.iter().map(|f| Span::styled(format!(" {f}"), tint)));
                if let Some((p, a)) = &k.bus {
                    sp.push(format!(" on {} {a}", self.who_at(p)).fg(c.muted));
                }
            }
        }
        let line = Line::from(sp);
        match n.okay() && picked {
            true => line,
            false => line.patch_style(Modifier::DIM),
        }
    }

    /// The worst severity of the node's problems, as a mark after its name in the tree, from the
    /// severities indexed once per refresh.
    fn problem_mark(&self, path: &str) -> Option<Span<'static>> {
        let worst = self.nodes.worst.get_or_init(|| {
            let mut m = HashMap::new();
            for r in &self.problems.report.rows {
                let s = m.entry(r.node.clone()).or_insert(r.severity);
                *s = (*s).min(r.severity);
            }
            m
        });
        let m = problems::mark(&self.cfg.colors, *worst.get(path)?);
        Some(Span::styled(format!(" {}", m.content), m.style))
    }

    /// The name of the node at `path`.
    fn who_at(&self, path: &str) -> String {
        self.p.merged.find_path(path).map_or(path, who).to_string()
    }

    /// The nodes the filters pick.
    fn pick_count(&self) -> usize {
        self.p.merged.walk().filter(|n| self.picks(n)).count()
    }

    /// The filters that are on, then how many nodes they keep, else how many nodes there are.
    pub(super) fn nodes_title(&self) -> String {
        let on: Vec<_> = FILTERS.iter().filter(|(c, _)| self.on(*c)).collect();
        let count = match on.is_empty() {
            true => self.p.merged.walk().count(),
            false => self.pick_count(),
        };
        let words: String = on.iter().map(|(_, w)| format!("{w} · ")).collect();
        format!(" Nodes · {words}{count} ")
    }

    /// Why the block has no nodes to show, if it has none.
    fn nodes_note(&self) -> Option<String> {
        let f = self.nodes.filters;
        if f.devices {
            match &self.p.index {
                _ if self.p.live.is_some() => {}
                _ if self.p.build().is_none() => {
                    return Some("no build: devices come from a build directory".into());
                }
                None => return Some("scanning the build…".into()),
                Some(Err(e)) => return Some(e.clone()),
                Some(Ok(_)) => {}
            }
        }
        let none = match () {
            _ if f.devices => "no node becomes a device in this build",
            _ if f.problems => "no problems found",
            _ if f.okay => "no node is enabled",
            _ => "no nodes",
        };
        (self.pick_count() == 0).then(|| none.into())
    }

    /// Show view `v`. In the tree the selected node stays when the filters keep it, else its
    /// nearest shown parent is selected; the devices and problems filters open the parents of
    /// every node they keep.
    pub(super) fn set_view(&mut self, v: NodeView) {
        (self.nodes.view, self.nodes.synced) = (v, Vec::new());
        if v != Tree {
            self.node_tree().scroll_up(usize::MAX);
            return;
        }
        let q = self
            .filter
            .as_ref()
            .map(|(q, _)| q.clone())
            .unwrap_or_default();
        let found = self.found(&q);
        let items = self.items(
            &self.p.merged.nodes,
            found.as_deref(),
            &[],
            &mut Vec::new(),
            &mut Vec::new(),
        );
        let mut shown = Vec::new();
        paths(&items, &mut Vec::new(), &mut shown);
        if self.nodes.filters.devices || self.nodes.filters.problems {
            for (p, _) in shown.iter().filter(|(_, parent)| *parent) {
                self.tree.open(p.clone());
            }
        }
        let mut p = self.tree.selected().to_vec();
        while !p.is_empty() && !shown.iter().any(|(s, _)| *s == p) {
            p.pop();
        }
        if !p.is_empty() && p != self.tree.selected() {
            self.reveal(p);
            self.on_select();
        }
        // From the top, as far down as the selected node needs.
        self.tree.scroll_up(usize::MAX);
        self.tree.scroll_selected_into_view();
    }

    /// The tree state of the view.
    pub(super) fn node_tree(&mut self) -> &mut TreeState<usize> {
        match self.nodes.view {
            NodeView::Kind => &mut self.nodes.kind,
            Board => &mut self.nodes.board,
            _ => &mut self.tree,
        }
    }

    /// Filter `c` flipped, the selection kept as [`App::set_view`] keeps it.
    pub(super) fn toggle_filter(&mut self, c: char) {
        *flag(&mut self.nodes.filters, c) ^= true;
        self.set_view(self.nodes.view);
    }

    /// A view shown or a filter flipped, and kept for the next start.
    pub(super) fn change(&mut self, w: Word) {
        match w {
            Word::View(v) => self.set_view(v),
            Word::Filter(c) => self.toggle_filter(c),
        }
        let saved = (self.cfg).save_view(self.nodes.view, self.nodes.filters);
        match (saved, &self.cfg.path) {
            (Ok(()), Some(p)) => {
                self.status = format!("saved as default in {}", dtective::slashed(p))
            }
            (Ok(()), None) => {}
            (Err(e), _) => self.status = format!("not saved: {e:#}"),
        }
    }

    /// `v`: the next view.
    pub(super) fn next_view(&self) -> NodeView {
        next(&VIEWS.map(|(v, _)| v), self.nodes.view)
    }

    /// A click on a view's name or on a key on the bottom border does what the key does; in the
    /// tree a click selects, and on a row that folds others folds them.
    pub(super) fn nodes_mouse(&mut self, kind: Mk, pos: Position) {
        let click = kind == Mk::Down(MouseButton::Left);
        let word = self.nodes.words.iter().find(|(r, _)| r.contains(pos));
        if let (true, Some(&(_, w))) = (click, word) {
            return self.change(w);
        }
        let rows = self.nodes.view != Tree;
        let from = self.view();
        let height = usize::from(self.nodes.height);
        let t = self.node_tree();
        let before = t.selected().to_vec();
        match kind {
            Mk::ScrollDown => {
                // At most one empty row after the last: the widget would scroll the last row to the top.
                let at = t.get_offset();
                t.scroll_down(usize::MAX);
                let max = (t.get_offset() + 2).saturating_sub(height);
                t.scroll_up(usize::MAX);
                t.scroll_down((at + 3).min(max));
            }
            Mk::ScrollUp => drop(t.scroll_up(3)),
            _ if click && t.click_at(pos) => {
                let moved = t.selected() != before;
                if rows && moved && self.outline_to().is_some_and(|(_, folds)| folds) {
                    self.node_tree().toggle_selected();
                }
                self.pick_cell(pos.x.saturating_sub(self.nodes.left));
                self.outline_moved();
                self.on_select();
                self.left(from);
            }
            _ => {}
        }
    }

    /// The view names on top, then the find line while the filter is open, then the nodes or
    /// why there are none.
    pub(super) fn draw_nodes(&mut self, f: &mut Frame, area: Rect) {
        let c = self.cfg.colors;
        let bar = self.switcher(f, area);
        let mut rest = Rect {
            y: area.y + bar + 1,
            height: area.height.saturating_sub(bar + 1),
            ..area
        };
        let q = (self.filter.as_ref()).map_or(String::new(), |(q, _)| q.clone());
        if self.filter.is_some() {
            f.render_widget(
                Line::from(vec![" find: ".fg(c.accent), format!("{q}▏").into()]),
                rest,
            );
            rest = rest.inner(Margin::new(0, 1));
        }
        if let Some(note) = self.nodes_note() {
            return f.render_widget(dim(&c, format!(" {note}")), rest);
        }
        self.nodes.width = rest.width;
        let mut open = Vec::new();
        let items = match self.nodes.view {
            Tree => {
                let keep = self.tree.selected().to_vec();
                let found = self.found(&q);
                let found = found.as_deref();
                self.items(
                    &self.p.merged.nodes,
                    found,
                    &keep,
                    &mut Vec::new(),
                    &mut open,
                )
            }
            _ => {
                let outline = self.outline();
                let mut rows = outline.rows.clone();
                self.mark_rows(&mut rows);
                self.outline_start(&rows);
                // A node row as the tree finds it; a pin row by its name when `q` names a pin,
                // else when find found one of its users; a leaf row whose text holds `q`.
                let found = self.found(&q);
                let pin_q = report::bare(q.trim());
                let named = outline.pins.iter().any(|r| report::bare(&r.pin) == pin_q);
                let keep = |f: &Found, to: &To| match to {
                    To::Node(p) => f.contains_key(p),
                    To::Pin(pin) if named => report::bare(pin) == pin_q,
                    To::Pin(pin) => (outline.pins.iter())
                        .filter(|r| r.pin == *pin)
                        .any(|r| r.users.iter().any(|u| f.contains_key(&u.node))),
                    _ => false,
                };
                let lower = q.trim().to_lowercase();
                let text = |r: &Row| {
                    r.kids.is_empty() && r.line.to_string().to_lowercase().contains(&lower)
                };
                let keep = found
                    .as_deref()
                    .map(|f| move |r: &Row| keep(f, &r.to) || text(r));
                let keep = keep.as_ref().map(|k| k as &dyn Fn(&Row) -> bool);
                row_items(&rows, keep, &mut Vec::new(), &mut open)
            }
        };
        let t = self.node_tree();
        if !q.is_empty() {
            t.close_all();
        }
        for p in open {
            t.open(p);
        }
        if let Ok(tree) = TreeWidget::new(&items) {
            let tree = tree
                .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
                .node_open_symbol("▾ ")
                .node_closed_symbol("▸ ");
            // Drawn a column wider, so a row that runs past the edge ends in `…`.
            let wide = Rect {
                width: rest.width + 1,
                ..rest
            };
            let mut buf = Buffer::empty(wide);
            StatefulWidget::render(tree, wide, &mut buf, t);
            let out = f.buffer_mut();
            for y in rest.top()..rest.bottom() {
                for x in rest.left()..rest.right() {
                    out[(x, y)] = buf[(x, y)].clone();
                }
                if rest.width > 0 && buf[(rest.right(), y)].symbol() != " " {
                    out[(rest.right() - 1, y)].set_symbol("…");
                }
            }
            (self.nodes.height, self.nodes.left) = (rest.height, rest.x);
        }
    }

    /// The view names, the current one highlighted, on as many lines as `area`'s width needs,
    /// and the keys on the bottom border under `area`; returns how many lines the names take.
    fn switcher(&mut self, f: &mut Frame, area: Rect) -> u16 {
        let c = self.cfg.colors;
        self.nodes.words.clear();
        let (mut x, mut y) = (area.x, area.y);
        for (i, (v, name)) in VIEWS.into_iter().enumerate() {
            let w = name.len() as u16 + 2;
            if i > 0 && x + 1 + w > area.right() {
                (x, y) = (area.x, y + 1);
            } else if i > 0 {
                f.render_widget("·".fg(c.muted), Rect::new(x, y, 1, 1).clamp(area));
                x += 1;
            }
            let r = Rect::new(x, y, w, 1).clamp(area);
            let word = match v == self.nodes.view {
                true => format!(" {name} ").fg(c.accent).reversed().bold(),
                false => format!(" {name} ").fg(c.muted),
            };
            f.render_widget(word, r);
            self.nodes.words.push((r, Word::View(v)));
            x += w;
        }
        // The keys on the bottom border in the longest form that fits, a filter that is on bright.
        let b = Rect::new(area.x, area.bottom(), area.width, 1);
        let forms = [
            ["v view", "o okay", "d devices", "! problems"],
            ["v view", "o okay", "d dev", "!"],
            ["v", "o", "d", "!"],
        ];
        let len = |f: &[&str; 4]| f.iter().map(|t| t.len() + 3).sum::<usize>() - 1;
        let words = [Word::View(self.next_view())].into_iter();
        let words = words.chain(FILTERS.map(|(c, _)| Word::Filter(c)));
        if let Some(form) = forms.iter().find(|f| len(f) <= usize::from(b.width)) {
            let mut x = b.x;
            for (i, (text, w)) in form.iter().zip(words).enumerate() {
                let (gap, n) = if i > 0 { (" · ", 3) } else { (" ", 1) };
                f.render_widget(gap.fg(c.muted), Rect::new(x, b.y, n, 1));
                x += n;
                let r = Rect::new(x, b.y, text.len() as u16, 1);
                let on = matches!(w, Word::Filter(c) if self.on(c));
                let text = text.fg(if on { c.accent } else { c.muted });
                f.render_widget(if on { text.bold() } else { text }, r);
                self.nodes.words.push((r, w));
                x = r.right();
            }
            f.render_widget(" ", Rect::new(x, b.y, 1, 1));
        }
        y + 1 - area.y
    }

    /// The rows of the Kind or Board view, built again only when the view, the filters, the
    /// width or the project changed.
    fn outline(&self) -> Rc<Outline> {
        let key = (self.nodes.view, self.nodes.filters, self.nodes.width);
        if let Some(o) = &*self.nodes.outline.borrow()
            && o.key == key
        {
            return o.clone();
        }
        let (rows, pins) = match self.nodes.view {
            NodeView::Kind => (self.kind_rows(), Vec::new()),
            Board => {
                let board = report::board(&self.p, &|n| self.picks(n));
                let c = &self.cfg.colors;
                // The claims of nodes the filters keep, the okay filter looking at the parents too.
                let okay = self.nodes.filters.okay;
                let pins = report::pins(&self.p, &|c| (c.enabled || !okay) && self.picks(c.node));
                // A grid line takes 22 columns besides its label.
                let room = usize::from(self.nodes.width).saturating_sub(22).max(4);
                let rows = board_rows(c, &self.p, &self.problems.report, &board, &pins, room);
                (rows, pins)
            }
            _ => (Vec::new(), Vec::new()),
        };
        let o = Rc::new(Outline { key, rows, pins });
        *self.nodes.outline.borrow_mut() = Some(o.clone());
        o
    }

    /// The rows of the nodes the last reload changed, with the tree's dot after the name: the
    /// span in the node's family colour, whose padding the dot takes so the columns stay.
    fn mark_rows(&self, rows: &mut [Row]) {
        for r in rows {
            if let To::Node(p) = &r.to
                && let Some(dot) = self.fresh_dot(p)
            {
                let fg = self
                    .cfg
                    .colors
                    .family(self.p.kinds().get(p).map(|k| k.family));
                let sp = &mut r.line.spans;
                let ours = |s: &Span| s.style.fg == Some(fg);
                let i = sp.iter().position(ours).map_or(0, |i| {
                    i + sp[i..].iter().take_while(|s| ours(s)).count() - 1
                });
                let (name, style) = (sp[i].content.trim_end().to_string(), sp[i].style);
                let pad = " ".repeat((sp[i].content.len() - name.len()).saturating_sub(2));
                let parts = [Span::styled(name, style), dot, Span::styled(pad, style)];
                sp.splice(i..=i, parts);
            }
            self.mark_rows(&mut r.kids);
        }
    }

    /// The tree state of the Kind or Board view.
    pub(super) fn outline_state(&self) -> Option<&TreeState<usize>> {
        match self.nodes.view {
            NodeView::Kind => Some(&self.nodes.kind),
            Board => Some(&self.nodes.board),
            _ => None,
        }
    }

    /// What the selected row of the Kind or Board view stands for, and whether it folds rows.
    pub(super) fn outline_to(&self) -> Option<(To, bool)> {
        let t = self.outline_state()?;
        let o = self.outline();
        let r = row_at(&o.rows, t.selected())?;
        Some((r.to.clone(), !r.kids.is_empty()))
    }

    /// A click at column `x` of the tree on a pin grid line: the pin under it picked, its line
    /// opened.
    fn pick_cell(&mut self, x: u16) {
        let sel = self.node_tree().selected().to_vec();
        let o = self.outline();
        let Some(Row {
            to: To::Grid(w),
            kids,
            ..
        }) = row_at(&o.rows, &sel)
        else {
            return;
        };
        // The line starts after two columns per depth and the fold mark; a gap after 8 cells.
        let k = match usize::from(x).checked_sub(2 * sel.len() + w + 1) {
            Some(k) if k != 8 && k <= 16 => k - usize::from(k > 8),
            _ => return,
        };
        let hit = |r: &Row| matches!(&r.to, To::Pin(p) if split_pin(p).1 % 16 == k as u64);
        if let Some(i) = kids.iter().position(hit) {
            let t = self.node_tree();
            t.open(sel.clone());
            t.select([sel, vec![i]].concat());
        }
    }

    /// After the Kind or Board view moved: the node of the row selected in the tree, for a pin
    /// the one of its users that holds it while running first.
    pub(super) fn outline_moved(&mut self) {
        let node = match self.outline_to() {
            Some((To::Node(p), _)) => self.p.merged.find_path(&p).map(|n| n.row),
            Some((To::Pin(_), _)) => self.pin_row().and_then(|(o, i)| {
                let r = &o.pins[i];
                let first = (r.users.iter()).min_by_key(|c| (!(c.enabled && c.runtime), c.row));
                first.map(|c| c.row)
            }),
            _ => None,
        };
        if let Some(row) = node {
            let p = self.p.merged.path_at(row);
            self.reveal(p.clone());
            self.nodes.synced = p;
        }
    }

    /// Row `p` of the Kind or Board view selected, with the node it selected kept.
    pub(super) fn outline_select(&mut self, p: Vec<usize>) {
        self.node_tree().select(p);
        self.nodes.synced = self.tree.selected().to_vec();
    }

    /// The rows open at first: a section short enough to read at a glance, and the nodes in it;
    /// then the row of the node selected elsewhere selected.
    fn outline_start(&mut self, rows: &[Row]) {
        let t = self.node_tree();
        if t.opened().is_empty() && t.selected().is_empty() {
            for (i, r) in rows.iter().enumerate().filter(|(_, r)| r.kids.len() <= 12) {
                t.open(vec![i]);
                for (k, _) in
                    (r.kids.iter().enumerate()).filter(|(_, k)| matches!(k.to, To::Node(_)))
                {
                    t.open(vec![i, k]);
                }
            }
        }
        let sel = self.tree.selected().to_vec();
        let (mut at, mut list) = (None, rows);
        for &i in self.node_tree().selected() {
            at = list.get(i);
            list = at.map_or(&[], |r| &r.kids);
        }
        let node = self.selected().map(|n| n.path.as_str());
        let moved = matches!(at.map(|r| &r.to), Some(To::Node(p)) if node != Some(p.as_str()));
        if sel == self.nodes.synced && !moved {
            return;
        }
        self.nodes.synced = sel;
        let Some(to) = self.selected().map(|n| To::Node(n.path.clone())) else {
            return;
        };
        let mut at = Vec::new();
        if find_row(rows, &to, &mut at) {
            let t = self.node_tree();
            for i in 1..at.len() {
                t.open(at[..i].to_vec());
            }
            t.select(at);
        } else {
            self.node_tree().select(Vec::new());
        }
    }

    /// `+` and `-` in the Kind and Board views: every row that folds others open, or all closed
    /// but those above the selected node.
    pub(super) fn fold_outline(&mut self, open: bool) {
        fn folds(rows: &[Row], at: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
            for (i, r) in rows.iter().enumerate().filter(|(_, r)| !r.kids.is_empty()) {
                at.push(i);
                out.push(at.clone());
                folds(&r.kids, at, out);
                at.pop();
            }
        }
        let mut all = Vec::new();
        folds(&self.outline().rows, &mut Vec::new(), &mut all);
        let t = self.node_tree();
        t.close_all();
        for p in all.into_iter().filter(|_| open) {
            t.open(p);
        }
        self.nodes.synced.clear();
    }

    /// The pin row selected in the Board view, as the outline and its index in the pin rows.
    fn pin_row(&self) -> Option<(Rc<Outline>, usize)> {
        if self.nodes.view != Board {
            return None;
        }
        let Some((To::Pin(p), _)) = self.outline_to() else {
            return None;
        };
        let o = self.outline();
        let i = o.pins.iter().position(|r| r.pin == p)?;
        Some((o, i))
    }

    /// Whether the Board view has a pin row selected, whose users Context lists.
    pub(super) fn on_pin(&self) -> bool {
        self.pin_row().is_some()
    }

    /// The Context block on a pin row: the pin, then each user with its function, property and
    /// state, and where the property is set; a conflicting user marked ✗.
    pub(super) fn pin_context(&self) -> Vec<Line<'static>> {
        let Some((o, i)) = self.pin_row() else {
            return Vec::new();
        };
        let r = &o.pins[i];
        let (colors, mut out) = (&self.cfg.colors, vec![Line::from(r.pin.clone()).bold()]);
        for c in &r.users {
            let live = c.enabled && c.runtime;
            let mark = match r.conflict && live {
                true => "✗ ".fg(colors.error),
                false => "  ".into(),
            };
            // A kernel tree's node without a label by its name, as the Pins rows show it.
            let who = match (&c.label, self.p.zephyr()) {
                (Some(l), _) => l,
                (None, true) => &c.node,
                (None, false) => &c.who,
            };
            let mut what: Vec<&str> = c.function.as_deref().into_iter().collect();
            what.push(&c.property);
            what.extend(c.state.as_deref().filter(|s| *s != "default"));
            let at = c.at.as_ref().map(|o| {
                let file = o.file.file_name().unwrap_or_default().to_string_lossy();
                format!(" · {file}:{}", o.line)
            });
            let style = match live {
                true => Style::new(),
                false => Style::new().fg(colors.muted),
            };
            out.push(Line::from(vec![
                "  ".into(),
                mark,
                Span::styled(format!("{who} {}", what.join(" ")), style),
                at.unwrap_or_default().fg(colors.muted),
            ]));
        }
        let unread = r.kernel.as_ref().is_some_and(|k| k.held.unread.is_some());
        if r.users.is_empty() && !unread {
            out.push("    no node in the tree claims it".fg(colors.muted).into());
        }
        // On a live tree, what the kernel says: its pinmux line and GPIO line, marked where it
        // tells otherwise, and why.
        if self.p.live.is_none() {
            return out;
        }
        out.push(super::dim(colors, "kernel"));
        if let Some(on) = report::no_debugfs(&self.p) {
            out.push(format!("    /sys/kernel/debug cannot be read{on}").into());
        }
        let Some(k) = &r.kernel else {
            return out;
        };
        let mark = match k.differs {
            Some(d) => format!("  {} ", d.mark()).fg(colors.warning),
            None => "    ".into(),
        };
        let line = k.held.mux.as_ref().map(|m| m.line.clone());
        let free = k.held.gpio.is_none() && k.held.unread.is_none();
        let line = line.or_else(|| free.then(|| "nothing holds it".into()));
        let first = line.or_else(|| k.held.gpio.as_ref().map(|g| g.line.clone()));
        out.extend(first.map(|f| Line::from(vec![mark, f.into()])));
        if let Some(g) = k.held.gpio.as_ref().filter(|_| k.held.mux.is_some()) {
            out.push(format!("     {}", g.line).fg(colors.muted).into());
        }
        out.extend(k.why.iter().map(|w| Line::from(format!("    {w}"))));
        out
    }

    /// The Kind view: a row per family with its count, the okay nodes under it, then one line
    /// that folds the disabled ones.
    fn kind_rows(&self) -> Vec<Row> {
        let c = &self.cfg.colors;
        let families = report::kinds(&self.p, &|n| self.picks(n));
        let all = families
            .iter()
            .flat_map(|f| f.okay.iter().chain(&f.disabled));
        let w = all
            .map(|k| k.who.chars().count())
            .max()
            .unwrap_or(0)
            .min(12);
        let node = |f: Family, k: &KindNode| {
            let mut sp = vec![Span::styled(
                format!("{:<w$}  ", k.who),
                family_style(c, Some(f)),
            )];
            let mut detail = vec![Span::raw(k.summary.join(" · "))];
            detail.extend(note(c, &self.problems.report, &k.node, &k.who));
            sp.extend(dimmed(c, detail));
            row(Line::from(sp), To::Node(k.node.clone()))
        };
        let mut out = Vec::new();
        for g in &families {
            let (f, on, off) = (g.family, &g.okay, &g.disabled);
            let mut head = vec![
                f.name().fg(c.family(Some(f))).bold(),
                format!(" · {}", on.len() + off.len()).fg(c.muted),
            ];
            if !off.is_empty() {
                head.push(format!(" · {} okay", on.len()).fg(c.muted));
            }
            let bad: Vec<_> = (on.iter().chain(off))
                .filter_map(|k| self.worst_problem(&k.node))
                .collect();
            if let Some((s, _)) = bad.iter().min() {
                head.extend([
                    " ".into(),
                    problems::mark(c, *s),
                    format!(" {}", bad.len()).into(),
                ]);
            }
            let mut kids: Vec<Row> = on.iter().map(|k| node(f, k)).collect();
            if !off.is_empty() {
                let names: Vec<&str> = off.iter().take(5).map(|k| k.who.as_str()).collect();
                let text = format!("{} … {} disabled", names.join(" · "), off.len());
                let rows = off.iter().map(|k| node(f, k)).map(|r| Row {
                    line: r.line.patch_style(Modifier::DIM),
                    ..r
                });
                kids.push(Row {
                    line: dim(c, text),
                    to: To::None,
                    kids: rows.collect(),
                });
            }
            out.push(Row {
                line: Line::from(head),
                to: To::None,
                kids,
            });
        }
        out
    }
}

/// The Board view's rows: the memory map, the buses with their devices by address, the pins with
/// the conflicts first, and the roles `/chosen` gives; a pin grid line's label at most `room` wide.
pub(super) fn board_rows(
    c: &Colors,
    p: &Project,
    problems: &Problems,
    board: &report::Board,
    pins: &[PinRow],
    room: usize,
) -> Vec<Row> {
    let kinds = p.kinds();
    let mut out = Vec::new();
    let head = |name: &str, style: Style, kids: Vec<Row>| {
        let line = Line::from(Span::styled(name.to_string(), style.bold()));
        Row {
            line,
            to: To::None,
            kids,
        }
    };
    let width =
        |ws: &mut dyn Iterator<Item = &String>| ws.map(|w| w.chars().count()).max().unwrap_or(0);
    let tint = |path: &str| Style::new().fg(c.family(kinds.get(path).map(|k| k.family)));
    let memory = Style::new().fg(c.memory);

    // Regions by address, each with a bar as long as its size on a log scale. Reserved regions
    // inside a memory region nest under it so the parent's size is not read twice.
    let mem = &board.memory;
    let is_reserved = |m: &report::Region| m.node.starts_with("/reserved-memory/");
    let inside = |child: &report::Region, parent: &report::Region| {
        parent.at <= child.at
            && child.at.saturating_add(child.size) <= parent.at.saturating_add(parent.size)
    };
    let mut nested: std::collections::HashMap<usize, Vec<&report::Region>> =
        std::collections::HashMap::new();
    let mut top: Vec<(usize, &report::Region)> = Vec::new();
    for (i, m) in mem.iter().enumerate() {
        if is_reserved(m)
            && let Some((pi, _)) = mem
                .iter()
                .enumerate()
                .filter(|(_, p)| !is_reserved(p) && inside(m, p))
                .min_by_key(|(_, p)| p.size)
        {
            nested.entry(pi).or_default().push(m);
            continue;
        }
        top.push((i, m));
    }
    let log = |s: u128| (s.max(1) as f64).log2();
    let lo = mem.iter().map(|m| log(m.size)).fold(f64::MAX, f64::min);
    let hi = mem.iter().map(|m| log(m.size)).fold(0.0, f64::max);
    let w = width(&mut mem.iter().map(|m| &m.who));
    let bar_of = |s: u128| "█".repeat(2 + ((log(s) - lo) / (hi - lo).max(1.0) * 10.0) as usize);
    let tag_of = |m: &report::Region| {
        let mut tags = vec!["reserved"];
        if let Some(n) = p.merged.find_path(&m.node) {
            if n.prop("no-map").is_some() {
                tags.push("no-map");
            }
            if n.prop("reusable").is_some() {
                tags.push("reusable");
            }
        }
        tags.join(" · ")
    };
    let reserved_bytes = |kids: &[&report::Region]| -> u128 {
        let mut spans: Vec<(u128, u128)> = kids
            .iter()
            .map(|k| (k.at, k.at.saturating_add(k.size)))
            .collect();
        spans.sort_unstable();
        let (mut total, mut cur) = (0u128, None::<(u128, u128)>);
        for (a, b) in spans {
            match cur {
                Some((s, e)) if a <= e => cur = Some((s, e.max(b))),
                Some((s, e)) => {
                    total = total.saturating_add(e - s);
                    cur = Some((a, b));
                }
                None => cur = Some((a, b)),
            }
        }
        if let Some((s, e)) = cur {
            total = total.saturating_add(e - s);
        }
        total
    };
    let rows = top.into_iter().map(|(pi, m)| {
        let bar = bar_of(m.size);
        let kids = nested.remove(&pi).unwrap_or_default();
        let mut sp = vec![
            format!("{:#010x} ", m.at).fg(c.muted),
            Span::styled(format!("{bar:<12} "), memory),
            Span::styled(format!("{:<w$}", m.who), memory),
            format!(" {:>7}", m.text).fg(c.muted),
        ];
        if !kids.is_empty() {
            let free = m.size.saturating_sub(reserved_bytes(&kids));
            sp.push(format!(" · {} free", dtective::tooling::size(free as u64)).fg(c.muted));
        } else if is_reserved(m) {
            sp.push(format!(" · {}", tag_of(m)).fg(c.muted));
        }
        sp.extend(note(c, problems, &m.node, &m.who));
        let last = kids.len().saturating_sub(1);
        let child_rows = kids
            .into_iter()
            .enumerate()
            .map(|(i, k)| {
                let branch = if i == last { "└" } else { "├" };
                let bar = bar_of(k.size);
                let mut sp = vec![
                    format!("{branch} {:#010x} ", k.at).fg(c.muted),
                    Span::styled(format!("{bar:<10} "), memory),
                    Span::styled(format!("{:<w$}", k.who), memory),
                    format!(" {:>7} · {}", k.text, tag_of(k)).fg(c.muted),
                ];
                sp.extend(note(c, problems, &k.node, &k.who));
                row(Line::from(sp), To::Node(k.node.clone()))
            })
            .collect();
        Row {
            line: Line::from(sp),
            to: To::Node(m.node.clone()),
            kids: child_rows,
        }
    });
    out.push(head("Memory map", memory, rows.collect()));

    // Each controller with the devices on it, by address.
    let rows = board.buses.iter().map(|b| {
        let w = width(&mut b.devices.iter().map(|d| &d.who));
        let aw = b.devices.iter().map(|d| d.at.len()).max().unwrap_or(0);
        let last = b.devices.len() - 1;
        let kids = b.devices.iter().enumerate().map(|(i, d)| {
            let branch = if i == last { "└" } else { "├" };
            let mut sp = vec![
                format!("{branch} {:<aw$} ", d.at).fg(c.muted),
                Span::styled(format!("{:<w$}  ", d.who), tint(&d.node)),
                d.kind.clone().fg(c.muted),
            ];
            sp.extend(note(c, problems, &d.node, &d.who));
            let line = match d.okay {
                true => Line::from(sp),
                false => Line::from(sp).patch_style(Modifier::DIM),
            };
            row(line, To::Node(d.node.clone()))
        });
        let line = Line::from(vec![
            Span::styled(format!("{}  ", b.who), tint(&b.node)),
            b.kind.clone().fg(c.muted),
        ]);
        Row {
            line,
            to: To::Node(b.node.clone()),
            kids: kids.collect(),
        }
    });
    let buses = Style::new().fg(c.communication);
    out.push(head("Buses", buses, rows.collect()));

    // The pins: a grid line per port and 16 pins, a cell per pin, that folds the rows of its
    // pins; then the conflicts.
    let family = |n: &str| kinds.get(n).map(|k| k.family);
    let w = pins.iter().map(|r| r.pin.len()).max().unwrap_or(0);
    let pin = |r: &PinRow| {
        row(
            pin_line(c, r, w, &family, false, true),
            To::Pin(r.pin.clone()),
        )
    };
    let mut grid: Vec<(String, Vec<(u64, &PinRow)>)> = Vec::new();
    for r in pins {
        let (port, i) = split_pin(&r.pin);
        // A port by its name, a second line of it by the first pin it shows.
        let label = match i / 16 * 16 {
            0 => port.trim_end_matches(['.', ' ']).to_string(),
            at => format!("{port}{at}"),
        };
        match grid.iter_mut().find(|g| g.0 == label) {
            Some(g) => g.1.push((i % 16, r)),
            None => grid.push((label, vec![(i % 16, r)])),
        }
    }
    // A used cell in its owner's colour, dim when no user holds it while running; on a live tree
    // the kernel's mark where it tells otherwise.
    let cell = |r: &PinRow| {
        let live = r.users.iter().find(|u| u.enabled && u.runtime);
        let owner =
            Style::new().fg(c.family(live.or(r.users.first()).and_then(|u| family(&u.node))));
        let differs = r.kernel.as_ref().and_then(|k| k.differs);
        match (r.conflict, live) {
            (true, _) => "✗".fg(c.error),
            _ if differs.is_some() => differs.unwrap().mark().fg(c.warning),
            (false, Some(_)) => Span::styled("●", owner),
            (false, None) => Span::styled("●", owner).dim(),
        }
    };
    // A label too long for the block by its end, GPIO_DISP_B2_ as …SP_B2_.
    let fit = |l: &str| match l.chars().count() {
        n if n > room => format!("…{}", l.chars().skip(n + 1 - room).collect::<String>()),
        _ => l.to_string(),
    };
    let lw = grid
        .iter()
        .map(|g| fit(&g.0).chars().count())
        .max()
        .unwrap_or(0);
    let mut kids: Vec<Row> = (grid.iter())
        .map(|(label, used)| {
            let mut sp = vec![Span::raw(format!("{:<lw$} ", fit(label)))];
            for k in 0..16 {
                if k == 8 {
                    sp.push(" ".into());
                }
                sp.push(match used.iter().find(|u| u.0 == k) {
                    Some((_, r)) => cell(r),
                    None => "·".fg(c.muted),
                });
            }
            let kids = used.iter().map(|(_, r)| pin(r)).collect();
            Row {
                line: Line::from(sp),
                to: To::Grid(lw),
                kids,
            }
        })
        .collect();
    let bad: Vec<_> = pins.iter().filter(|r| r.conflict).collect();
    kids.extend(bad.iter().map(|r| pin(r)));
    // What a tree that is not Zephyr's leaves out of its pins, one line each, first; with no
    // pins, as the text board gives none, there is no Pins part.
    let blind = report::no_debugfs(p).map(|on| format!("tree only: no debugfs{on}"));
    let notes = (blind.into_iter().chain(report::pin_notes(p))).filter(|_| !pins.is_empty());
    kids.splice(0..0, notes.map(|n| row(n.fg(c.muted).into(), To::None)));
    let used = pins.iter().filter(|r| !r.users.is_empty()).count();
    let mut line = vec![
        "Pins".fg(c.gpio).bold(),
        format!(" · {used} used").fg(c.muted),
    ];
    if !bad.is_empty() {
        let s = if bad.len() == 1 { "" } else { "s" };
        line.push(format!(" · {} conflict{s}", bad.len()).fg(c.error));
    }
    let differ = pins
        .iter()
        .filter(|r| r.kernel.as_ref().is_some_and(|k| k.differs.is_some()));
    match differ.count() {
        0 => {}
        n => line.push(
            format!(
                " · {n} differ{} from the kernel",
                if n == 1 { "s" } else { "" }
            )
            .fg(c.warning),
        ),
    }
    out.push(Row {
        line: Line::from(line),
        to: To::None,
        kids,
    });

    // The roles, by node.
    let w = width(&mut board.roles.iter().map(|r| &r.who));
    let rows = board.roles.iter().map(|r| {
        let line = Line::from(vec![
            Span::styled(format!("{:<w$}  ", r.who), tint(&r.node)),
            r.roles.join(" · ").fg(c.muted),
        ]);
        row(line, To::Node(r.node.clone()))
    });
    out.push(head("Roles", Style::new(), rows.collect()));
    out.retain(|r| !r.kids.is_empty());
    out
}

/// The worst problem of the node at `path`, named `who`, as its mark and message, the node's
/// own name left out.
fn note(c: &Colors, problems: &Problems, path: &str, who: &str) -> Vec<Span<'static>> {
    let Some(r) = problems.worst(path) else {
        return Vec::new();
    };
    let msg = r
        .message
        .strip_prefix(who)
        .map_or(&*r.message, str::trim_start);
    let m = problems::mark(c, r.severity);
    let text = Span::styled(format!(" {msg}"), m.style);
    vec![" ".into(), m, text]
}

/// The tree items of `rows`, at tree path `at`: those `keep` holds for, every row without it,
/// with the rows above them, which go into `open` while there is a `keep`.
fn row_items(
    rows: &[Row],
    keep: Option<&dyn Fn(&Row) -> bool>,
    at: &mut Vec<usize>,
    open: &mut Vec<Vec<usize>>,
) -> Vec<TreeItem<'static, usize>> {
    let mut out = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        at.push(i);
        let kids = row_items(&r.kids, keep, at, open);
        if keep.is_some() && !kids.is_empty() {
            open.push(at.clone());
        }
        if keep.is_none_or(|k| k(r)) || !kids.is_empty() {
            let item = TreeItem::new(i, r.line.clone(), kids);
            out.push(item.expect("rows are numbered in order"));
        }
        at.pop();
    }
    out
}

/// The row at tree path `at`.
fn row_at<'a>(rows: &'a [Row], at: &[usize]) -> Option<&'a Row> {
    let (first, rest) = at.split_first()?;
    let r = rows.get(*first)?;
    match rest.is_empty() {
        true => Some(r),
        false => row_at(&r.kids, rest),
    }
}

/// A pin's name as its port, with the separator, and its number: PD6, P2.6, gpio1 5.
fn split_pin(pin: &str) -> (&str, u64) {
    let port = pin.trim_end_matches(|c: char| c.is_ascii_digit());
    // Renesas RA: P411 is port 4, pin 11.
    let port = if port == "P" && pin.len() == 4 {
        &pin[..2]
    } else {
        port
    };
    (port, pin[port.len()..].parse().unwrap_or(0))
}

/// The tree path of the first row in `rows` that stands for `to`, left in `at`.
fn find_row(rows: &[Row], to: &To, at: &mut Vec<usize>) -> bool {
    for (i, r) in rows.iter().enumerate() {
        at.push(i);
        if r.to == *to || find_row(&r.kids, to, at) {
            return true;
        }
        at.pop();
    }
    false
}

/// Every item's tree path, with whether it has children.
fn paths(items: &[TreeItem<usize>], at: &mut Vec<usize>, out: &mut Vec<(Vec<usize>, bool)>) {
    for i in items {
        at.push(*i.identifier());
        out.push((at.clone(), !i.children().is_empty()));
        paths(i.children(), at, out);
        at.pop();
    }
}

/// Spans without a colour of their own muted: a row's detail after its name.
fn dimmed(c: &Colors, spans: Vec<Span<'static>>) -> impl Iterator<Item = Span<'static>> {
    let muted = c.muted;
    spans.into_iter().map(move |s| match s.style.fg {
        None => s.fg(muted),
        Some(_) => s,
    })
}

/// A pin row: the pin in a column `w` wide, then its users, each name in the colour of its
/// `family`; a user that does not hold the pin while running dim, `free` first when none does. A conflict has
/// the pin in the error colour with ✗ before the users, so a narrow block keeps it. With `words` a
/// disabled user also says so, for text without the dim style. With `live`, where the kernel
/// tells otherwise its mark goes before the users and what it says after them, as on a conflict.
pub(super) fn pin_line(
    colors: &Colors,
    r: &PinRow,
    w: usize,
    family: &dyn Fn(&str) -> Option<Family>,
    words: bool,
    live: bool,
) -> Line<'static> {
    let kernel = r.kernel.as_ref().filter(|_| live);
    let differs = kernel.and_then(|k| k.differs);
    let mark = match (r.conflict, differs) {
        (true, _) => "✗".into(),
        (_, Some(d)) => d.mark().fg(colors.warning),
        _ => " ".into(),
    };
    let mut sp = vec![Span::raw(format!("{:<w$} ", r.pin)), mark, " ".into()];
    if !r.users.is_empty() && !r.users.iter().any(|c| c.runtime) {
        sp.push("free · ".fg(colors.muted));
    }
    // A node once, by its first claim that holds the pin while running if it has one; Context
    // lists them all.
    let mut users: Vec<&PinUser> = r.users.iter().collect();
    users.sort_by_key(|c| (c.row, !c.runtime));
    users.dedup_by_key(|c| c.row);
    for (i, c) in users.into_iter().enumerate() {
        if i > 0 {
            sp.push(" · ".fg(colors.muted));
        }
        // A GPIO LED or key goes without the word gpios, a kernel regulator without gpio.
        let mut s = String::new();
        if !matches!(c.what.as_str(), "gpios" | "gpio") {
            s = format!(" {}", c.what);
        }
        if let Some(st) = c.state.as_deref().filter(|s| *s != "default") {
            s = format!("{s} ({st})");
        }
        if words && !c.enabled {
            s += " (disabled)";
        }
        let who = c.who.clone().fg(colors.family(family(&c.node)));
        sp.extend(match c.enabled && c.runtime {
            true => [who, s.into()],
            false => [who.dim(), s.dim()],
        });
    }
    let gap = if r.users.is_empty() { "" } else { " · " };
    if let Some(k) = kernel.filter(|_| differs.is_some() || r.conflict) {
        sp.extend([
            format!("{gap}kernel: ").fg(colors.muted),
            k.held.short().fg(colors.warning),
        ]);
    }
    match r.conflict {
        true => Line::from(sp).fg(colors.error),
        false => Line::from(sp),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::tui::config::Block as B;
    use object::{Object, ObjectSymbol};
    use ratatui::crossterm::event::{Event, KeyCode as K, KeyModifiers as M, MouseEvent};

    use super::super::gallery::scanned;
    use super::super::tests::{area, draw, has, in_workspace, press, settle, text, uart4};
    use super::*;

    const BUILD: &str = "zephyr/build";

    /// The reload dot goes after the name, not after a bar in the same colour before it.
    #[test]
    fn mark_rows_dots_the_name() {
        let mut app = uart4();
        let p = app.selected().unwrap().path.clone();
        app.changed = ([p.clone()].into(), std::time::Instant::now());
        let fg = Style::new().fg(app
            .cfg
            .colors
            .family(app.p.kinds().get(&p).map(|k| k.family)));
        let muted = Style::new().fg(app.cfg.colors.muted);
        let sp = vec![
            Span::styled("███ ", fg),
            Span::styled("uart4    ", fg),
            Span::styled(" 4 KiB", muted),
            " ".into(),
            Span::styled("! conflict", fg),
        ];
        let mut rows = [row(Line::from(sp), To::Node(p))];
        app.mark_rows(&mut rows);
        assert_eq!(rows[0].line.to_string(), "███ uart4 •   4 KiB ! conflict");
    }

    /// A row that moved under the selected node, its tree path unchanged, is selected again.
    #[test]
    fn outline_start_follows_moved_row() {
        let mut app = uart4();
        app.set_view(NodeView::Kind);
        let rows = app.outline().rows.clone();
        app.outline_start(&rows);
        let good = app.node_tree().selected().to_vec();
        let mut other = Vec::new();
        assert!(find_row(
            &rows,
            &rows
                .iter()
                .flat_map(|r| &r.kids)
                .flat_map(|r| std::iter::once(r).chain(&r.kids))
                .find(|r| matches!(&r.to, To::Node(p) if *p != app.selected().unwrap().path))
                .unwrap()
                .to,
            &mut other
        ));
        app.node_tree().select(other);
        app.outline_start(&rows);
        assert_eq!(app.node_tree().selected(), good);
        app.node_tree().select(vec![0]);
        app.reload();
        app.outline_start(&rows);
        assert_eq!(app.node_tree().selected(), good);
    }

    /// The Nodes block at 240x45, 60 percent wide so its rows show whole, and whether the first
    /// row holding `what` is dim there.
    fn nodes(app: &mut App, what: &str) -> (String, bool) {
        let width = app.cfg.layout.nodes_width;
        app.cfg.layout.nodes_width = crate::tui::config::Percent(60);
        let buf = draw(app, 240, 45);
        app.cfg.layout.nodes_width = width;
        let r = area(app, B::Nodes);
        let s = text(&buf, r);
        let at = s
            .lines()
            .enumerate()
            .find_map(|(y, l)| Some((y, l.find(what)?)));
        let dim = at.is_some_and(|(y, x)| {
            let x = s.lines().nth(y).unwrap()[..x].chars().count();
            let cell = &buf[(r.x + x as u16, r.y + y as u16)];
            cell.modifier.contains(Modifier::DIM)
        });
        (s, dim)
    }

    fn path(app: &App, label: &str) -> String {
        app.p.merged.find_label(label).unwrap().path.clone()
    }

    /// A row too long for the block ends in `…`.
    #[test]
    fn long_rows_end_in_an_ellipsis() {
        let mut app = uart4();
        app.focus = B::Nodes;
        let buf = draw(&mut app, 80, 30);
        let s = text(&buf, area(&app, B::Nodes));
        let cut = s.lines().filter(|l| l.ends_with("…│")).count();
        assert!(cut > 0, "{s}");
    }

    /// The okay filter shows the okay nodes and a disabled parent of one dim, the problems
    /// filter the nodes with a mark, each named in the title; the devices filter needs a build.
    #[test]
    fn filters_on_the_file_alone() {
        let mut app = uart4();
        settle(&mut app);
        let okay = app.p.merged.walk().filter(|n| n.okay()).count();
        app.focus = B::Nodes;
        app.toggle_filter('o');
        let (s, dim) = nodes(&mut app, "uart4");
        let title = format!("Nodes · okay · {okay} ");
        has(&s, &[&title, "uart4: serial@40010000"]);
        assert!(!dim && !s.contains("uart7"), "{s}");
        // An okay child of a disabled node, with the node dim above it.
        app.follow(&format!("{}/pwm", path(&app, "timers2")));
        let (s, dim) = nodes(&mut app, "timers2");
        assert!(dim && s.contains("  pwm  st,stm32-pwm"), "{s}");
        assert!(!nodes(&mut app, "  pwm").1);
        app.toggle_filter('o');
        app.toggle_filter('!');
        let marked: Vec<String> = (app.p.merged.walk())
            .filter(|n| app.problem_mark(&n.path).is_some())
            .map(|n| n.name.clone())
            .collect();
        let (s, _) = nodes(&mut app, "");
        let title = format!("Nodes · problems · {} ", marked.len());
        has(&s, &[&title, &marked[0]]);
        app.toggle_filter('d');
        let s = nodes(&mut app, "").0;
        has(
            &s,
            &[
                "Nodes · devices · problems",
                "no build: devices come from a build",
            ],
        );
    }

    /// A filter keeps the selected node when it keeps it, else selects its nearest shown parent;
    /// a jump to a node it leaves out shows it, dim, while it is selected.
    #[test]
    fn filtering_keeps_the_node_or_its_nearest_shown_parent() {
        let mut app = uart4();
        app.toggle_filter('o');
        assert_eq!(app.selected().unwrap().path, path(&app, "uart4"));
        app.toggle_filter('o');
        let uart7 = path(&app, "uart7");
        app.follow(&uart7);
        app.toggle_filter('o');
        assert_eq!(app.selected().unwrap().path, "/soc");
        app.follow(&uart7);
        let (s, dim) = nodes(&mut app, "uart7");
        assert!(dim, "{s}");
        press(&mut app, K::Backspace);
        assert!(!nodes(&mut app, "").0.contains("uart7"));
    }

    /// The find filter keeps to the filters: with okay on a disabled match is passed over.
    #[test]
    fn find_keeps_to_the_filters() {
        let mut app = uart4();
        app.focus = B::Nodes;
        app.toggle_filter('o');
        press(&mut app, K::Char('/'));
        "serial@4001"
            .chars()
            .for_each(|c| press(&mut app, K::Char(c)));
        let (s, _) = nodes(&mut app, "");
        has(&s, &["find: serial@4001", "uart4: serial@40010000"]);
        assert!(!s.contains("uart5"), "{s}");
        press(&mut app, K::Esc);
        app.toggle_filter('o');
        press(&mut app, K::Char('/'));
        "serial@4001"
            .chars()
            .for_each(|c| press(&mut app, K::Char(c)));
        assert!(nodes(&mut app, "").0.contains("uart5"));
    }

    /// Find also takes a pin, an address, a bus and an interrupt, and says why in place of the
    /// compatible, fact and bus, which come back when the find closes.
    #[test]
    fn find_by_pin_address_bus_and_irq() {
        if super::super::tests::workspace().is_none() {
            return eprintln!("skipped: no Zephyr bindings for the bus and the interrupt cells");
        }
        let mut app = uart4();
        app.focus = B::Nodes;
        let finds = [
            ("pf5", "gt911: gt911@5d", "pin PF5 irq-gpios"),
            (
                "0x4001000C",
                "uart4: serial@40010000",
                "reg 0x40010000 holds 0x4001000c",
            ),
            ("i2c5", "mipid02: bridge@14", "on i2c5 0x14"),
            ("irq 53", "uart4: serial@40010000", "SPI 53"),
        ];
        for (q, who, why) in finds {
            press(&mut app, K::Esc);
            press(&mut app, K::Char('/'));
            q.chars().for_each(|c| press(&mut app, K::Char(c)));
            let s = nodes(&mut app, "").0;
            let row = s
                .lines()
                .find(|l| l.contains(who))
                .unwrap_or_else(|| panic!("{s}"));
            assert!(row.trim_end_matches(['│', ' ']).ends_with(why), "{s}");
            assert_eq!(row.matches(why).count(), 1, "{s}");
            assert!(!row.contains("st,") && !row.contains("goodix"), "{s}");
        }
        assert!(!nodes(&mut app, "").0.contains("uart5"));
        press(&mut app, K::Esc);
        has(
            &nodes(&mut app, "").0,
            &["uart4: serial@40010000  st,stm32-uart"],
        );
    }

    /// Kind and Board find the nodes the tree finds and the rows whose text holds `q`, and Board
    /// also the rows of pin `q` and of the found nodes' pins.
    #[test]
    fn find_in_kind_and_board() {
        if super::super::tests::workspace().is_none() {
            return eprintln!("skipped: no Zephyr bindings for the bus and the interrupt cells");
        }
        let mut app = uart4();
        app.focus = B::Nodes;
        let find = |app: &mut App, v, q: &str| {
            app.set_view(v);
            press(app, K::Esc);
            press(app, K::Char('/'));
            q.chars().for_each(|c| press(app, K::Char(c)));
            nodes(app, "").0
        };
        let s = find(&mut app, NodeView::Kind, "irq 53");
        has(&s, &["uart4"]);
        assert!(!s.contains("uart5") && !s.contains("i2c1"), "{s}");
        let s = find(&mut app, Board, "i2c5");
        has(&s, &["i2c5", "0x14 mipid02", "0x5d gt911", "PF5"]);
        assert!(!s.contains("i2c1"), "{s}");
        let s = find(&mut app, Board, "pf5");
        has(&s, &["PF5", "gt911 irq-gpios"]);
        assert!(!s.contains("PD6"), "{s}");
        // A row whose text holds the find text, in any case, though find finds no node.
        has(&find(&mut app, NodeView::Kind, "UART4"), &["uart4"]);
        has(&find(&mut app, Board, "console"), &["Roles", "console"]);
    }

    /// A click on a view's name shows that view, on a filter's key flips the filter.
    #[test]
    fn a_click_on_a_name_switches() {
        let mut app = uart4();
        has(&nodes(&mut app, "").0, &["Tree · Kind · Board"]);
        let words = [
            Word::View(NodeView::Kind),
            Word::Filter('o'),
            Word::View(Board),
            Word::Filter('!'),
            Word::View(Tree),
            Word::Filter('o'),
        ];
        for w in words {
            let before = app.nodes.filters;
            let r = app.nodes.words.iter().find(|x| x.1 == w).unwrap().0;
            let (column, row, modifiers) = (r.x + 1, r.y, M::NONE);
            let kind = Mk::Down(MouseButton::Left);
            app.handle(Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers,
            }));
            match w {
                Word::View(v) => assert_eq!(app.nodes.view, v),
                Word::Filter(c) => assert_eq!(app.on(c), !*flag(&mut { before }, c)),
            }
            nodes(&mut app, "");
        }
        assert!(app.nodes.filters.problems && !app.nodes.filters.okay);
    }

    /// In Nodes `v` steps through the views and `o`, `d`, `!` flip the filters, each kept in the
    /// config file; elsewhere none of them does anything.
    #[test]
    fn keys_switch_and_save() {
        let mut app = uart4();
        let dir =
            std::env::temp_dir().join(format!("{}-view-{}", dtective::NAME, std::process::id()));
        let path = dir.join("config.toml");
        app.cfg.path = Some(path.clone());
        // The keys on the bottom border, shorter where the block is narrower.
        let s = nodes(&mut app, "").0;
        has(&s, &["└ v view · o okay · d devices · ! problems ─"]);
        assert!(!s.lines().nth(1).unwrap().contains("v view"), "{s}");
        let s = text(&draw(&mut app, 160, 45), area(&app, B::Nodes));
        has(&s, &["└ v view · o okay · d dev · ! ─"]);
        let s = text(&draw(&mut app, 70, 45), area(&app, B::Nodes));
        has(&s, &["└ v · o · d · ! ─"]);
        app.focus = B::Nodes;
        let foot = text(&draw(&mut app, 160, 45), Rect::new(0, 44, 160, 1));
        has(&foot, &["v next view", "o okay only"]);
        for v in [NodeView::Kind, Board, Tree, NodeView::Kind] {
            press(&mut app, K::Char('v'));
            assert_eq!(app.nodes.view, v);
        }
        for c in ['o', 'd', '!', 'd'] {
            press(&mut app, K::Char(c));
        }
        assert!(app.status.contains("saved as default"), "{}", app.status);
        let saved = crate::tui::config::Config::load(&path).unwrap().layout;
        let on = Filters {
            okay: true,
            devices: false,
            problems: true,
        };
        assert_eq!((saved.nodes, saved.filters()), (NodeView::Kind, on));
        app.focus = B::Sources;
        for c in ['v', 'o', 'd', '!'] {
            press(&mut app, K::Char(c));
        }
        assert_eq!((app.nodes.view, app.nodes.filters), (NodeView::Kind, on));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// On real builds the okay filter keeps every view to the okay nodes and the title counts
    /// them.
    #[test]
    fn okay_filter_in_every_view_on_real_builds() {
        let big = dtective::build_dir("big/mimxrt1170_evk-all");
        for dir in [BUILD, &big] {
            let Some(mut app) = scanned(dir) else {
                eprintln!("skipped: no build at {dir}");
                continue;
            };
            let total = app.p.merged.walk().count();
            let okay = app.p.merged.walk().filter(|n| n.okay()).count();
            for v in [Tree, NodeView::Kind, Board] {
                app.set_view(v);
                assert_eq!(app.nodes_title(), format!(" Nodes · {total} "));
                app.toggle_filter('o');
                assert_eq!(app.pick_count(), okay, "{v:?}");
                let title = app.nodes_title();
                assert_eq!(title, format!(" Nodes · okay · {okay} "));
                let s = nodes(&mut app, "").0;
                has(&s, &[title.trim()]);
                assert!(!s.contains(" disabled"), "{s}");
                app.toggle_filter('o');
            }
        }
    }

    /// The `__device_dts_ord_<N>` symbols that `zephyr.elf` defines.
    fn elf_devices(build: &Path) -> usize {
        let data = std::fs::read(build.join("zephyr/zephyr.elf")).unwrap();
        let elf = object::File::parse(&*data).unwrap();
        let device = |s: &object::Symbol| {
            let n = s.name().unwrap_or_default();
            !s.is_undefined() && n.strip_prefix("__device_dts_ord_").is_some()
        };
        elf.symbols().filter(device).count()
    }

    /// On the MP135 build: the devices filter keeps the nodes whose device the linked image
    /// holds; rows say their kind, fact and bus; the Kind view groups the nodes by family with
    /// the disabled ones folded, Enter and `+`/`-` fold, and the Kind tree follows a jump.
    #[test]
    fn tree_and_kind_on_the_mp135_build() {
        let Some(mut app) = scanned(BUILD) else {
            return eprintln!("skipped: no build at {BUILD}");
        };
        let uart4 = path(&app, "uart4");
        app.follow(&uart4);
        app.focus = B::Nodes;
        app.toggle_filter('d');
        let n = app.pick_count();
        assert_eq!(n, elf_devices(Path::new(&in_workspace(BUILD))));
        let (s, dim) = nodes(&mut app, "soc");
        let title = format!("Nodes · devices · {n} ");
        let row = "uart4: serial@40010000  st,stm32-uart 115200";
        has(&s, &[&title, row]);
        assert!(dim && !s.contains("uart7"), "{s}");
        app.toggle_filter('d');
        app.follow(&path(&app, "gt911"));
        let s = nodes(&mut app, "").0;
        has(&s, &["gt911: gt911@5d  goodix,gt911 on i2c5 0x5d"]);

        app.follow(&uart4);
        app.set_view(NodeView::Kind);
        let s = nodes(&mut app, "").0;
        has(
            &s,
            &[
                "▾ Memory · ",
                "sysram        0x2ffe0000 112 KiB SYSRAM",
                "eth_ram       0x2fff8000  32 KiB ETH_SRAM ▲ overlaps sysram",
                "uart4         115200 · TX PD6 · RX PD8 · console · shell-uart",
                " disabled",
                "▸ Timing",
            ],
        );
        assert_eq!(app.nodes.kind.selected().len(), 2);
        // Up to the family, Enter folds it; the node selected last stays.
        while app.nodes.kind.selected().len() > 1 {
            press(&mut app, K::Up);
        }
        let last = app.selected().unwrap().path.clone();
        press(&mut app, K::Enter);
        let s = nodes(&mut app, "").0;
        assert!(
            s.contains("▸ Communication") && !s.contains("uart4 "),
            "{s}"
        );
        assert_eq!(app.selected().unwrap().path, last);
        press(&mut app, K::Char('+'));
        let s = nodes(&mut app, "").0;
        assert!(s.contains("▾ spi2 · spi3") && !s.contains("▸"), "{s}");
        press(&mut app, K::Char('-'));
        let s = nodes(&mut app, "").0;
        assert!(
            s.contains("▸ Timing") && s.contains("▾ Communication"),
            "{s}"
        );
        // A jump to a disabled node opens its folded line.
        app.follow(&path(&app, "uart7"));
        let s = nodes(&mut app, "").0;
        assert!(s.contains("▾ spi2 · spi3"), "{s}");
        assert_eq!(app.nodes.kind.selected().len(), 3);
    }

    /// On the MP135 build the Board view draws the memory map with the overlap marked, each
    /// I2C bus with its devices by address, the pin grid with the conflicts under it and the roles;
    /// a row selects its node, and back returns to the row.
    #[test]
    fn board_on_the_mp135_build() {
        let Some(mut app) = scanned(BUILD) else {
            return eprintln!("skipped: no build at {BUILD}");
        };
        app.focus = B::Nodes;
        app.set_view(Board);
        let s = nodes(&mut app, "").0;
        has(
            &s,
            &[
                "▾ Memory map",
                "0x2ffe0000 ███          sysram   112 KiB",
                "0x2fff8000 ██           eth_ram   32 KiB ▲ overlaps sysram",
                "▾ i2c5  i2c 100 kHz · 2 devices",
                "├ 0x14 mipid02  video",
                "└ 0x5d gt911    input",
                "└ 0x33 pmic  regulator",
                "▾ Pins · ",
                "✗ user_button · red_led_2",
                "▸ PA       ·●●····· ●●··●✗●●",
                "uart4     console · shell-uart",
            ],
        );
        press(&mut app, K::Home);
        press(&mut app, K::Down);
        assert_eq!(app.selected().unwrap().path, path(&app, "sysram"));
        app.follow(&path(&app, "gt911"));
        draw(&mut app, 240, 45);
        let gt911 = To::Node(path(&app, "gt911"));
        assert!(app.outline_to().is_some_and(|t| t.0 == gt911));
        app.back();
        assert_eq!(app.selected().unwrap().path, path(&app, "sysram"));
        assert_eq!(app.nodes.board.selected(), [0, 0]);
    }

    /// The Board rows are built once and kept, and built again when a filter or the problems
    /// change; the problem marks are indexed once until then too.
    #[test]
    fn outline_is_kept_until_its_inputs_change() {
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/conflict.dts");
        let cfg = crate::tui::config::Config::default();
        let mut app = App::open(Path::new(file), None, cfg).unwrap();
        app.set_view(Board);
        let o = app.outline();
        assert!(Rc::ptr_eq(&o, &app.outline()));
        app.toggle_filter('o');
        let okay = app.outline();
        assert!(!Rc::ptr_eq(&o, &okay));
        app.refresh();
        assert!(!Rc::ptr_eq(&okay, &app.outline()));
        let path = app.problems.report.rows[0].node.clone();
        assert!(app.problem_mark(&path).is_some());
        app.problems.report.rows.clear();
        assert!(
            app.problem_mark(&path).is_some(),
            "kept until the problems change"
        );
        app.nodes.forget();
        assert!(app.problem_mark(&path).is_none());
    }

    /// The pins of the conflict fixture in the Board view: a grid line per port, a conflict cell ✗,
    /// then the conflicts; with every row open a row per pin with its users, a sleep state and a
    /// disabled node dim, the okay filter dropping the latter. A click on a cell picks its pin; a
    /// pin row selects its first user and lists every user in Context, where Enter follows one;
    /// back returns to the pin row.
    #[test]
    fn pins_of_the_conflict_fixture() {
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/conflict.dts");
        let cfg = crate::tui::config::Config::default();
        let mut app = App::open(Path::new(file), None, cfg).unwrap();
        app.focus = B::Nodes;
        app.set_view(Board);
        let (s, _) = nodes(&mut app, "");
        has(
            &s,
            &[
                "▾ Pins · 7 used · 2 conflicts",
                "▸ PA ·····●·· ●··●····",
                "▸ PD ······✗· ●·······",
                "▸ P2 ······✗· ········",
                "  PD6  ✗ uart4 TX · led_red",
                "  P2.6 ✗ uart136 pinctrl-0 · led_p26",
            ],
        );
        // A click on cell PD6 opens its line and picks it; on a free cell it picks none.
        let r = area(&app, B::Nodes);
        let y = s.lines().position(|l| l.contains("▸ PD")).unwrap() as u16;
        let x = s
            .lines()
            .nth(y.into())
            .unwrap()
            .chars()
            .position(|c| c == '✗');
        for (dx, pin) in [(1, None), (0, Some("PD6"))] {
            let (column, row) = (r.x + x.unwrap() as u16 + dx, r.y + y);
            let (kind, modifiers) = (Mk::Down(MouseButton::Left), M::NONE);
            let e = MouseEvent {
                kind,
                column,
                row,
                modifiers,
            };
            app.handle(Event::Mouse(e));
            assert_eq!(
                app.pin_row().map(|(o, i)| o.pins[i].pin.clone()).as_deref(),
                pin
            );
            nodes(&mut app, "");
        }
        assert_eq!(app.selected().unwrap().path, "/soc/serial@40010000");
        app.fold_outline(true);
        let (s, _) = nodes(&mut app, "");
        has(
            &s,
            &[
                "PA5    spi1 SCK · button",
                "PA11   i2c1 SCL",
                "PG9    spi1 SCK_SLEEP (sleep) · led_green",
            ],
        );
        assert!(nodes(&mut app, "button").1 && nodes(&mut app, "SCK_SLEEP").1);
        app.toggle_filter('o');
        let s = nodes(&mut app, "").0;
        assert!(
            s.contains("PA5    spi1 SCK") && !s.contains("button"),
            "{s}"
        );
        app.toggle_filter('o');

        let mut at = Vec::new();
        assert!(find_row(
            &app.outline().rows,
            &To::Pin("PD6".into()),
            &mut at
        ));
        app.outline_select(at);
        app.outline_moved();
        assert_eq!(app.selected().unwrap().path, "/soc/serial@40010000");
        let buf = draw(&mut app, 240, 45);
        let context = text(&buf, area(&app, B::Context));
        has(
            &context,
            &["PD6", "✗ uart4 TX pinctrl-0", "✗ led_red gpios"],
        );
        let row = app.nodes.board.selected().to_vec();
        press(&mut app, K::Enter);
        assert_eq!(app.focus, B::Context);
        press(&mut app, K::Down);
        press(&mut app, K::Enter);
        assert_eq!(app.selected().unwrap().path, "/leds/led_0");
        // Back to the user picked in Context, then to the pin row in Nodes.
        app.back();
        assert_eq!((app.focus, app.pick.1), (B::Context, 1));
        app.back();
        assert_eq!((app.focus, app.nodes.view), (B::Nodes, Board));
        assert_eq!(app.nodes.board.selected(), row);
    }

    #[test]
    fn reserved_memory_nests_under_parent() {
        let dir = std::env::temp_dir().join(format!("{}-reserved-board", dtective::NAME));
        std::fs::create_dir_all(&dir).unwrap();
        let dts = dir.join("b.dts");
        std::fs::write(
            &dts,
            "/dts-v1/;\n/ {\n\t#address-cells = <1>; #size-cells = <1>;\n\
             \tmemory@c0000000 { device_type = \"memory\"; reg = <0xc0000000 0x20000000>; };\n\
             \treserved-memory { #address-cells = <1>; #size-cells = <1>; ranges;\n\
             \t\toptee@dd000000 { reg = <0xdd000000 0x3000000>; no-map; };\n\
             \t};\n};\n",
        )
        .unwrap();
        let dtb = dir.join("b.dtb");
        let ok = std::process::Command::new("dtc")
            .args(["-I", "dts", "-O", "dtb", "-o"])
            .arg(&dtb)
            .arg(&dts)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            return;
        }
        let p = Project::open(&dtb, None, &dtective::config::Zephyr::default()).unwrap();
        let b = report::board(&p, &|_| true);
        let rows = board_rows(&Colors::default(), &p, &Problems::default(), &b, &[], 0);
        let mem = &rows[0].kids;
        assert_eq!(mem.len(), 1);
        assert!(mem[0].line.to_string().contains("512 MiB · 464 MiB free"));
        assert_eq!(mem[0].kids.len(), 1);
        assert!(
            mem[0].kids[0]
                .line
                .to_string()
                .contains("optee@dd000000   48 MiB · reserved · no-map"),
            "{}",
            mem[0].kids[0].line
        );
    }
}
