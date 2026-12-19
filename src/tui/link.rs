//! Links: node paths, `&label` references and labels shown anywhere are drawn underlined and lead
//! to their node. Blocks pass their lines through `link_lines`; after each frame `scan` reads the
//! words back from the screen into `App::links`, which a mouse click hit-tests: an underlined word
//! leads to its node or a Kconfig symbol's line, a `file:line` place opens the editor there, and
//! `find` adds each macro drawn, which a click copies. The word under the mouse pointer that a
//! click acts on is drawn as a link while the pointer is on it. Every jump records the view it
//! leaves, so that Backspace or Alt-Left goes back and Alt-Right forward.

use std::path::{Path, PathBuf};

use crate::tui::config::{Filters, NodeView};
use dtective::binding;
use dtective::project::Context;
use dtective::source::Doc;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::kconfig::kconfig_files;
use super::{App, B, INFO, Popup};

/// How many views back, and forward, the history keeps.
const HISTORY: usize = 100;

/// A view left by a jump: the selected node, the focused block, the Sources cursor row and first
/// row, each block's scroll, the Files and link picks, and the Nodes view with its filters and
/// its selected row in the Kind or Board view.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct View {
    pub(super) node: String,
    focus: B,
    text: (usize, usize),
    scroll: [u16; 6],
    files: usize,
    pick: (String, usize),
    nodes: (NodeView, Filters),
    row: Vec<usize>,
}

/// `v` added to `list` unless it is the last one there; past `HISTORY` the oldest goes.
fn push(list: &mut Vec<View>, v: View) {
    if list.last() != Some(&v) {
        list.push(v);
    }
    let n = list.len().saturating_sub(HISTORY);
    list.drain(..n);
}

/// A line of a block that opens a file in the editor: the line's index, the file, the 1-based
/// line in it.
pub(super) type Open = (usize, PathBuf, usize);

/// A link of a block that ↑↓ stop on: the line, where it is drawn there, what it does.
pub(super) type Stop = (usize, Target, Rect);

/// Where a picked line or a clicked word leads: a node, a file and line to open, or text to copy.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Target {
    Node(String),
    File(PathBuf, usize),
    Copy(String),
}

/// `files`, each opened at its first line and named by its path alone.
fn files_of(files: Vec<PathBuf>) -> Vec<(String, PathBuf, usize)> {
    files.into_iter().map(|f| (String::new(), f, 1)).collect()
}

/// Characters around a word that are not part of a link, as in `(&uart4;` or `crc.`.
fn edge(c: char) -> bool {
    c.is_whitespace() || "\"'`(),;:.<>[]‹›".contains(c)
}

/// The path of the node `word` names: `&label`, `&{/path}`, `/path` or a bare label.
pub(super) fn target(doc: &Doc, word: &str) -> Option<String> {
    let w = word.trim_matches(edge);
    let r = match w.strip_prefix('&') {
        Some(r) => r
            .strip_prefix('{')
            .and_then(|r| r.strip_suffix('}'))
            .unwrap_or(r),
        None => w,
    };
    let mut c = r.chars();
    let label = c
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && c.all(|c| c.is_ascii_alphanumeric() || c == '_');
    let path = r.len() > 1 && r.starts_with('/');
    let n = (label || path).then(|| binding::target(doc, r)).flatten();
    n.map(|n| n.path.clone())
}

/// A word on a line, where it is drawn, and its style.
type Run = (Rect, String, Style);

/// The text of link `rows[y][i]`, joined with the pieces of it that wrap put on the lines before
/// and after it.
fn joined(rows: &[Vec<Run>], y: usize, i: usize) -> String {
    let style = rows[y][i].2;
    let same = |r: &Run| r.2.fg == style.fg && r.2.add_modifier.contains(Modifier::UNDERLINED);
    let mut text = rows[y][i].1.clone();
    let (mut a, mut j) = (y, i);
    while j == 0 && a > 0 && rows[a - 1].last().is_some_and(same) {
        a -= 1;
        j = rows[a].len() - 1;
        text.insert_str(0, &rows[a][j].1);
    }
    let (mut b, mut j) = (y, i);
    while j + 1 == rows[b].len() && rows.get(b + 1).and_then(|r| r.first()).is_some_and(same) {
        b += 1;
        j = 0;
        text.push_str(&rows[b][0].1);
    }
    text
}

/// The first of `text` joined with the rest of its link, or `text` alone, that `to` resolves.
fn resolve<T>(rows: &[Vec<Run>], y: usize, i: usize, to: impl Fn(&str) -> Option<T>) -> Option<T> {
    to(&joined(rows, y, i)).or_else(|| to(&rows[y][i].1))
}

/// The links drawn in `area`: every word `to` resolves, told whether it is underlined; an
/// underlined word joined with the pieces wrap broke off it.
pub(super) fn scan(
    buf: &Buffer,
    area: Rect,
    to: impl Fn(&str, bool) -> Option<Target>,
) -> Vec<(Rect, Target)> {
    let row = |y| {
        let mut runs = Vec::new();
        let mut x = area.left();
        while x < area.right() {
            let style = buf[(x, y)].style();
            let word = |x| !buf[(x, y)].symbol().trim().is_empty() && buf[(x, y)].style() == style;
            if !word(x) {
                x += 1;
                continue;
            }
            let (start, mut text) = (x, String::new());
            while x < area.right() && word(x) {
                text.push_str(buf[(x, y)].symbol());
                x += 1;
            }
            runs.push((Rect::new(start, y, x - start, 1), text, style));
        }
        runs
    };
    let rows: Vec<Vec<Run>> = (area.top()..area.bottom()).map(row).collect();
    let mut out = Vec::new();
    for (y, runs) in rows.iter().enumerate() {
        for (i, (r, text, style)) in runs.iter().enumerate() {
            let t = match style.add_modifier.contains(Modifier::UNDERLINED) {
                true => resolve(&rows, y, i, |w| to(w, true)),
                false => {
                    let w = text.trim_start_matches(['(', '"', '\'']);
                    to(
                        w.trim_end_matches([')', '"', '\'', ',', ';', '.', ':']),
                        false,
                    )
                }
            };
            out.extend(t.map(|t| (*r, t)));
        }
    }
    out
}

