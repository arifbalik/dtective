//! Every action in one table, which drives the command palette (Ctrl-P or `:`), the `?` help,
//! the footer and the few direct keys. The blocks keep their own movement keys.

use crate::tui::config::{Block as B, Filters, NodeView, Palette};
use dtective::source::Node;
use ratatui::Frame;
use ratatui::crossterm::event::{
    KeyCode as K, KeyEvent, KeyModifiers as M, MouseButton, MouseEvent, MouseEventKind as Mk,
};
use ratatui::layout::{Constraint as C, Layout, Margin, Position, Rect};
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use tui_tree_widget::TreeState;

use super::export::Format;
use super::nodes::Word;
use super::{App, Popup, Viewer, chars, dim, fit, frame};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Group {
    Navigate,
    View,
    Edit,
}

/// Where an action's keys run it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Scope {
    /// Wherever no popup, typed text or block takes the key.
    Any,
    /// Only in the Nodes block, and in the footer only there.
    Nodes,
    /// As `Any`, and its Ctrl keys over popups and typed text too.
    Always,
    /// On a live tree only, and in the footer only there.
    Live,
}

pub(super) struct Action {
    pub name: &'static str,
    pub group: Group,
    /// The keys that run it, space separated, as shown and as matched; "" when only the palette
    /// runs it.
    pub key: &'static str,
    pub about: &'static str,
    /// `None` for keys each block handles itself, listed for the help and the footer.
    pub run: Option<fn(&mut App)>,
    /// Only changes the view, so the palette runs it on the picked row as a preview.
    pub live: bool,
    pub scope: Scope,
}

const fn act(
    name: &'static str,
    group: Group,
    key: &'static str,
    about: &'static str,
    run: Option<fn(&mut App)>,
) -> Action {
    Action {
        name,
        group,
        key,
        about,
        run,
        live: false,
        scope: Any,
    }
}

impl Action {
    const fn live(self) -> Self {
        Self { live: true, ..self }
    }

    const fn only(self, scope: Scope) -> Self {
        Self { scope, ..self }
    }
}

use Group::{Edit, Navigate, View};
use Scope::{Always, Any, Live, Nodes};

#[rustfmt::skip]
pub(super) const ACTIONS: &[Action] = &[
    act("Move", Navigate, "↑↓←→", "move in the block; ←→ fold the tree", None),
    act("Open", Navigate, "Enter", "open the text, follow a link, edit", None),
    act("Close", Navigate, "Esc", "close what is open, else back to Nodes", None),
    act("Back", Navigate, "Bksp Alt-Left", "the view before the last jump", Some(App::back)),
    act("Forward", Navigate, "Alt-Right Shift-Bksp", "the view the last back left", Some(App::forward)),
    act("Next block", Navigate, "Tab", "focus the next block", Some(|a| a.step_focus(1))),
    act("Previous block", Navigate, "Shift-Tab", "focus the block before", Some(|a| a.step_focus(-1))),
    act("Find", Navigate, "/", "filter the tree, or find in the text", Some(App::find)),
    act("Go to node", Navigate, "", "list every node, or type a name here", Some(App::node_list)),
    act("Commands", Navigate, "Ctrl-P :", "run any action by name", Some(App::palette)),
    act("Help", Navigate, "?", "every action and its key", Some(|a| a.popup = Popup::Help(0))),
    act("Kconfig: full entries", View, "", "each symbol's whole entry; ? in the Kconfig block", Some(App::kconfig_info)),
    act("Quit", Navigate, "q Ctrl-Q Ctrl-C", "also Esc in Nodes", Some(|a| a.quit = true)).only(Always),
    act("Problems", View, "p", "every check: binding, reference, dtc, conflict, override, boot and the build log", Some(|a| a.problems.open = !a.problems.open)).live(),
    act("Expand all", View, "+", "in Nodes: open every node", Some(App::expand_all)).live().only(Nodes),
    act("Collapse all", View, "-", "in Nodes: close all but the selected path", Some(App::collapse_all)).live().only(Nodes),
    act("Next colour palette", View, "c", "terminal, quiet, contrast; saved as default", Some(App::next_palette)),
    act("Next view", View, "v", "in Nodes: Tree, Kind, Board", Some(|a| a.change(Word::View(a.next_view())))).only(Nodes),
    act("Okay only", View, "o", "in Nodes: hide nodes not okay", Some(|a| a.change(Word::Filter('o')))).only(Nodes),
    act("Devices only", View, "d", "in Nodes: only nodes that become a device", Some(|a| a.change(Word::Filter('d')))).only(Nodes),
    act("Problems only", View, "!", "in Nodes: only nodes with a problem", Some(|a| a.change(Word::Filter('!')))).only(Nodes),
    act("Open in editor", Edit, "e", "your editor at the file and line here", Some(App::open_editor)),
    act("Copy", Edit, "y", "the macros shown for this line in turn, C and CMake", Some(App::copy)),
    act("Fix", Edit, "f", "write the fix for this line into the overlay", Some(App::apply_fix)),
    act("Reload", Edit, "", "read the merged tree, run the checks", Some(App::reload)),
    act("Re-read", View, "r", "read the live tree again", Some(App::reread)).only(Live),
    act("Save screen as HTML", Edit, "", "a web page in the current directory", Some(|a| a.save_as(Format::Html))),
    act("Save screen as SVG", Edit, "", "a picture in the current directory", Some(|a| a.save_as(Format::Svg))),
];

/// The footer: these actions' keys, in this order.
const FOOTER: [&str; 9] = [
    "Move",
    "Open",
    "Close",
    "Find",
    "Next view",
    "Okay only",
    "Re-read",
    "Help",
    "Commands",
];