/// Where each of `texts` is drawn whole on a row of `area`, never inside a longer one or a word.
pub(super) fn find(buf: &Buffer, area: Rect, texts: &[String]) -> Vec<(Rect, Target)> {
    let mut texts: Vec<&String> = texts.iter().filter(|t| !t.is_empty()).collect();
    texts.sort_by_key(|t| std::cmp::Reverse(t.len()));
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mut out = Vec::new();
    for y in area.top()..area.bottom() {
        // The row's text, and the column each cell's text starts at.
        let (mut row, mut at) = (String::new(), Vec::new());
        for x in area.left()..area.right() {
            at.push((row.len(), x));
            row.push_str(buf[(x, y)].symbol());
        }
        let x = |i: usize| at.iter().find(|a| a.0 >= i).map_or(area.right(), |a| a.1);
        let mut taken: Vec<std::ops::Range<usize>> = Vec::new();
        for t in &texts {
            for (i, _) in row.match_indices(t.as_str()) {
                let end = i + t.len();
                let inside = word(row[..i].chars().last()) || word(row[end..].chars().next());
                if inside || taken.iter().any(|r| r.start < end && i < r.end) {
                    continue;
                }
                taken.push(i..end);
                let r = Rect::new(x(i), y, x(end) - x(i), 1);
                out.push((r, Target::Copy(t.to_string())));
            }
        }
    }
    out
}

impl App {
    /// `lines` with every word that names a node a link: underlined, in the node's colour.
    pub(super) fn link_lines(&self, lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
        lines.into_iter().map(|l| self.link_line(l)).collect()
    }

    pub(super) fn link_line(&self, mut line: Line<'static>) -> Line<'static> {
        let mut out = Vec::new();
        for s in std::mem::take(&mut line.spans) {
            let (text, mut at, mut i) = (s.content.as_ref(), 0, 0);
            for piece in text.split_inclusive(char::is_whitespace) {
                let core = piece.trim_matches(edge);
                let start = i + piece.len() - piece.trim_start_matches(edge).len();
                i += piece.len();
                let Some(path) = target(&self.p.merged, core).filter(|_| !core.is_empty()) else {
                    continue;
                };
                if start > at {
                    out.push(Span::styled(text[at..start].to_string(), s.style));
                }
                let link = s.style.fg(super::hue(&self.cfg.colors, &self.p, &path));
                let link = link.underlined();
                out.push(Span::styled(core.to_string(), link));
                at = start + core.len();
            }
            match at {
                0 => out.push(s),
                _ if at < text.len() => out.push(Span::styled(text[at..].to_string(), s.style)),
                _ => {}
            }
        }
        line.spans = out;
        line
    }

    /// Select the node at `path`, recording the view left.
    pub(super) fn follow(&mut self, path: &str) {
        if self.p.merged.find_path(path).is_none() {
            return self.status = format!("{path}: not in the merged tree");
        }
        self.remember();
        self.go(path);
        self.status = format!("went to {path}");
    }

    /// Before a jump: the view left kept for back, and the views ahead of it dropped.
    pub(super) fn remember(&mut self) {
        let here = self.view();
        push(&mut self.history, here);
        self.ahead.clear();
    }

    /// After the selection moved in Nodes: `from`, the view before, kept for back when the node
    /// changed.
    pub(super) fn left(&mut self, from: View) {
        if self.selected().is_some_and(|n| n.path != from.node) {
            push(&mut self.history, from);
            self.ahead.clear();
        }
    }

    /// What a jump leaves and back puts back.
    pub(super) fn view(&self) -> View {
        View {
            node: self.selected().map(|n| n.path.clone()).unwrap_or_default(),
            focus: self.focus,
            text: (self.txt.row(), self.txt.top),
            scroll: self.scroll,
            files: self.files.pick,
            pick: self.pick.clone(),
            nodes: (self.nodes.view, self.nodes.filters),
            row: self
                .outline_state()
                .map_or(Vec::new(), |t| t.selected().to_vec()),
        }
    }

    /// Bksp, Alt-Left: the view before the last jump.
    pub(super) fn back(&mut self) {
        self.travel(true);
    }

    /// Alt-Right, Shift-Bksp: the view the last back left.
    pub(super) fn forward(&mut self) {
        self.travel(false);
    }

    /// The newest view on the back (else the forward) list whose node is still there put back,
    /// the view left kept on the other list.
    fn travel(&mut self, back: bool) {
        let (here, doc) = (self.view(), &self.p.merged);
        let (from, to, way) = match back {
            true => (&mut self.history, &mut self.ahead, "back"),
            false => (&mut self.ahead, &mut self.history, "forward"),
        };
        let Some(v) = std::iter::from_fn(|| from.pop()).find(|v| doc.find_path(&v.node).is_some())
        else {
            return self.status = format!("nothing to go {way} to");
        };
        push(to, here);
        if (self.nodes.view, self.nodes.filters) != v.nodes {
            self.nodes.filters = v.nodes.1;
            self.set_view(v.nodes.0);
        }
        self.go(&v.node);
        if v.nodes.0 != NodeView::Tree {
            self.outline_select(v.row);
        }
        self.txt.jump(v.text.0);
        (self.txt.top, self.focus, self.scroll) = (v.text.1, v.focus, v.scroll);
        (self.files.pick, self.pick) = (v.files, v.pick);
        let n = self
            .selected()
            .map(|n| n.labels.first().unwrap_or(&n.path).clone());
        self.status = format!("{way} at {}", n.unwrap_or_default());
    }

    /// Select the node that 1-based `line` of `file` writes, the Sources cursor on that line.
    pub fn go_to_line(&mut self, file: &Path, line: usize) {
        let Some(w) = self.p.at(file, line) else {
            let file = dtective::slashed(file);
            return self.status = format!("{file}:{line} writes no node of this build");
        };
        self.go(&w.node);
        let real = dunce::canonicalize(file).ok();
        let rows = self.txt.at.iter().enumerate().filter(|(_, a)| {
            !a.rule && a.line <= line && real.is_some() && dunce::canonicalize(&a.file).ok() == real
        });
        if let Some((r, _)) = rows.max_by_key(|(_, a)| a.line) {
            self.focus = B::Sources;
            self.txt.jump(r);
        }
    }

    /// Select the node at `path`; the focus stays in the Sources block, else moves to Nodes.
    pub(super) fn go(&mut self, path: &str) -> bool {
        let Some(row) = self.p.merged.find_path(path).map(|n| n.row) else {
            return false;
        };
        let p = self.p.merged.path_at(row);
        (self.popup, self.problems.open) = (Popup::None, false);
        self.reveal(p);
        self.on_select();
        if self.focus != B::Sources {
            self.focus = B::Nodes;
        }
        true
    }

    /// The links of block `b`'s `lines` as a click finds them once drawn: the line, where on it,
    /// and what it does. A line that opens a file is one link; on any other line, a link that
    /// does what one before it does is left out. Also the index of the picked one.
    pub(super) fn link_pick(
        &self,
        b: B,
        lines: &[Line],
        opens: Vec<Open>,
    ) -> Option<(usize, Vec<Stop>)> {
        let named = self.named(b);
        let width = lines.iter().map(Line::width).max().unwrap_or(0) as u16;
        let area = Rect::new(0, 0, width, lines.len() as u16);
        let mut buf = Buffer::empty(area);
        for (y, l) in lines.iter().enumerate() {
            buf.set_line(0, y as u16, l, width);
        }
        let mut t: Vec<Stop> = Vec::new();
        for (r, x) in scan(&buf, area, |w, under| self.word_target(&named, w, under)) {
            let y = usize::from(r.y);
            if !opens.iter().any(|o| o.0 == y) && !t.iter().any(|(z, u, _)| *z == y && *u == x) {
                t.push((y, x, r));
            }
        }
        t.extend((opens.into_iter()).map(|(i, f, l)| (i, Target::File(f, l), Rect::default())));
        t.sort_by_key(|x| (x.0, x.2.x));
        let i = match self.pick.0 == self.pick_id(b) {
            true => self.pick.1,
            false => 0,
        };
        (!t.is_empty()).then(|| (i.min(t.len() - 1), t))
    }

    /// What a link does: select its node, open its file at its line, or copy its text.
    pub(super) fn act(&mut self, t: Target) {
        match t {
            Target::Node(p) => self.follow(&p),
            Target::File(f, l) => self.edit_at(f, l),
            Target::Copy(text) => self.clip(&text),
        }
    }

    /// The files block `b` draws, each with the words that name it (else none, for a file its
    /// path or name names) and the line it opens at: the build's own files, the rules of Sources,
    /// the files of Files, the symbols and files of Kconfig, the items of Context.
    pub(super) fn named(&self, b: B) -> Vec<(String, PathBuf, usize)> {
        let mut out = self.generated();
        let Some(n) = self.selected() else {
            return out;
        };
        match b {
            // A rule reads `── file:line ───`.
            B::Sources => out.extend(
                (self.txt.at.iter().enumerate())
                    .filter(|(_, a)| a.rule)
                    .map(|(r, a)| {
                        let head = self.txt.line(r).chars().skip(3);
                        let head = head.take_while(|&c| c != ' ').collect();
                        (head, a.file.clone(), a.line)
                    }),
            ),
            B::Files => out.extend(
                self.file_picks(self.inner_width(b))
                    .into_iter()
                    .map(|p| p.1),
            ),
            B::Kconfig => {
                let k = self.kconfig_report(n);
                out.extend(super::kconfig_lines(&self.cfg.colors, &k).1);
                out.extend(files_of(kconfig_files(&k)));
            }
            B::Context if !self.on_pin() => out.extend(
                (self.context_report(n).sections.iter())
                    .flat_map(|s| s.groups.iter().flat_map(|g| &g.items))
                    .filter(|i| !i.file.as_os_str().is_empty())
                    .map(|i| (i.what.clone(), i.file.clone(), i.line.unwrap_or(1))),
            ),
            _ => {}
        }
        out
    }

    /// The build's own files: the merged devicetree, `.config`, `devicetree_generated.h` and
    /// the build log; a kernel build's `.config`.
    fn generated(&self) -> Vec<(String, PathBuf, usize)> {
        let mut files = vec![self.p.dts.clone()];
        if let Some(b) = self.p.build() {
            let generated = "zephyr/include/generated/zephyr/devicetree_generated.h";
            files.extend([b.dir.join("zephyr/.config"), b.dir.join(generated)]);
        }
        if let Context::Kernel(k) = &self.p.context {
            files.push(k.dir.join(".config"));
        }
        files.extend(self.p.log.clone());
        files_of(files)
    }

    /// The files the open popup or the Problems panel names, and the build's own.
    pub(super) fn named_over(&self) -> Vec<(String, PathBuf, usize)> {
        let mut out = self.generated();
        let mut files = Vec::new();
        match &self.popup {
            Popup::Build(i) => {
                let e = self.p.explained.iter().flatten().flatten().nth(*i);
                if let Some(e) = e {
                    let checks = e.checks.iter().filter_map(|c| c.at.as_ref());
                    let fix = e.fix.as_ref().map(|f| &f.at);
                    files.extend(
                        e.used_at
                            .iter()
                            .chain(checks)
                            .chain(fix)
                            .map(|a| a.file.clone()),
                    );
                }
            }
            Popup::Info(..) => {
                let k = self.selected().map(|n| self.kconfig_report(n));
                files.extend(k.map(|k| kconfig_files(&k)).unwrap_or_default());
            }
            _ if self.problems.open => {
                files.extend(self.problems.report.rows.iter().map(|r| r.file.clone()))
            }
            _ => {}
        }
        out.extend(files_of(files));
        out
    }

    /// What a click on word `w` drawn in a block does, `under` when it is underlined: a node it
    /// names; a word of `named`, its file at its line; a file name or path, `file:line` or bare,
    /// the file of `named` it ends, or a `file:line` under the workspace, at that line or the
    /// first. A bare name needs an extension, so that words and directories are no files.
    pub(super) fn word_target(
        &self,
        named: &[(String, PathBuf, usize)],
        w: &str,
        under: bool,
    ) -> Option<Target> {
        let node = under.then(|| target(&self.p.merged, w)).flatten();
        if let Some(p) = node {
            return Some(Target::Node(p));
        }
        if let Some((_, f, l)) = named.iter().find(|n| !n.0.is_empty() && n.0 == w) {
            return Some(Target::File(f.clone(), *l));
        }
        let at = w
            .rsplit_once(':')
            .and_then(|(n, l)| Some((n, l.parse().ok()?)));
        let (name, line) = match at {
            Some(a) => a,
            None if w.contains('.') => (w, 1),
            None => return None,
        };
        if under || name.is_empty() {
            return None;
        }
        let ends = named.iter().map(|n| &n.1).find(|f| f.ends_with(name));
        let under_root = || Some(self.p.root.as_ref()?.join(name)).filter(|f| f.is_file());
        let file = ends.cloned().or_else(|| at.and_then(|_| under_root()))?;
        Some(Target::File(file, line))
    }

    /// The block, the selected node and the property under the cursor, which the block shows.
    fn pick_id(&self, b: B) -> String {
        let node = self.selected().map(|n| n.path.as_str()).unwrap_or_default();
        let prop = self.cursor_name();
        format!("{b:?} {node} {}", prop.unwrap_or_default())
    }

    /// In Kconfig and Context, ↑↓ pick a link and Enter does what a click on it does: it follows
    /// it, or opens its file (a build tooling line, a Kconfig symbol's line, a file word) in the
    /// editor; false when the block has no links.
    pub(super) fn link_key(&mut self, key: KeyEvent) -> bool {
        let b = self.focus;
        if !INFO.contains(&b) {
            return false;
        }
        let (lines, opens) = self.lines_opens(b, self.inner_width(b));
        let Some((mut i, t)) = self.link_pick(b, &lines, opens) else {
            return false;
        };
        match key.code {
            K::Up => i = i.saturating_sub(1),
            K::Down => i = (i + 1).min(t.len() - 1),
            K::Enter => {
                self.act(t[i].1.clone());
                return true;
            }
            _ => return false,
        }
        self.pick = (self.pick_id(b), i);
        // Keep the picked line in view, the Kconfig and Context names above it when they share
        // a place.
        let bar = if self.tab_other(b).is_some() { 2 } else { 0 };
        if let Some((_, r)) = self.areas.iter().find(|(x, _)| *x == b) {
            let (line, h) = (t[i].0 + bar, usize::from(r.height.saturating_sub(2)).max(1));
            let s = &mut self.scroll[b as usize];
            let top = usize::from(*s).min(line).max((line + 1).saturating_sub(h));
            *s = top as u16;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{FIXTURE, area, draw, key as press, text, tsc, uart4};
    use super::*;
    use dtective::build::Build;
    use dtective::project::Context;
    use ratatui::crossterm::event::{
        Event, KeyModifiers as M, MouseButton, MouseEvent, MouseEventKind as Mk,
    };
    use ratatui::style::Modifier;

    fn click(app: &mut App, r: Rect) {
        let kind = Mk::Down(MouseButton::Left);
        let (column, row, modifiers) = (r.x, r.y, M::NONE);
        app.handle(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }));
    }

    /// The first link to `path` drawn inside `inside`.
    fn link_to(app: &App, inside: Rect, path: &str) -> Rect {
        hit(app, inside, &Target::Node(path.into()))
    }

    /// The first link drawn inside `inside` that does `t`.
    fn hit(app: &App, inside: Rect, t: &Target) -> Rect {
        let found = (app.links.iter()).find(|(r, x)| inside.contains(r.as_position()) && x == t);
        found
            .unwrap_or_else(|| panic!("no link to {t:?} in {inside:?}: {:?}", app.links))
            .0
    }

    fn path_of(app: &App, label: &str) -> String {
        app.p.merged.find_label(label).unwrap().path.clone()
    }

    #[test]
    fn words_that_name_nodes() {
        let app = uart4();
        let d = &app.p.merged;
        let uart4 = "/soc/serial@40010000";
        for w in [
            "&uart4",
            "uart4",
            "(&uart4;",
            "&{/soc/serial@40010000}",
            "\"/soc/serial@40010000\"",
        ] {
            assert_eq!(target(d, w).as_deref(), Some(uart4), "{w}");
        }
        for w in [
            "/",
            "&nolabel",
            "0x1c200",
            "zephyr,console",
            "/home/x",
            "okay",
        ] {
            assert_eq!(target(d, w), None, "{w}");
        }
        let line = app.link_line(Line::from("chosen zephyr,crc points to disabled crc."));
        let under: Vec<&str> = (line.spans.iter())
            .filter(|s| s.style.add_modifier.contains(Modifier::UNDERLINED))
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(under, ["crc"]);
        assert_eq!(
            line.to_string(),
            "chosen zephyr,crc points to disabled crc."
        );
    }

    /// A path that wrap breaks over lines still links from each of its pieces.
    #[test]
    fn broken_paths_link() {
        let app = uart4();
        let uart4 = "/soc/serial@40010000";
        let link = Span::styled(uart4, Modifier::UNDERLINED);
        let line = Line::from(vec![Span::raw("  phandle=<"), link, Span::raw(">")]);
        let lines = super::super::wrap(line, 16, None);
        assert!(lines.len() > 2, "{lines:?}");
        let area = Rect::new(0, 0, 16, lines.len() as u16);
        let mut buf = Buffer::empty(area);
        ratatui::widgets::Widget::render(ratatui::widgets::Paragraph::new(lines), area, &mut buf);
        let to = |w: &str, under| app.word_target(&[], w, under);
        let links = scan(&buf, area, to);
        assert_eq!(links.len(), usize::from(area.height) - 1, "{links:?}");
        assert!(
            links.iter().all(|l| l.1 == Target::Node(uart4.into())),
            "{links:?}"
        );
    }

    /// A click on a link in Sources, Context and Problems selects its node; back returns.
    #[test]
    fn clicks_follow_links() {
        let mut app = uart4();
        let clocks = app
            .p
            .merged
            .find_label("uart4")
            .unwrap()
            .prop("clocks")
            .unwrap()
            .row;
        app.goto_row(clocks);
        draw(&mut app, 160, 45);
        let r = link_to(&app, area(&app, B::Sources), "/soc/rcc@50000000");
        click(&mut app, r);
        assert_eq!(app.selected().unwrap().path, "/soc/rcc@50000000");
        press(&mut app, K::Backspace, M::NONE);
        assert_eq!(app.selected().unwrap().labels, ["uart4"]);

        let mut app = uart4();
        draw(&mut app, 160, 45);
        let r = link_to(&app, area(&app, B::Context), "/chosen");
        click(&mut app, r);
        assert_eq!(app.selected().unwrap().path, "/chosen");
        assert_eq!(app.history[0].node, "/soc/serial@40010000");

        let mut app = uart4();
        press(&mut app, K::Char('p'), M::NONE);
        let buf = draw(&mut app, 160, 45);
        let x = area(&app, B::Nodes).right();
        let panel = Rect::new(x, 1, 160 - x, 42);
        assert!(text(&buf, panel).contains("disabled crc"));
        let crc = path_of(&app, "crc");
        let r = link_to(&app, panel, &crc);
        click(&mut app, r);
        assert!(!app.problems.open);
        assert_eq!(app.selected().unwrap().path, crc);
    }

    /// Enter on `&uart4` in the Sources block follows it and keeps the focus there; back returns.
    #[test]
    fn enter_follows_a_reference_in_the_text() {
        let mut app = uart4();
        let chosen = app.p.merged.find_path("/chosen").unwrap();
        app.goto_row(chosen.prop("zephyr,console").unwrap().row);
        let buf = draw(&mut app, 160, 45);
        let link = link_to(&app, area(&app, B::Sources), "/soc/serial@40010000");
        assert_eq!(text(&buf, link), "&uart4");
        press(&mut app, K::Enter, M::NONE);
        assert_eq!(app.selected().unwrap().labels, ["uart4"]);
        assert_eq!(app.focus, B::Sources);
        press(&mut app, K::Left, M::ALT);
        assert_eq!(app.selected().unwrap().path, "/chosen");
        press(&mut app, K::Backspace, M::NONE);
        assert_eq!(app.status, "nothing to go back to");
    }

    /// Back and forward put the whole view back: node, focus, Sources cursor, scroll, Nodes view;
    /// a new jump drops the views ahead, and a node gone since is passed over.
    #[test]
    fn back_and_forward_through_views() {
        let mut app = uart4();
        let chosen = app.p.merged.find_path("/chosen").unwrap();
        app.goto_row(chosen.prop("zephyr,console").unwrap().row);
        app.focus = B::Sources;
        draw(&mut app, 160, 45);
        app.scroll[B::Context as usize] = 2;
        let (row, top) = (app.txt.row(), app.txt.top);
        assert!(row > 0);
        press(&mut app, K::Enter, M::NONE);
        assert_eq!(app.selected().unwrap().labels, ["uart4"]);
        app.toggle_filter('o');
        app.set_view(NodeView::Board);
        app.scroll[B::Context as usize] = 0;
        app.follow("/soc/rcc@50000000");
        app.remember();
        app.remember();
        assert_eq!(app.history.len(), 3, "a view twice in a row is kept once");

        press(&mut app, K::Backspace, M::NONE);
        assert_eq!(app.selected().unwrap().path, "/soc/rcc@50000000");
        press(&mut app, K::Left, M::ALT);
        assert_eq!(app.status, "back at uart4");
        assert!(app.nodes.view == NodeView::Board && app.nodes.filters.okay);
        press(&mut app, K::Backspace, M::NONE);
        assert_eq!(app.status, "back at /chosen");
        assert_eq!((app.txt.row(), app.txt.top), (row, top));
        assert_eq!((app.focus, app.nodes.view), (B::Sources, NodeView::Tree));
        assert!(!app.nodes.filters.okay);
        assert_eq!(app.scroll[B::Context as usize], 2);

        press(&mut app, K::Right, M::ALT);
        assert_eq!(app.status, "forward at uart4");
        assert!(app.nodes.view == NodeView::Board && app.nodes.filters.okay);
        press(&mut app, K::Backspace, M::SHIFT);
        assert_eq!(app.selected().unwrap().path, "/soc/rcc@50000000");
        press(&mut app, K::Left, M::ALT);
        app.follow("/chosen");
        press(&mut app, K::Right, M::ALT);
        assert_eq!(app.status, "nothing to go forward to");

        app.history[1].node = "/gone".into();
        press(&mut app, K::Backspace, M::NONE);
        assert_eq!(app.status, "back at /chosen");
        assert!(app.history.is_empty());
    }

    /// ↑↓ in Context pick a line with a link, Enter follows it.
    #[test]
    fn keys_follow_links_in_context() {
        let mut app = uart4();
        draw(&mut app, 160, 45);
        app.focus = B::Context;
        press(&mut app, K::Enter, M::NONE);
        assert_eq!(app.selected().unwrap().path, "/chosen");
        assert_eq!(app.focus, B::Nodes);
    }

    /// Enter on a CMake line in Context opens the editor at its file and line.
    #[test]
    fn enter_opens_a_cmake_line_in_context() {
        let Some(dir) =
            super::super::tests::workspace().map(|w| w.join(dtective::build_dir("tsc")))
        else {
            return;
        };
        let Some(mut app) = super::super::gallery::scanned(dir.to_str().unwrap()) else {
            eprintln!("skipped: no build at {}", dir.display());
            return;
        };
        let p = path_of(&app, "sram0");
        app.go(&p);
        app.cfg.editor = Some("ed {line} {file}".into());
        draw(&mut app, 200, 60);
        app.focus = B::Context;
        let (lines, opens) = app.lines_opens(B::Context, app.inner_width(B::Context));
        let (_, t) = app.link_pick(B::Context, &lines, opens).unwrap();
        let cmake = |t: &Target| matches!(t, Target::File(f, 70) if f.ends_with("linker.cmake"));
        let i = t.iter().position(|(_, t, _)| cmake(t)).unwrap();
        app.pick = (app.pick_id(B::Context), i);
        press(&mut app, K::Enter, M::NONE);
        let (_, file, line) = app.launch.take().unwrap();
        assert!(file.ends_with("cmake/linker_script/arm/linker.cmake") && line == 70);
        assert_eq!(app.selected().unwrap().path, p);
    }

    /// The pointer at `x`, `y`.
    fn point(app: &mut App, x: u16, y: u16) {
        let kind = Mk::Moved;
        let (column, row, modifiers) = (x, y, M::NONE);
        app.handle(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }));
    }

    /// Whether every cell of `r` is underlined.
    fn under(buf: &Buffer, r: Rect) -> bool {
        (r.left()..r.right()).all(|x| buf[(x, r.y)].modifier.contains(Modifier::UNDERLINED))
    }

    /// The first file word in `inside` that a click opens and that is drawn plain at rest
    /// shows as a link while the pointer is on it, and plain again once it moves off.
    fn hover(app: &mut App, inside: impl Fn(&App) -> Rect, what: &str) {
        point(app, 0, 0);
        let rest = draw(app, 200, 60);
        let at = inside(app);
        let plain = |(r, t): &&(Rect, Target)| {
            at.contains(r.as_position()) && matches!(t, Target::File(..)) && !under(&rest, *r)
        };
        let r = (app.links.iter().find(plain).map(|l| l.0))
            .unwrap_or_else(|| panic!("no plain file word in {what}: {:?}", app.links));
        point(app, r.x + r.width - 1, r.y);
        assert!(under(&draw(app, 200, 60), r), "{what}");
        point(app, 0, 0);
        assert!(!under(&draw(app, 200, 60), r), "{what}");
    }

    /// In Context, Kconfig, Files, Sources, the Problems panel and the `?` popup of a Zephyr
    /// build, and in a kernel tree's Context, the pointer draws the file word under it as a
    /// link; at rest Context and Files underline no file word.
    #[test]
    fn the_pointer_shows_a_file_word_as_a_link() {
        let mut card = kernel_card();
        hover(&mut card, |a| area(a, B::Context), "kernel Context");
        let Some(mut app) = tsc_scanned() else { return };
        let rest = draw(&mut app, 200, 60);
        let files = |b| {
            let at = area(&app, b);
            let file = |t: &Target| matches!(t, Target::File(..));
            (app.links.iter())
                .any(|(r, t)| at.contains(r.as_position()) && file(t) && under(&rest, *r))
        };
        assert!(!files(B::Context) && !files(B::Files));
        for b in [B::Context, B::Kconfig, B::Files, B::Sources] {
            hover(&mut app, |a| area(a, b), &format!("{b:?}"));
        }
        app.problems.open = true;
        hover(&mut app, |a| a.popup_at, "Problems");
        app.problems.open = false;
        app.focus = B::Kconfig;
        press(&mut app, K::Char('?'), M::NONE);
        hover(&mut app, |a| a.popup_at, "the ? popup");
    }

    /// The kernel fixture's /card@3000 once the search for it lands, the editor a stub.
    fn kernel_card() -> App {
        let dtb = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/linux/used-by/build/arch/arm/boot/dts/acme.dtb"
        );
        let mut app = App::open(Path::new(dtb), None, Default::default()).unwrap();
        app.cfg.editor = Some("ed {line} {file}".into());
        app.go("/card@3000");
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(60) {
            app.landed();
            let x = app.context_report(app.selected().unwrap());
            if x.sections.iter().any(|s| !s.groups.is_empty()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        app
    }

    /// ↓ in block `b` from its first link until the picked one does `t`; false when ↓ never
    /// reaches it.
    fn walk_to(app: &mut App, b: B, t: &Target) -> bool {
        (app.focus, app.pick) = (b, Default::default());
        for _ in 0..60 {
            let (lines, opens) = app.lines_opens(b, app.inner_width(b));
            let Some((i, links)) = app.link_pick(b, &lines, opens) else {
                return false;
            };
            if links[i].1 == *t {
                return true;
            }
            press(app, K::Down, M::NONE);
        }
        false
    }

    /// Enter once ↓ reaches `t` in `b`: the file and line the editor opens.
    fn enter_on(app: &mut App, b: B, t: &Target) -> Option<(PathBuf, usize)> {
        walk_to(app, b, t).then(|| press(app, K::Enter, M::NONE))?;
        app.launch.take().map(|l| (l.1, l.2))
    }

    /// Each file a click in `b` opens, `.config:N` and a symbol named in a prompt included, is a
    /// stop of ↓, and Enter there opens it as the click does; the number of them.
    fn reach_all(app: &mut App, b: B) -> usize {
        draw(app, 200, 60);
        let at = area(app, b);
        let files: Vec<Target> = (app.links.iter())
            .filter(|(r, t)| at.contains(r.as_position()) && matches!(t, Target::File(..)))
            .map(|l| l.1.clone())
            .collect();
        for t in &files {
            let Target::File(f, l) = t else { continue };
            assert_eq!(enter_on(app, b, t), Some((f.clone(), *l)), "{b:?}");
        }
        files.len()
    }

    /// ↓ in Context and Kconfig stops on every file a click there opens, on a kernel tree and
    /// on a Zephyr build, two on a line that has two; Enter opens what the click opens. In Files,
    /// ↓ reaches the include a property comes from.
    #[test]
    fn keys_reach_every_file_a_click_opens() {
        let mut card = kernel_card();
        assert!(reach_all(&mut card, B::Context) > 0);
        let Some(mut app) = tsc_scanned() else { return };
        assert!(reach_all(&mut app, B::Context) > 0);
        let config = |t: &Target| matches!(t, Target::File(f, _) if f.ends_with("zephyr/.config"));
        assert!(app.links.iter().any(|l| config(&l.1)));
        assert!(reach_all(&mut app, B::Kconfig) >= 3);
        // The Kconfig place and `.config:919` share a line: the picked one alone is reversed.
        let line = app.links.iter().find(|l| config(&l.1)).unwrap().clone();
        assert!(walk_to(&mut app, B::Kconfig, &line.1));
        let buf = draw(&mut app, 200, 60);
        let reversed = |x: u16| buf[(x, line.0.y)].modifier.contains(Modifier::REVERSED);
        let at = area(&app, B::Kconfig);
        assert!(
            reversed(line.0.x) && !reversed(at.x + 3),
            "{}",
            text(&buf, at)
        );

        let ws = PathBuf::from(super::super::tests::in_workspace("zephyr"));
        let pinctrl = ws.join("dts/bindings/pinctrl/pinctrl-device.yaml");
        let tsc = app.p.merged.find_label("tsc").unwrap();
        app.goto_row(tsc.prop("pinctrl-0").unwrap().row);
        app.focus = B::Files;
        draw(&mut app, 200, 60);
        let n = app.file_picks(app.inner_width(B::Files)).len();
        let at = (0..n).find(|_| {
            let here = app.files_target() == Some((pinctrl.clone(), 1));
            press(&mut app, K::Down, M::NONE);
            here
        });
        assert!(at.is_some());
    }

    /// The TSC build scanned, the tsc node selected and the editor set to a stub that never runs.
    fn tsc_scanned() -> Option<App> {
        let mut app = super::super::gallery::scanned(&dtective::build_dir("tsc"))?;
        let p = path_of(&app, "tsc");
        app.go(&p);
        app.cfg.editor = Some("ed {line} {file}".into());
        Some(app)
    }

    /// A click on a macro over the node's block, a CMake one here, copies exactly that macro.
    #[test]
    fn a_click_copies_a_macro() {
        let Some(mut app) = tsc_scanned() else { return };
        let buf = draw(&mut app, 200, 60);
        let m = "dt_nodelabel(node NODELABEL tsc)";
        let r = hit(&app, area(&app, B::Sources), &Target::Copy(m.into()));
        assert_eq!(text(&buf, r), m);
        click(&mut app, r);
        assert_eq!(app.status, format!("copied {m}"));
        assert!(app.launch.is_none());
    }

    /// A click on a file in Files, or on a Kconfig symbol, opens the editor at its line.
    #[test]
    fn a_click_opens_a_file_or_a_symbol() {
        let Some(mut app) = tsc_scanned() else { return };
        let ws = PathBuf::from(super::super::tests::in_workspace("zephyr"));
        let board = ws.join("boards/st/stm32u083c_dk/stm32u083c_dk.dts");
        let kconfig = ws.join("drivers/input/Kconfig.tsc_keys");
        for (b, file, line, shown) in [
            (
                B::Files,
                board,
                169,
                "zephyr/boards/st/stm32u083c_dk/stm32u083c_dk.dts:169",
            ),
            (B::Kconfig, kconfig, 4, "INPUT_STM32_TSC_KEYS"),
        ] {
            let buf = draw(&mut app, 200, 60);
            let r = hit(&app, area(&app, b), &Target::File(file.clone(), line));
            assert_eq!(text(&buf, r), shown);
            click(&mut app, r);
            let (argv, f, l) = app.launch.take().unwrap();
            assert_eq!((f, l), (file.clone(), line));
            let file = file.to_string_lossy().to_string();
            assert_eq!(argv, ["ed".to_string(), line.to_string(), file]);
        }
    }

    /// A click on a file name without a line opens it at line 1, as a bare name in Context under
    /// its directory, which is no link; a click on the path over a Sources block opens its line.
    #[test]
    fn a_click_opens_a_file_name() {
        let Some(mut app) = tsc_scanned() else { return };
        let ws = PathBuf::from(super::super::tests::in_workspace("zephyr"));
        let test = ws.join("tests/drivers/input/tsc_keys/src/test_stm32_tsc.c");
        let soc = ws.join("dts/arm/st/u0/stm32u0.dtsi");
        let buf = draw(&mut app, 200, 60);
        let context = area(&app, B::Context);
        let dir = text(&buf, context).find("zephyr/tests/drivers/input/tsc_keys/src");
        assert!(
            dir.is_some()
                && !(app.links.iter()).any(|(_, t)| matches!(t, Target::File(f, _) if f.is_dir()))
        );
        for (b, file, line, shown) in [
            (B::Context, test, 1, "test_stm32_tsc.c"),
            (
                B::Sources,
                soc,
                644,
                "zephyr/dts/arm/st/u0/stm32u0.dtsi:644",
            ),
        ] {
            let buf = draw(&mut app, 200, 60);
            let r = hit(&app, area(&app, b), &Target::File(file.clone(), line));
            assert_eq!(text(&buf, r), shown);
            click(&mut app, r);
            let (_, f, l) = app.launch.take().unwrap();
            assert_eq!((f, l), (file, line));
        }
    }

    /// `y` copies each macro shown in turn: on the node's line the node's, `&tsc` second, CMake
    /// ones last; on a property's line that property's, C then CMake.
    #[test]
    fn y_cycles_the_macros_shown() {
        let Some(mut app) = tsc_scanned() else { return };
        let copies = |app: &mut App, n| {
            (0..n)
                .map(|_| {
                    press(app, K::Char('y'), M::NONE);
                    app.copied.clone()
                })
                .collect::<Vec<_>>()
        };
        app.focus = B::Sources;
        draw(&mut app, 200, 60);
        assert_eq!(
            copies(&mut app, 8),
            [
                "DT_NODELABEL(tsc)",
                "&tsc",
                "DT_INST(0, st_stm32_tsc)",
                "DT_PATH(soc, tsc_40024000)",
                "DEVICE_DT_GET(node)",
                "dt_nodelabel(node NODELABEL tsc)",
                "dt_comp_path(node COMPATIBLE st,stm32-tsc INDEX 0)",
                "DT_NODELABEL(tsc)",
            ]
        );
        assert_eq!(app.status, "copied DT_NODELABEL(tsc); y again copies &tsc");
        let row = app.p.merged.find_label("tsc").unwrap();
        app.goto_row(row.prop("st,pulse-generator-prescaler").unwrap().row);
        draw(&mut app, 200, 60);
        assert_eq!(
            copies(&mut app, 3),
            [
                "DT_PROP(node, st_pulse_generator_prescaler)",
                "dt_prop(v PATH ${node} PROPERTY st,pulse-generator-prescaler)",
                "DT_PROP(node, st_pulse_generator_prescaler)",
            ]
        );
    }

    /// The title bar shows the application, the board and the build dir as bare values; a file
    /// opened alone shows its name once.
    #[test]
    fn title_names_the_app() {
        let mut app = uart4();
        let title = |app: &mut App| text(&draw(app, 160, 45), Rect::new(0, 0, 160, 1));
        let t = title(&mut app);
        assert!(t.matches("zephyr.dts").count() == 1, "{t}");
        app.p.root = Some("/ws".into());
        let build = |app_dir: &str| Build {
            dir: "/ws/zephyr/build".into(),
            dts: FIXTURE.into(),
            zephyr_base: "/ws/zephyr".into(),
            app_dir: PathBuf::from(app_dir),
            config_dir: PathBuf::from(app_dir),
            board: "stm32mp135f_dk".into(),
            overlays: Vec::new(),
            conf_file: None,
            binding_dirs: Vec::new(),
            west_root: Some("/ws".into()),
        };
        app.p.context = Context::Zephyr(build("/ws/apps/blinky"));
        let t = title(&mut app);
        assert!(
            t.ends_with(" blinky · stm32mp135f_dk · zephyr/build "),
            "{t}"
        );
    }

    /// `--at` opens on the node a line of the overlay, the board's `.dts` or the SoC's `.dtsi`
    /// writes, the Sources cursor on that line; a line that writes nothing says so.
    #[test]
    fn at_a_source_line() {
        let Some(mut app) = tsc() else { return };
        let z = PathBuf::from(super::super::tests::in_workspace("zephyr"));
        let overlay = z.join("tests/drivers/input/tsc_keys/boards/stm32u083c_dk.overlay");
        let board = z.join("boards/st/stm32u083c_dk/stm32u083c_dk.dts");
        let soc = z.join("dts/arm/st/u0/stm32u0.dtsi");
        for (file, line, prop) in [
            (&overlay, 21, Some("st,pulse-generator-prescaler")),
            (&overlay, 16, None),
            (&board, 170, Some("pinctrl-0")),
            (&soc, 645, Some("compatible")),
        ] {
            app.focus = B::Nodes;
            app.go_to_line(file, line);
            assert_eq!(app.selected().unwrap().path, "/soc/tsc@40024000");
            assert_eq!(app.focus, B::Sources);
            let at = &app.txt.at[app.txt.row()];
            assert_eq!((&at.file, at.prop.as_deref()), (file, prop), "{line}");
            // A blank line lands on the line before it.
            assert_eq!(at.line, if line == 16 { 15 } else { line });
        }
        app.go_to_line(&overlay, 2);
        assert!(
            app.status
                .ends_with("overlay:2 writes no node of this build")
        );
    }
}