/// The `[keys]` table of the config file: the keys of the actions it names, space separated
/// as the help prints them; the other actions keep the table's keys.
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(try_from = "toml::Table")]
pub struct Keys(std::collections::BTreeMap<&'static str, String>);

/// The keys besides a character and Ctrl with a character that [`Keys::action_for`] matches.
const NAMED: [&str; 6] = [
    "Tab",
    "Shift-Tab",
    "Bksp",
    "Shift-Bksp",
    "Alt-Left",
    "Alt-Right",
];

/// `k` as the help prints it: a character, Ctrl and a character, or a named key, case ignored
/// but in a lone character.
fn parse_key(k: &str) -> Result<String, String> {
    let one = |s: &str| {
        let mut c = s.chars();
        c.next()
            .filter(|x| c.next().is_none() && !x.is_whitespace())
    };
    let ctrl = k.get(..5).filter(|p| p.eq_ignore_ascii_case("ctrl-"));
    match NAMED.iter().find(|n| n.eq_ignore_ascii_case(k)) {
        _ if one(k).is_some() => Ok(k.into()),
        Some(n) => Ok(n.to_string()),
        None => match ctrl.and_then(|_| one(&k[5..])) {
            Some(c) => Ok(format!("Ctrl-{}", c.to_ascii_uppercase())),
            None => Err(format!(
                "\"{k}\" is no key: a character, Ctrl- and a character, or one of {}",
                NAMED.join(", ")
            )),
        },
    }
}

impl TryFrom<toml::Table> for Keys {
    type Error = String;

    /// Each entry is an action as the help names it, case ignored, and a key or a list of keys;
    /// a key two actions claim is an error.
    fn try_from(t: toml::Table) -> Result<Self, String> {
        let mut keys = Self::default();
        for (name, v) in &t {
            let a = ACTIONS.iter().find(|a| a.name.eq_ignore_ascii_case(name));
            let a = a.ok_or_else(|| format!("no action is named \"{name}\""))?;
            if a.run.is_none() {
                return Err(format!(
                    "{} belongs to each block and keeps its keys",
                    a.name
                ));
            }
            let list = match v {
                toml::Value::String(s) => Some(s.split_whitespace().collect()),
                toml::Value::Array(l) => l.iter().map(toml::Value::as_str).collect(),
                _ => None,
            };
            let list: Vec<_> = list.ok_or_else(|| format!("{name}: a key or a list of keys"))?;
            let list: Vec<_> = list.into_iter().map(parse_key).collect::<Result<_, _>>()?;
            keys.0.insert(a.name, list.join(" "));
        }
        let mut seen = std::collections::HashMap::new();
        for a in ACTIONS {
            for k in keys.of(a).split(' ').filter(|k| !k.is_empty()) {
                if let Some(b) = seen.insert(k, a.name) {
                    return Err(format!(
                        "{k} is the key of both {b} and {}: give one of them other keys, or [] for none",
                        a.name
                    ));
                }
            }
        }
        Ok(keys)
    }
}

impl Keys {
    /// The keys of `a`, space separated; "" when only the palette runs it.
    fn of(&self, a: &Action) -> &str {
        self.0.get(a.name).map_or(a.key, String::as_str)
    }

    /// The footer keys and what they do, from the table; the Nodes keys only with `nodes`
    /// focused, the live tree's only on a `live` one, and no action without a key.
    pub(super) fn footer(&self, nodes: bool, live: bool) -> Vec<(&str, String)> {
        let by_name = |n| ACTIONS.iter().find(|a| a.name == n);
        let all = FOOTER.into_iter().filter_map(by_name);
        let all = all.filter(|a| (nodes || a.scope != Nodes) && (live || a.scope != Live));
        let first = |a: &Action| self.of(a).split(' ').next().unwrap_or_default();
        let all = all.map(|a| (first(a), a.name.to_lowercase()));
        all.filter(|(k, _)| !k.is_empty()).collect()
    }

    /// The keys of the table's action `name`.
    pub(super) fn named(&self, name: &str) -> impl Iterator<Item = &str> {
        let a = ACTIONS.iter().filter(move |a| a.name == name);
        a.flat_map(|a| self.of(a).split(' '))
            .filter(|k| !k.is_empty())
    }

    /// The widest key of the table, and a space.
    fn width(&self) -> usize {
        ACTIONS.iter().map(|a| chars(self.of(a))).max().unwrap_or(0) + 1
    }

    /// The action `key` runs directly among the actions of `scopes`, if any.
    pub(super) fn action_for(&self, key: KeyEvent, scopes: &[Scope]) -> Option<fn(&mut App)> {
        let has = |m| key.modifiers.contains(m);
        let (ctrl, alt, shift) = (has(M::CONTROL), has(M::ALT), has(M::SHIFT));
        let name = match key.code {
            K::Char(c) if ctrl => format!("Ctrl-{}", c.to_ascii_uppercase()),
            K::Char(c) if !alt => c.to_string(),
            K::Left if alt => "Alt-Left".into(),
            K::Right if alt => "Alt-Right".into(),
            K::Backspace if shift => "Shift-Bksp".into(),
            K::Tab => "Tab".into(),
            K::BackTab => "Shift-Tab".into(),
            K::Backspace => "Bksp".into(),
            _ => return None,
        };
        let a = ACTIONS
            .iter()
            .find(|a| self.of(a).split(' ').any(|k| k == name))?;
        a.run.filter(|_| scopes.contains(&a.scope))
    }
}

/// Where the letters of `q` appear in order in `s` (character indices), ignoring case, and a
/// score: a letter right after the last one or at a word start counts more than one after a gap,
/// and the query as a whole identifier (a label typed in full) beats a longer one it starts.
pub(super) fn fuzzy(q: &str, s: &str) -> Option<(i32, Vec<usize>)> {
    let mut want = q.chars().map(|c| c.to_ascii_lowercase()).peekable();
    let (mut score, mut hits, mut prev) = (0, Vec::new(), ' ');
    let mut whole = false;
    let id = |c: char| c.is_alphanumeric() || c == '_';
    for (i, c) in s.chars().enumerate() {
        if want.peek().is_none() {
            whole &= !id(c);
            break;
        }
        if want.peek() == Some(&c.to_ascii_lowercase()) {
            want.next();
            score += match () {
                _ if hits.last().is_some_and(|&h: &usize| h + 1 == i) => 8,
                _ if !prev.is_alphanumeric() => 6,
                _ => 1,
            };
            whole = match hits.last() {
                None => !id(prev),
                Some(&h) => whole && h + 1 == i,
            };
            hits.push(i);
        }
        prev = c;
    }
    (want.peek().is_none()).then_some((score + if whole { 10 } else { 0 }, hits))
}

/// Where the palette drawn at `area` lists its rows: below the query and a blank line, above
/// the hint.
fn palette_rows(area: Rect) -> Rect {
    let inner = area.inner(Margin::new(1, 1));
    Rect {
        y: inner.y + 2,
        height: inner.height.saturating_sub(3),
        ..inner
    }
}

/// A tree's open nodes, its selected node and its first row shown.
type Fold = (Vec<Vec<usize>>, Vec<usize>, usize);

/// What a previewed row may change, as it was when the palette opened.
pub(super) struct Snapshot {
    focus: B,
    txt: Viewer,
    problems: bool,
    nodes: (NodeView, Filters),
    /// The Tree, Kind and Board views' folds, and the tree path the outline last showed.
    trees: [Fold; 3],
    synced: Vec<usize>,
    /// The row previewed now, by name and description.
    shown: Option<String>,
}

impl Snapshot {
    fn of(a: &App) -> Self {
        let fold = |t: &TreeState<usize>| {
            let open = t.opened().iter().cloned().collect();
            (open, t.selected().to_vec(), t.get_offset())
        };
        Self {
            focus: a.focus,
            txt: a.txt.clone(),
            problems: a.problems.open,
            nodes: (a.nodes.view, a.nodes.filters),
            trees: [&a.tree, &a.nodes.kind, &a.nodes.board].map(fold),
            synced: a.nodes.synced.clone(),
            shown: None,
        }
    }

    fn restore(&self, a: &mut App) {
        (a.focus, a.problems.open) = (self.focus, self.problems);
        a.txt = self.txt.clone();
        (a.nodes.view, a.nodes.filters) = self.nodes;
        a.nodes.synced = self.synced.clone();
        let trees = [&mut a.tree, &mut a.nodes.kind, &mut a.nodes.board];
        for (t, (open, sel, top)) in trees.into_iter().zip(&self.trees) {
            t.close_all();
            for o in open {
                t.open(o.clone());
            }
            // Selecting brings the node into view on the next frame, so only when it changed.
            if t.selected() != sel {
                t.select(sel.clone());
            }
            t.scroll_up(usize::MAX);
            t.scroll_down(*top);
        }
    }
}

/// A palette row: an action, or a node to go to.
pub(super) struct Item {
    pub name: String,
    about: String,
    key: String,
    hits: Vec<usize>,
    run: Run,
    live: bool,
}

enum Run {
    Action(fn(&mut App)),
    Node(String),
}

impl App {
    /// The actions that match `q`, and once something is typed the nodes whose label, name or
    /// path match, best first; ties keep the table order, actions before nodes.
    pub(super) fn palette_items(&self, q: &str) -> Vec<Item> {
        let mut out = Vec::new();
        for a in ACTIONS {
            if let (Some(run), Some((s, hits))) = (a.run, fuzzy(q, a.name)) {
                let (name, about) = (a.name.into(), a.about.into());
                let (key, run, live) = (self.cfg.keys.of(a).into(), Run::Action(run), a.live);
                out.push((
                    s,
                    Item {
                        name,
                        about,
                        key,
                        hits,
                        run,
                        live,
                    },
                ));
            }
        }
        for n in self.p.merged.walk().filter(|_| !q.is_empty()) {
            let name = title(n);
            let m = fuzzy(q, &name).or_else(|| Some((fuzzy(q, &n.path)?.0 - 10, Vec::new())));
            if let Some((s, hits)) = m {
                let (about, run) = (n.path.clone(), Run::Node(n.path.clone()));
                out.push((
                    s,
                    Item {
                        name,
                        about,
                        key: "node".into(),
                        hits,
                        run,
                        live: true,
                    },
                ));
            }
        }
        out.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
        out.into_iter().map(|(_, i)| i).collect()
    }

    /// The next built-in colour palette, in use at once and saved as the default.
    pub(super) fn next_palette(&mut self) {
        let p = super::next(&Palette::ALL, self.cfg.colors.palette);
        let saved = self.cfg.save_palette(p);
        self.status = match (saved, &self.cfg.path) {
            (Ok(()), Some(f)) => {
                format!(
                    "palette {}, saved as default in {}",
                    p.name(),
                    dtective::slashed(f)
                )
            }
            (Ok(()), None) => format!("palette {}", p.name()),
            (Err(e), _) => format!("palette {}, not saved: {e:#}", p.name()),
        };
        // The Sources block holds its colours.
        let (row, top) = (self.txt.row(), self.txt.top);
        self.goto_selected();
        self.txt.jump(row);
        self.txt.top = top;
    }

    /// Ctrl-P or `:`: the palette, over the view as it is now.
    pub(super) fn palette(&mut self) {
        self.before = Some(Snapshot::of(self));
        self.popup = Popup::Palette(String::new(), 0);
    }

    /// The view put back as it was when the palette opened, and the palette closed.
    pub(super) fn close_palette(&mut self) {
        if let Some(s) = self.before.take() {
            s.restore(self);
        }
        if let Popup::Palette(..) = self.popup {
            self.popup = Popup::None;
        }
    }

    /// Typing filters, ↑↓ pick, Enter runs the picked row, Esc or Ctrl-P closes. The picked row,
    /// when it only changes the view, is shown behind the palette until it closes.
    pub(super) fn palette_key(&mut self, key: KeyEvent) {
        let Popup::Palette(q, sel) = &self.popup else {
            return;
        };
        let (mut q, mut sel) = (q.clone(), *sel);
        let items = self.palette_items(&q);
        let ctrl = key.modifiers.contains(M::CONTROL);
        match key.code {
            K::Up => sel = sel.saturating_sub(1),
            K::Down => sel = (sel + 1).min(items.len().saturating_sub(1)),
            K::Backspace => (_, sel) = (q.pop(), 0),
            K::Char(c) if !ctrl => (q, sel) = (format!("{q}{c}"), 0),
            K::Enter => {
                // Run from the view the palette opened on, so a node jump is recorded from there.
                self.close_palette();
                let Some(item) = items.into_iter().nth(sel) else {
                    return self.status = "nothing matches".into();
                };
                match item.run {
                    Run::Action(run) => run(self),
                    Run::Node(path) => self.follow(&path),
                }
                return;
            }
            K::Esc | K::Char('p') => return self.close_palette(),
            _ => {}
        }
        self.palette_pick(q, sel);
    }

    /// The wheel moves the pick, a click picks a row.
    pub(super) fn palette_mouse(&mut self, m: MouseEvent) {
        let Popup::Palette(q, sel) = &self.popup else {
            return;
        };
        let (q, sel) = (q.clone(), *sel);
        let n = self.palette_items(&q).len();
        let list = palette_rows(self.popup_at);
        let sel = match m.kind {
            Mk::ScrollUp => sel.saturating_sub(1),
            Mk::ScrollDown => (sel + 1).min(n.saturating_sub(1)),
            Mk::Down(MouseButton::Left) if list.contains(Position::new(m.column, m.row)) => {
                let top = (sel + 1).saturating_sub(usize::from(list.height));
                let i = top + usize::from(m.row - list.y);
                if i >= n {
                    return;
                }
                i
            }
            _ => return,
        };
        self.palette_pick(q, sel);
    }

    /// Row `sel` of the palette for `q` picked: the view put back, then the row run on it when
    /// it only changes the view; a node is gone to without recording the jump.
    pub(super) fn palette_pick(&mut self, q: String, sel: usize) {
        let item = self.palette_items(&q).into_iter().nth(sel);
        let item = item.filter(|i| i.live).map(|i| (i.name, i.about, i.run));
        let shown = item
            .as_ref()
            .map(|(name, about, _)| format!("{name} {about}"));
        if let Some(mut s) = self.before.take() {
            if s.shown != shown {
                s.restore(self);
                match item.map(|i| i.2) {
                    Some(Run::Action(run)) => run(self),
                    Some(Run::Node(path)) => drop(self.go(&path)),
                    None => {}
                }
                s.shown = shown;
            }
            self.before = Some(s);
        }
        self.popup = Popup::Palette(q, sel);
    }

    pub(super) fn draw_palette(&self, f: &mut Frame, body: Rect, q: &str, sel: usize) -> Rect {
        let area = body.centered(
            C::Length(body.width.saturating_sub(4).min(110)),
            C::Length(body.height.saturating_sub(2).min(26)),
        );
        f.render_widget(Clear, area);
        let c = &self.cfg.colors;
        let keys = self
            .cfg
            .keys
            .named("Commands")
            .collect::<Vec<_>>()
            .join(" or ");
        let title = format!(
            " Commands{}{keys} ",
            if keys.is_empty() { "" } else { " · " }
        );
        let block = frame(c, title.into(), true);
        let inner = block.inner(area);
        f.render_widget(block, area);
        let items = self.palette_items(q);
        let rows = usize::from(palette_rows(area).height);
        let sel = sel.min(items.len().saturating_sub(1));
        let iw = usize::from(inner.width);
        let (nw, kw) = (40.min(iw / 2), self.cfg.keys.width());
        let aw = iw.saturating_sub(nw + kw + 3);
        let mut lines = vec![
            Line::from(vec!["> ".fg(c.accent), format!("{q}▏").into()]),
            Line::default(),
        ];
        let shown = items
            .iter()
            .enumerate()
            .skip((sel + 1).saturating_sub(rows));
        for (i, it) in shown.take(rows) {
            let name = fit(&it.name, nw);
            let mut spans = vec![Span::raw(" ")];
            for (j, ch) in name.chars().enumerate() {
                let ch = Span::raw(ch.to_string());
                spans.push(if it.hits.contains(&j) {
                    ch.fg(c.accent).bold()
                } else {
                    ch
                });
            }
            spans.push(" ".repeat(nw + 1 - chars(&name)).into());
            let about = fit(&it.about, aw);
            spans.push(
                format!("{about}{}", " ".repeat(aw.saturating_sub(chars(&about)))).fg(c.muted),
            );
            spans.push(format!("{:>kw$} ", it.key).fg(c.accent));
            let line = Line::from(spans);
            lines.push(if i == sel { line.reversed() } else { line });
        }
        if items.is_empty() {
            lines.push(dim(c, " no action or node matches"));
        }
        f.render_widget(Paragraph::new(lines), inner);
        let hint = "type an action or a node · ↑↓ pick · Enter run · Esc close";
        let last = Rect {
            y: inner.bottom().saturating_sub(1),
            height: 1,
            ..inner
        };
        f.render_widget(dim(c, format!(" {hint}")), last);
        area
    }

    /// Every action by group, with its key or "palette", in two columns where they fit, else
    /// one; a description too long for its line wraps under itself.
    pub(super) fn draw_help(&self, f: &mut Frame, body: Rect, scroll: u16) -> Rect {
        let (c, kw) = (&self.cfg.colors, self.cfg.keys.width());
        let inner = body
            .centered_horizontally(help_width(body))
            .width
            .saturating_sub(2);
        let two = inner.saturating_sub(2) / 2 >= 68;
        let width = usize::from(if two { (inner - 2) / 2 } else { inner });
        let column = |groups: &[Group]| {
            let mut lines = Vec::new();
            for &g in groups {
                lines.push(Line::from(format!("{g:?}").bold()));
                for a in ACTIONS.iter().filter(|a| a.group == g) {
                    let key = match self.cfg.keys.of(a) {
                        "" => format!("{:<kw$}", "palette").fg(c.muted),
                        k => format!("{k:<kw$}").fg(c.accent).bold(),
                    };
                    let line = Line::from(vec![
                        " ".into(),
                        key,
                        format!("{:<23}", a.name).into(),
                        a.about.fg(c.muted),
                    ]);
                    lines.extend(super::wrap(line, width, Some(1 + kw + 23)));
                }
                lines.push(Line::default());
            }
            lines
        };
        let (mut left, mut right) = (column(&[Navigate]), column(&[View, Edit]));
        if !two {
            left.append(&mut right);
        } else {
            // The logo and the name in the room under the left column, as big as fits without
            // scrolling; the dot orange.
            let orange = |l: &'static str| {
                Line::from_iter(l.split(['[', ']']).enumerate().map(|(i, s)| match i % 2 {
                    1 => s.fg(ratatui::style::Color::Indexed(208)),
                    _ => s.bold(),
                }))
            };
            let version = env!("CARGO_PKG_VERSION");
            // The version in small pixel digits.
            let glyphs: Vec<_> = (version.chars())
                .filter_map(|ch| DIGITS.iter().find(|d| d.0 == ch).map(|d| d.1))
                .collect();
            let big = (0..3).map(|r| glyphs.iter().map(|g| g[r]).collect::<String>());
            let big: Vec<_> = big.map(|r| r.trim_end().to_string()).collect();
            let wide = LOGO.iter().map(|l| l.chars().count()).max().unwrap_or(0) < width;
            let rows = right.len().max(usize::from(body.height.saturating_sub(2)));
            let art: Vec<Line> = match wide && left.len() + LOGO.len() <= rows {
                // The version under the name, from its first column.
                true => (LOGO.iter().enumerate())
                    .map(|(i, l)| {
                        let mut line = orange(l);
                        if let Some(r) = i.checked_sub(NAME_AT.1).and_then(|r| big.get(r)) {
                            let used = l.replace(['[', ']'], "").chars().count();
                            let pad = " ".repeat(NAME_AT.0.saturating_sub(used));
                            line.spans.extend([pad.into(), r.clone().fg(c.muted)]);
                        }
                        line
                    })
                    .collect(),
                false => {
                    vec![Line::from_iter(orange("{{[●]}} ").spans.into_iter().chain(
                        [dtective::NAME.bold(), " ".into(), version.fg(c.muted)],
                    ))]
                }
            };
            // Down, in the middle of the room the column leaves; across, in the middle of the
            // column's text.
            let across = art.iter().map(Line::width).max().unwrap_or(0);
            let text = left.iter().map(Line::width).max().unwrap_or(0);
            let pad = " ".repeat(text.saturating_sub(across) / 2);
            let down = right.len().saturating_sub(left.len() + art.len()) / 2;
            left.extend(std::iter::repeat_n(Line::default(), down));
            left.extend(
                art.into_iter()
                    .map(|l| Line::from_iter([pad.clone().into()].into_iter().chain(l.spans))),
            );
        }
        let h = left.len().max(right.len()) as u16 + 2;
        let area = body.centered(help_width(body), C::Length(h.min(body.height)));
        f.render_widget(Clear, area);
        let run = self.cfg.keys.named("Commands").next();
        let run = run.map(|k| format!("{k} runs any action by name · "));
        let title = format!(" Help · {}↑↓ scroll · Esc close ", run.unwrap_or_default());
        let block = frame(c, title.into(), true);
        let [l, r] = match two {
            true => Layout::horizontal([C::Fill(1); 2])
                .spacing(2)
                .areas(block.inner(area)),
            false => [block.inner(area), Rect::default()],
        };
        f.render_widget(block, area);
        let (left, right) = (Paragraph::new(left), Paragraph::new(right));
        let max = super::max_scroll(&left, l).max(super::max_scroll(&right, r));
        self.popup_max.set(max);
        let scroll = scroll.min(max);
        f.render_widget(left.scroll((scroll, 0)), l);
        f.render_widget(right.scroll((scroll, 0)), r);
        area
    }

    pub(super) fn step_focus(&mut self, s: isize) {
        let at = self.areas.iter().position(|(b, _)| *b == self.focus);
        let n = self.areas.len().max(1) as isize;
        let i = (at.unwrap_or(0) as isize + s).rem_euclid(n) as usize;
        self.focus = self.areas.get(i).map_or(B::Nodes, |a| a.0);
    }

    /// `/`: find in the text when it has the focus, else filter the tree.
    pub(super) fn find(&mut self) {
        if self.focus == B::Sources {
            self.txt.search = Some(String::new());
        } else {
            self.focus = B::Nodes;
            self.start_filter();
        }
    }

    /// The list of every node by label, name and path; typing filters it.
    pub(super) fn node_list(&mut self) {
        let nodes = self.p.merged.walk();
        let nodes = nodes.map(|n| format!("{}  {}", title(n), n.path));
        self.popup = Popup::List(nodes.collect(), 0, String::new());
    }

    /// `+` in Nodes: every node with children open; the selected node stays in view.
    pub(super) fn expand_all(&mut self) {
        if self.nodes.view != NodeView::Tree {
            return self.fold_outline(true);
        }
        fn walk(nodes: &[Node], at: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
            for (i, n) in nodes.iter().enumerate() {
                at.push(i);
                if !n.children.is_empty() {
                    out.push(at.clone());
                    walk(&n.children, at, out);
                }
                at.pop();
            }
        }
        let mut open = Vec::new();
        walk(&self.p.merged.nodes, &mut Vec::new(), &mut open);
        for p in open {
            self.tree.open(p);
        }
        self.tree.scroll_selected_into_view();
    }

    /// `-` in Nodes: every node closed but the root and the parents of the selected one, which
    /// stays in view.
    pub(super) fn collapse_all(&mut self) {
        if self.nodes.view != NodeView::Tree {
            return self.fold_outline(false);
        }
        self.tree.close_all();
        self.tree.open(vec![0]);
        self.reveal(self.tree.selected().to_vec());
    }
}

/// `label: name`, the label alone when it only repeats the name, as Nodes shows it, else the
/// name.
fn title(n: &Node) -> String {
    match n.labels.first() {
        Some(l) if l.eq_ignore_ascii_case(&n.name) => l.clone(),
        Some(l) => format!("{l}: {}", n.name),
        None => n.name.clone(),
    }
}

/// The help's width: nearly the whole screen, but no wider than 160 columns.
fn help_width(body: Rect) -> C {
    C::Length((u32::from(body.width) * 98 / 100).min(160) as u16)
}

// logo start: docs/media/logo.py writes the braces of the logo here, the dot in brackets
const LOGO: &[&str] = &[
    " ▄▄▀▀          ▀▀▄▄        █  █                 █      ▀",
    " █   ▄▄▀▀  ▀▀▄▄   █     ▄▄▄█ ▀█▀▀  ▄▀▀▀▄ ▄▀▀▀▄ ▀█▀▀   ▀█   █   █ ▄▀▀▀▄",
    " █   █        █   █    █   █  █    █▀▀▀▀ █      █      █   ▀▄ ▄▀ █▀▀▀▀",
    "██  ██  [████]  ██  ██   ▀▄▄▄█  ▀▄▄  ▀▄▄▄▀ ▀▄▄▄▀  ▀▄▄   ▄█▄   ▀▄▀  ▀▄▄▄▀",
    " █   █        █   █",
    " █   ▀▀▄▄  ▄▄▀▀   █",
    " ▀▀▄▄          ▄▄▀▀",
];
/// The column the name starts at in LOGO, and the row under it, where the version goes.
const NAME_AT: (usize, usize) = (23, 4);
/// The version's characters in small pixel digits, a space after each.
const DIGITS: &[(char, [&str; 3])] = &[
    ('0', [" ▄  ", "█ █ ", "▀▄▀ "]),
    ('1', [" ▄  ", "▀█  ", "▄█▄ "]),
    ('2', ["▄▄  ", " ▄▀ ", "█▄▄ "]),
    ('3', ["▄▄  ", " ▄▀ ", "▄▄▀ "]),
    ('4', ["▄ ▄ ", "█▄█ ", "  █ "]),
    ('5', ["▄▄▄ ", "█▄  ", "▄▄▀ "]),
    ('6', [" ▄▄ ", "█▄  ", "▀▄▀ "]),
    ('7', ["▄▄▄ ", " ▄▀ ", " █  "]),
    ('8', [" ▄  ", "▀▄▀ ", "▀▄▀ "]),
    ('9', [" ▄  ", "▀▄█ ", "▄▄▀ "]),
    ('.', ["  ", "  ", "▄ "]),
];
// logo end

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{Event, KeyCode as K, KeyEvent, KeyModifiers as M};
    use ratatui::layout::Rect;

    use super::super::tests::{area, command as run, draw, has, key, press, text, uart4};
    use super::*;

    /// Everything a preview may change, and the history, as text to compare.
    fn state(a: &App) -> String {
        let mut open: Vec<_> = a.tree.opened().iter().cloned().collect();
        open.sort();
        let t = &a.tree;
        let outline = [&a.nodes.kind, &a.nodes.board].map(|t| {
            let mut open: Vec<_> = t.opened().iter().cloned().collect();
            open.sort();
            (open, t.selected().to_vec())
        });
        format!(
            "{:?} text {} row {} top {} \
             problems {} nodes {:?} {:?} tree {open:?} {:?} {} history {:?} \
             outline {outline:?} {:?}",
            a.focus,
            a.txt.text().len(),
            a.txt.row(),
            a.txt.top,
            a.problems.open,
            a.nodes.view,
            a.nodes.filters,
            t.selected(),
            t.get_offset(),
            a.history,
            a.nodes.synced,
        )
    }

    fn open(app: &mut App, q: &str) {
        key(app, K::Char('p'), M::CONTROL);
        q.chars().for_each(|c| press(app, K::Char(c)));
    }

    /// Save screen as writes the screen as drawn into a new file each time, named by the
    /// selected node, and the status line names it; a file it cannot write leaves a note.
    #[test]
    fn save_the_screen() {
        let name = format!("{}-screen-{}", dtective::NAME, std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = uart4();
        let saves = [
            ("as svg", "uart4.svg"),
            ("as svg", "uart4-1.svg"),
            ("as html", "uart4.html"),
        ];
        for (q, file) in saves {
            open(&mut app, &format!("save screen {q}"));
            press(&mut app, K::Enter);
            let (stem, to) = app.save.take().expect("a save");
            app.save = Some((dir.join(stem), to));
            draw(&mut app, 120, 40);
            let file = dir.join(format!("{}-{file}", dtective::NAME));
            assert_eq!(
                app.status,
                format!("saved {}", file.display().to_string().replace('\\', "/"))
            );
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(text.starts_with(["<svg", "<!DOCTYPE html>"][usize::from(to == Format::Html)]));
            has(&text, &["uart4", "current-speed"]);
        }
        app.save = Some((dir.join("none/x"), Format::Svg));
        draw(&mut app, 120, 40);
        assert!(app.status.starts_with("cannot save "), "{}", app.status);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn mouse(app: &mut App, kind: Mk, column: u16, row: u16) {
        let modifiers = M::NONE;
        app.handle(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }));
    }

    /// Each view action shows behind the palette while picked; Esc or Ctrl-P puts every field
    /// back, Enter keeps it.
    #[test]
    fn preview_shows_the_picked_view_and_esc_puts_it_back() {
        let mut app = uart4();
        draw(&mut app, 160, 45);
        let mut before = state(&app);
        let queries = [
            "problems",
            "expand all",
            // Only folds once the tree is open.
            "Collapse all",
        ];
        for q in queries {
            if q == "Collapse all" {
                run(&mut app, "expand all");
                draw(&mut app, 160, 45);
                before = state(&app);
            }
            for (close, m) in [(K::Esc, M::NONE), (K::Char('p'), M::CONTROL)] {
                open(&mut app, q);
                draw(&mut app, 160, 45);
                assert!(matches!(app.popup, Popup::Palette(..)), "{q}");
                assert_ne!(state(&app), before, "{q} shows nothing");
                key(&mut app, close, m);
                assert!(matches!(app.popup, Popup::None), "{q}");
                assert_eq!(state(&app), before, "{q} closed with {close:?}");
            }
        }
        run(&mut app, "problems");
        assert!(app.problems.open && matches!(app.popup, Popup::None));
        // The Kind view's folds too.
        app.set_view(NodeView::Kind);
        draw(&mut app, 160, 45);
        let before = state(&app);
        for q in ["coll", "exp"] {
            open(&mut app, q);
            draw(&mut app, 160, 45);
            press(&mut app, K::Esc);
            draw(&mut app, 160, 45);
            assert_eq!(state(&app), before, "{q} in the Kind view");
        }
    }

    /// ↑↓, the wheel and a click move the preview along the rows; Esc goes back to the start.
    #[test]
    fn moving_the_pick_previews_each_row_then_esc_restores() {
        let mut app = uart4();
        draw(&mut app, 160, 45);
        let before = state(&app);
        let parents = app
            .p
            .merged
            .walk()
            .filter(|n| !n.children.is_empty())
            .count();
        let all = |app: &App| app.tree.opened().len() == parents;
        open(&mut app, "e all");
        assert!(!all(&app), "Collapse all");
        mouse(&mut app, Mk::ScrollDown, 0, 0);
        assert!(all(&app), "Expand all");
        draw(&mut app, 160, 45);
        let rows = palette_rows(app.popup_at);
        mouse(&mut app, Mk::Down(MouseButton::Left), rows.x + 2, rows.y);
        assert!(!all(&app), "the first row");
        press(&mut app, K::Down);
        assert!(all(&app));
        press(&mut app, K::Up);
        assert!(!all(&app));
        press(&mut app, K::Esc);
        assert_eq!(state(&app), before);
    }

    /// Picking an action that does more than change the view does not run it.
    #[test]
    fn side_effects_wait_for_enter() {
        let mut app = uart4();
        run(&mut app, "uart7");
        draw(&mut app, 160, 45);
        let before = state(&app);
        let queries = ["quit", "help", "go to node", "back", "commands", "reload"];
        for q in queries {
            open(&mut app, q);
            assert!(matches!(app.popup, Popup::Palette(..)), "{q}");
            assert!(!app.quit, "{q}");
            assert_eq!(state(&app), before, "{q}");
            press(&mut app, K::Esc);
        }
        open(&mut app, "back");
        press(&mut app, K::Enter);
        assert_eq!(app.selected().unwrap().labels, ["uart4"]);
    }

    /// A node match is gone to while picked, unrecorded; Esc returns to the node and the scroll,
    /// Enter records one jump.
    #[test]
    fn node_preview_then_esc_returns_and_history_stays() {
        let mut app = uart4();
        draw(&mut app, 160, 45);
        let before = state(&app);
        open(&mut app, "uart7");
        assert_eq!(app.selected().unwrap().labels, ["uart7"]);
        press(&mut app, K::Down);
        press(&mut app, K::Up);
        draw(&mut app, 160, 45);
        assert!(app.history.is_empty());
        press(&mut app, K::Esc);
        assert_eq!(state(&app), before);
        assert_eq!(app.selected().unwrap().labels, ["uart4"]);
        open(&mut app, "uart7");
        press(&mut app, K::Enter);
        assert_eq!(app.selected().unwrap().labels, ["uart7"]);
        assert_eq!(app.history[0].node, "/soc/serial@40010000");
    }

    /// `+` in Nodes opens every parent; `-` closes all but the selected node's way; elsewhere
    /// neither key runs.
    #[test]
    fn expand_and_collapse_all() {
        let mut app = uart4();
        app.focus = B::Nodes;
        press(&mut app, K::Char('+'));
        let parents = app
            .p
            .merged
            .walk()
            .filter(|n| !n.children.is_empty())
            .count();
        assert_eq!(app.tree.opened().len(), parents);
        press(&mut app, K::Char('-'));
        let sel = app.tree.selected().to_vec();
        assert_eq!(app.selected().unwrap().labels, ["uart4"]);
        assert_eq!(app.tree.opened().len(), sel.len() - 1);
        let buf = draw(&mut app, 160, 45);
        assert!(text(&buf, area(&app, B::Nodes)).contains("uart4: serial@40010000"));
        app.focus = B::Sources;
        press(&mut app, K::Char('+'));
        assert_eq!(app.tree.opened().len(), sel.len() - 1);
    }

    /// Every action with a run is the palette's first row for its own name, and no key is
    /// claimed twice.
    #[test]
    fn every_action_is_in_the_palette_and_keys_are_unique() {
        let app = uart4();
        let action_for = |k, s: &[Scope]| app.cfg.keys.action_for(k, s);
        let footer = |nodes| app.cfg.keys.footer(nodes, false);
        for a in ACTIONS.iter().filter(|a| a.run.is_some()) {
            let items = app.palette_items(a.name);
            assert_eq!(items.first().map(|i| i.name.as_str()), Some(a.name));
        }
        for n in ["Next view", "Okay only", "Devices only", "Problems only"] {
            assert_eq!(app.palette_items(n)[0].name, n, "{n} runs from the palette");
        }
        let mut keys: Vec<&str> = ACTIONS.iter().flat_map(|a| a.key.split(' ')).collect();
        keys.retain(|k| !k.is_empty());
        let n = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), n, "a key is claimed twice");
        for k in [
            K::Char('e'),
            K::Char('p'),
            K::Char('?'),
            K::Char('/'),
            K::Char(':'),
        ] {
            assert!(action_for(KeyEvent::from(k), &[Any]).is_some(), "{k:?}");
        }
        // The Nodes block's own, which run only there.
        let nodes = ['+', '-', 'd', 'v', 'o', '!'].map(|c| KeyEvent::from(K::Char(c)));
        for k in nodes {
            assert!(
                action_for(k, &[Any, Always]).is_none(),
                "{k:?} outside Nodes"
            );
            assert!(
                action_for(k, &[Any, Always, Nodes]).is_some(),
                "{k:?} in Nodes"
            );
        }
        for c in ['m', 't', 'l', 'M'] {
            let k = KeyEvent::from(K::Char(c));
            let all = [Any, Always, Nodes];
            assert!(
                action_for(k, &all).is_none(),
                "{k:?} is no direct key any more"
            );
        }
        // Only Quit runs over popups and typed text.
        for k in [K::Char('q'), K::Char('c')] {
            assert!(action_for(KeyEvent::new(k, M::CONTROL), &[Always]).is_some());
        }
        let ctrl_p = KeyEvent::new(K::Char('p'), M::CONTROL);
        assert!(action_for(ctrl_p, &[Always]).is_none());
        let names = |nodes| {
            footer(nodes)
                .into_iter()
                .map(|(k, _)| k)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(false), ["↑↓←→", "Enter", "Esc", "/", "?", "Ctrl-P"]);
        assert_eq!(
            names(true),
            ["↑↓←→", "Enter", "Esc", "/", "v", "o", "?", "Ctrl-P"]
        );
    }

    fn keys(text: &str) -> Result<Keys, String> {
        let c: Result<crate::tui::config::Config, _> = toml::from_str(text);
        c.map(|c| c.keys).map_err(|e| e.to_string())
    }

    /// Keys as the help prints them, case ignored but in a lone character, one or a list; a
    /// bad key, an unknown action, a block's own action and a key claimed twice are errors.
    #[test]
    fn keys_table_parses() {
        let k =
            keys("[keys]\nFIND = \"F ctrl-f\"\n\"open in editor\" = [\"alt-LEFT\"]\nback = []\n");
        let k = k.unwrap();
        let find = ACTIONS.iter().find(|a| a.name == "Find").unwrap();
        assert_eq!(k.of(find), "F Ctrl-F");
        assert_eq!(k.named("Open in editor").collect::<Vec<_>>(), ["Alt-Left"]);
        // Alt-Left was Back's, which gave it up.
        assert_eq!(k.named("Back").count(), 0);
        assert_eq!(
            k.named("Quit").collect::<Vec<_>>(),
            ["q", "Ctrl-Q", "Ctrl-C"]
        );
        for (text, msg) in [
            ("[keys]\nfind = \"Enter\"\n", "\"Enter\" is no key"),
            ("[keys]\nfind = [\"ctrl-\"]\n", "\"ctrl-\" is no key"),
            ("[keys]\nfind = \"ff\"\n", "\"ff\" is no key"),
            ("[keys]\nfind = 1\n", "find: a key or a list of keys"),
            ("[keys]\nfnid = \"x\"\n", "no action is named \"fnid\""),
            ("[keys]\nmove = \"x\"\n", "Move belongs to each block"),
            (
                "[keys]\nfind = \"f\"\n",
                "f is the key of both Find and Fix",
            ),
            (
                "[keys]\nfind = \"/ /\"\n",
                "/ is the key of both Find and Find",
            ),
            ("\n[keys]\n\"open in editor\" = \"Shift-Tab\"\n", "line 2"),
        ] {
            let e = keys(text).unwrap_err();
            assert!(e.contains(msg), "{text}: {e}");
        }
    }

    /// A rebound key runs its action and the old one no longer does; the help, the footer and
    /// the palette show the new keys.
    #[test]
    fn rebound_keys_run_and_show() {
        let mut app = uart4();
        app.cfg.keys = keys("[keys]\nfind = [\"F\", \"Ctrl-F\"]\nhelp = \"h\"\n").unwrap();
        app.focus = B::Nodes;
        press(&mut app, K::Char('/'));
        assert!(app.filter.is_none(), "/ is no key any more");
        key(&mut app, K::Char('f'), M::CONTROL);
        assert!(app.filter.is_some(), "Ctrl-F finds");
        press(&mut app, K::Esc);
        press(&mut app, K::Char('h'));
        assert!(matches!(app.popup, Popup::Help(_)));
        let all = text(&draw(&mut app, 160, 45), Rect::new(0, 0, 160, 45));
        has(&all, &["F Ctrl-F", "h    ", "Help · Ctrl-P runs"]);
        press(&mut app, K::Esc);
        let foot = text(&draw(&mut app, 160, 45), Rect::new(0, 44, 160, 1));
        has(&foot, &["F find", "h help"]);
        open(&mut app, "find");
        has(
            &text(&draw(&mut app, 160, 45), Rect::new(0, 0, 160, 45)),
            &["F Ctrl-F "],
        );
    }

    #[test]
    fn fuzzy_matches_letters_in_order() {
        assert_eq!(fuzzy("rel", "Reload"), Some((22, vec![0, 1, 2])));
        assert_eq!(fuzzy("", "Reload"), Some((0, vec![])));
        assert_eq!(fuzzy("rx", "Reload"), None);
        let (word, _) = fuzzy("pn", "Previous node").unwrap();
        let (gap, _) = fuzzy("pn", "Open").unwrap();
        assert!(word > gap);
        let app = uart4();
        let names = |q| {
            app.palette_items(q)
                .into_iter()
                .map(|i| i.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("e all")[..2], ["Collapse all", "Expand all"]);
        // A label or a path lists nodes too.
        assert_eq!(names("uart4")[0], "uart4: serial@40010000");
        assert!(names("/soc/serial@40018000").contains(&"uart7: serial@40018000".into()));
    }

    /// nRF54H20: a label typed in full ranks before the longer labels it starts.
    #[test]
    fn whole_label_first() {
        let ws = super::super::tests::workspace();
        let Some(dts) = ws.map(|w| {
            w.join(dtective::build_dir("big/nrf54h20dk-all"))
                .join("zephyr/zephyr.dts")
        }) else {
            return;
        };
        if !dts.exists() {
            return eprintln!("skipped: no {}", dts.display());
        }
        let app = App::open(&dts, None, crate::tui::config::Config::default()).unwrap();
        let first = |q| app.palette_items(q).swap_remove(0).name;
        assert_eq!(first("uart136"), "uart136: uart@9d5000");
        assert_eq!(first("cpusec_cpuapp_ipc"), "cpusec_cpuapp_ipc: ipc-1-2");
    }

    /// Ctrl-P, a query and Enter run the best match; `:` opens it too; Esc closes it.
    #[test]
    fn palette_runs_an_action_or_goes_to_a_node() {
        let mut app = uart4();
        run(&mut app, "problems");
        assert!(matches!(app.popup, Popup::None) && app.problems.open);
        run(&mut app, "problems");
        run(&mut app, "uart7");
        assert_eq!(app.selected().unwrap().labels, ["uart7"]);
        press(&mut app, K::Backspace);
        assert_eq!(app.selected().unwrap().labels, ["uart4"]);
        press(&mut app, K::Char(':'));
        "rel".chars().for_each(|c| press(&mut app, K::Char(c)));
        let buf = draw(&mut app, 160, 45);
        has(
            &text(&buf, buf.area),
            &["Commands · Ctrl-P or :", "> rel▏", "Reload"],
        );
        press(&mut app, K::Down);
        press(&mut app, K::Esc);
        assert!(matches!(app.popup, Popup::None));
    }

    /// `?` lists every action under its group with its key or "palette"; any other key closes.
    #[test]
    fn help_lists_every_action() {
        let mut app = uart4();
        press(&mut app, K::Char('?'));
        let buf = draw(&mut app, 160, 45);
        let all = text(&buf, Rect::new(0, 0, 160, 45));
        has(&all, &["Navigate", "View", "Edit", "palette"]);
        for a in ACTIONS {
            has(&all, &[a.name]);
        }
        press(&mut app, K::Esc);
        assert!(matches!(app.popup, Popup::None));
        let foot = text(&draw(&mut app, 120, 40), Rect::new(0, 39, 120, 1));
        has(
            &foot,
            &[
                "↑↓←→ move",
                "Enter open",
                "Esc close",
                "/ find",
                "? help",
                "Ctrl-P commands",
            ],
        );
    }

    #[test]
    fn a_label_that_repeats_the_name_shows_once() {
        let node = |label: &str, name: &str| Node {
            labels: vec![label.into()],
            name: name.into(),
            ..Node::default()
        };
        assert_eq!(
            title(&node("uart136_default", "uart136_default")),
            "uart136_default"
        );
        assert_eq!(
            title(&node("uart4", "serial@40010000")),
            "uart4: serial@40010000"
        );
    }

    #[test]
    fn help_and_footer_fit_narrow_screens() {
        let mut app = uart4();
        let foot = text(&draw(&mut app, 60, 30), Rect::new(0, 29, 60, 1));
        assert!(foot.trim_end().ends_with("? help"), "{foot}");
        press(&mut app, K::Char('?'));
        let all = text(&draw(&mut app, 80, 60), Rect::new(0, 0, 80, 60));
        has(
            &all,
            &["Kconfig: full entries", "each symbol's whole entry"],
        );
        press(&mut app, K::Esc);
        open(&mut app, "");
        draw(&mut app, 50, 20);
        draw(&mut app, 20, 8);
    }
}
