//! The files that build the selected node. The Sources block shows each one's block as written,
//! then the merged node. The Files block shows the node's binding with its includes and the
//! properties it declares itself, then every file in build order, each drawn on top of the one
//! above with what it changes; `← in effect` marks the change of the cursor's property that the
//! build keeps. A problem shows on the row of the file it points at. Enter opens a picked file
//! in the editor.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use crate::tui::config::Colors;
use dtective::project::{Project, Tree};
use dtective::report::{self, Api, Call, Table, Write};
use dtective::source::{self, Class, Doc, Node};
use ratatui::crossterm::event::{KeyCode as K, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};

use super::problems::mark;
use super::viewer::{At, Viewer};
use super::{App, B, chars, dim, fit, hue, link, origins, wrap};

/// A file the block names: its text there, the file and the line Enter opens.
type Pick = (String, PathBuf, usize);

/// A row of the block and the files it names.
pub(super) type Row = (Line<'static>, Vec<Pick>);

/// What the Files block keeps between frames.
#[derive(Default)]
pub(super) struct State {
    /// The picked row, counted among the rows with a file, while the block has focus.
    pub(super) pick: usize,
    /// The selected node's sources, by its path.
    pub(super) sources: RefCell<Option<(String, report::Files)>>,
}

/// The Sources block's rows as they are put together.
#[derive(Default)]
struct Text {
    lines: Vec<String>,
    spans: Vec<source::Span>,
    at: Vec<At>,
    /// Row, chars `start..end` and the style drawn over them.
    styles: Vec<(usize, usize, usize, Style)>,
}

impl Text {
    /// A blank row between blocks, then a rule across the width: `bar` twice, `head` in bold,
    /// `tail`, then `bar` to the end. Enter on it opens `file` at `line`.
    fn rule(&mut self, c: &Colors, bar: char, head: String, tail: &str, file: &Path, line: usize) {
        if !self.lines.is_empty() {
            self.lines.push(String::new());
            self.at.push(At::default());
        }
        let row = self.lines.len();
        let fill = bar.to_string().repeat(500);
        self.lines.push(format!("{bar}{bar} {head}{tail} {fill}"));
        let end = 3 + chars(&head);
        self.styles.push((row, 0, 1000, Style::new().fg(c.muted)));
        self.styles
            .push((row, 3, end, Style::new().fg(Color::Reset).bold()));
        self.at.push(At {
            file: file.into(),
            line,
            rule: true,
            ..At::default()
        });
    }

    /// The block of the node of `doc` that opens on 1-based `line` of `file`, row by row from
    /// `text`, without the indent of its first row. A child shows as one line, `name { … };`.
    /// Blank rows and node origin comments are left out.
    fn block(&mut self, file: &Path, line: usize, doc: &Doc, text: &dyn Fn(usize) -> String) {
        let Some(n) = doc.walk().filter(|n| n.row + 1 == line).last() else {
            return;
        };
        let head = text(n.row);
        let indent = &head[..head.len() - head.trim_start().len()];
        let mut r = n.row;
        while r <= n.end_row {
            let mut l = text(r);
            let child = n.children.iter().find(|c| c.row == r && r > n.row);
            let next = child.map_or(r, |c| c.end_row) + 1;
            let t = l.trim();
            if t.is_empty() || t.starts_with("/* node '") {
                r = next;
                continue;
            }
            let cut = l.strip_prefix(indent).map(String::from);
            let shift = if cut.is_some() { chars(indent) } else { 0 };
            l = cut.unwrap_or(l);
            let row = self.lines.len();
            let i = doc.spans.partition_point(|s| s.row < r);
            let spans = doc.spans[i..].iter().take_while(|s| s.row == r);
            self.spans.extend(spans.map(|s| source::Span {
                row,
                start: s.start.saturating_sub(shift),
                end: s.end.saturating_sub(shift),
                ..*s
            }));
            let mut at = At {
                file: file.into(),
                line: r + 1,
                ..At::default()
            };
            match child {
                Some(c) => {
                    let indent = chars(&l) - chars(l.trim_start());
                    let name = l
                        .split('{')
                        .next()
                        .unwrap_or_default()
                        .trim_end()
                        .to_string();
                    let style = Style::new().underlined();
                    self.styles.push((row, indent, chars(&name), style));
                    if c.end_row > r {
                        l = format!("{name} {{ … }};");
                    }
                    at.child = Some(c.name.clone());
                }
                None => {
                    let p = n.props.iter().find(|p| p.row <= r && r <= p.end_row);
                    at.prop = p.map(|p| p.name.clone());
                }
            }
            self.lines.push(l);
            self.at.push(at);
            r = next;
        }
    }
}

impl App {
    /// The Sources block for the selected node: each file block that writes it, in build order and
    /// as written there, under a rule with its file and line; then, when other files built it,
    /// the merged node under a double rule on its own background, as the generated file it is.
    pub(super) fn node_text(&self) -> Viewer {
        let Some(n) = self.selected() else {
            return Viewer::default();
        };
        let s = self.sources_of(n);
        let mut layers: Vec<(&Path, usize)> = s
            .layers
            .iter()
            .map(|l| (l.file.as_path(), l.line))
            .collect();
        // A node no block of the build names, such as a file's `&label` block for a label it does
        // not define, shows as it is.
        if layers.is_empty() && self.p.tree == Tree::Dts {
            layers.push((&self.p.dts, n.row + 1));
        }
        let merged: Vec<&str> = self.p.merged_text.lines().collect();
        let form = self.cfg.origin_comments;
        let as_merged = |r: usize| match self.p.tree {
            Tree::Dts => origins(merged.get(r).copied().unwrap_or_default(), form),
            _ => annotation(merged.get(r).copied().unwrap_or_default()).to_string(),
        };
        let (c, mut t) = (&self.cfg.colors, Text::default());
        for &(file, line) in &layers {
            let head = format!("{}:{line}", self.p.rel(file));
            t.rule(c, '─', head, "", file, line);
            if file == self.p.dts {
                t.block(file, line, &self.p.merged, &as_merged);
            } else {
                self.p.with_file(file, |d| {
                    if let Some((text, doc)) = d {
                        let lines: Vec<&str> = text.lines().collect();
                        let text = |r: usize| lines.get(r).copied().unwrap_or_default().to_string();
                        t.block(file, line, doc, &text);
                    }
                });
            }
        }
        let mut tint = None;
        if let Some(m) = &s.merged {
            let file = m.file.file_name().unwrap_or_default().to_string_lossy();
            let tail = " · generated by the build · read-only";
            t.rule(c, '═', format!("{file}:{}", m.line), tail, &m.file, m.line);
            tint = Some(t.lines.len());
            t.block(&m.file, m.line, &self.p.merged, &as_merged);
        }
        // A kernel tree's node as dtc's text of the blob gives it, under the blob's name, which
        // has no lines; a blob's says it has no origins, and why.
        else if self.p.tree != Tree::Dts {
            let (file, line) = (&self.p.dts, n.row + 1);
            let (name, tail) = self.blob_banner().unwrap_or_else(|| {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                (name.into(), " · generated by the build · read-only".into())
            });
            t.rule(c, '═', name, &tail, file, line);
            if self.p.tree == Tree::Annotated {
                tint = Some(t.lines.len());
            }
            t.block(file, line, &self.p.merged, &as_merged);
        }
        // A child leads to its node when the merged node has it.
        for a in &mut t.at {
            a.child = (a.child.take())
                .filter(|c| n.children.iter().any(|k| k.name == *c))
                .map(|c| format!("{}/{c}", n.path.trim_end_matches('/')));
        }
        let mut v = Viewer::new(t.lines);
        let merged = &self.p.merged;
        // A span naming a node is in that node's colour: the node or the child on its row, a
        // label, a reference, a string holding a node path as in /aliases. The last two are links.
        let style = |s: &source::Span, text: &str| {
            let class = s.class;
            let path = match class {
                Class::Node => Some(t.at[s.row].child.clone().unwrap_or_else(|| n.path.clone())),
                Class::Label => merged.find_label(text).map(|x| x.path.clone()),
                Class::Reference => link::target(merged, text),
                Class::String if text.starts_with("\"/") => link::target(merged, text),
                _ => None,
            };
            let link = path.is_some() && matches!(class, Class::Reference | Class::String);
            let s = Style::new().fg(path.map_or(c.get(class), |p| hue(c, &self.p, &p)));
            if link { s.underlined() } else { s }
        };
        v.set_spans(&t.spans, style);
        v.gutter = c.muted;
        for (row, start, end, style) in t.styles {
            v.add_style(row, start, end, style);
        }
        let generated = Style::new().bg(self.cfg.colors.generated);
        let last = t.at.len().saturating_sub(1);
        v.marked = tint.map(|s| (s..=last, generated)).into_iter().collect();
        v.prop_style = Style::new().bg(self.cfg.colors.highlight).bold();
        (v.at, v.node) = (t.at, n.path.clone());
        v
    }

    /// The node's API names over its opening line in the file block or merged node that holds the
    /// cursor, and the API macros of the cursor's property under its last row there, for the Text
    /// block `width` columns wide and `height` rows high.
    pub(super) fn api_notes(&mut self, width: u16, height: u16) {
        let row = self.txt.row();
        let at = &self.txt.at;
        let open = (at.get(..=row)).and_then(|a| a.iter().rposition(|a| a.rule).map(|r| r + 1));
        let prop = self.cursor_name();
        let api = (self.selected()).and_then(|n| report::api(&self.p, n, prop.as_deref()));
        // The property's last row, where its value ends; its first for a table.
        let table = api.as_ref().is_some_and(|a| a.table.is_some());
        let last = match table {
            true => Some(self.txt.prop_start()),
            false => (row..at.len())
                .take_while(|&r| prop.is_some() && at[r].prop == prop && (r == row || !at[r].rule))
                .last(),
        };
        let (Some(api), Some(open)) = (api, open) else {
            (self.txt.above, self.txt.below) = (None, None);
            return;
        };
        let (c, w) = (
            &self.cfg.colors,
            usize::from(width.saturating_sub(self.txt.gutter())),
        );
        self.txt.below =
            (last.filter(|&r| r >= open)).map(|r| (r, api_lines(c, &self.p, &api, 6, w)));
        // A quarter of the block at most, so the text keeps most of it.
        let max = (usize::from(height) / 4).max(2);
        self.txt.above = Some((open, api_header(c, &api, w, max)));
    }

    /// The selected node's sources, kept until it or the problems change.
    fn sources_of(&self, n: &Node) -> report::Files {
        let mut cache = self.files.sources.borrow_mut();
        if cache.as_ref().is_none_or(|(p, _)| *p != n.path) {
            *cache = Some((n.path.clone(), report::sources(&self.p, n)));
        }
        cache.as_ref().map(|(_, s)| s.clone()).unwrap_or_default()
    }

    /// The rows `width` columns wide, for the selected node and the cursor's property.
    pub(super) fn files_rows(&self, width: u16) -> Vec<Row> {
        let nodes = self.sel_chain();
        let Some(&n) = nodes.last() else {
            return Vec::new();
        };
        let cursor = self.cursor_name();
        let b = report::binding_of(&self.p, &nodes, cursor.as_deref());
        let s = self.sources_of(n);
        file_rows(&self.cfg.colors, &b, &s, cursor.as_deref(), width)
    }

    /// Every file the block names, as its row, its text there, the file and the line.
    pub(super) fn file_picks(&self, width: u16) -> Vec<(usize, Pick)> {
        let rows = self.files_rows(width).into_iter().enumerate();
        rows.flat_map(|(i, r)| r.1.into_iter().map(move |p| (i, p)))
            .collect()
    }

    /// The block's lines in `lines`, the picked file reversed and scrolled into view while the
    /// block has focus.
    pub(super) fn files_drawn(&mut self, lines: &mut Vec<Line<'static>>, inner: Rect) {
        let rows = self.files_rows(inner.width);
        let picks: Vec<(usize, String)> = (rows.iter().enumerate())
            .flat_map(|(i, r)| r.1.iter().map(move |p| (i, p.0.clone())))
            .collect();
        lines.extend(rows.into_iter().map(|r| r.0));
        self.files.pick = self.files.pick.min(picks.len().saturating_sub(1));
        let Some((at, text)) = picks
            .get(self.files.pick)
            .filter(|_| self.focus == B::Files)
        else {
            return;
        };
        let (s, row) = (&mut self.scroll[B::Files as usize], *at as u16);
        *s = (*s).min(row).max((row + 1).saturating_sub(inner.height));
        let l = &mut lines[*at];
        match l.spans.iter_mut().find(|s| s.content == *text) {
            Some(s) => *s = std::mem::take(s).reversed(),
            None => *l = std::mem::take(l).reversed(),
        }
    }

    /// The file and line picked.
    pub(super) fn files_target(&self) -> Option<(PathBuf, usize)> {
        let picks = self.file_picks(self.inner_width(B::Files)).into_iter();
        picks.map(|(_, p)| (p.1, p.2)).nth(self.files.pick)
    }

    /// With focus: ↑↓ pick a file, Enter opens it in the editor.
    pub(super) fn files_key(&mut self, key: KeyEvent) -> bool {
        let n = self.file_picks(self.inner_width(B::Files)).len();
        let p = &mut self.files.pick;
        match key.code {
            K::Up => *p = p.saturating_sub(1),
            K::Down => *p = (*p + 1).min(n.saturating_sub(1)),
            K::Enter => self.open_editor(),
            _ => return false,
        }
        true
    }

    /// A click on a row with a file picks its first.
    pub(super) fn files_click(&mut self, row: usize) {
        let picks = self.file_picks(self.inner_width(B::Files));
        if let Some(i) = picks.iter().position(|p| p.0 == row) {
            self.files.pick = i;
        }
    }
}

/// Line `l` of dtc's annotated text without the `/* file:line:col */` comment that ends it.
fn annotation(l: &str) -> &str {
    let cut = l.rfind(" /* ").filter(|_| l.ends_with(" */"));
    cut.map_or(l, |i| &l[..i])
}

/// The Files rows `width` columns wide: the binding file with its includes, the properties it
/// declares itself and what it says of the `cursor` property, then a row for each file that
/// builds the node, one level in from the one above: its file and line, then what it changes:
/// `+` the properties it adds, `-` those it deletes and `~` those it gives a new value, each on
/// its own line when the row is full; `← in effect` where the cursor's property last changes;
/// then its problems. A blank row goes between files.
pub(super) fn file_rows(
    colors: &Colors,
    b: &report::Binding,
    s: &report::Files,
    cursor: Option<&str>,
    width: u16,
) -> Vec<Row> {
    let w = usize::from(width);
    let bar = if s.layers.is_empty() { "   " } else { "│  " };
    let prop_name = |name: &str| {
        let style = Style::new().bg(colors.highlight);
        Span::styled(name.to_string(), style)
            .fg(colors.property)
            .bold()
    };
    let mut out = Vec::new();
    match &b.file {
        None => {
            if let Some(none) = &b.none {
                out.extend(rows(
                    colors,
                    dim(colors, none.clone()),
                    "",
                    "  ",
                    w,
                    Vec::new(),
                ));
            }
        }
        Some(path) => {
            // The binding file and its includes, each a file Enter opens.
            let file = path.file_name().unwrap_or_default().to_string_lossy();
            let mut head = vec![file.to_string().bold()];
            let mut picks = vec![(file.to_string(), path.clone(), 1)];
            if let Some(o) = &b.child_of {
                let of = "child-binding of ".repeat(o.depth);
                head.push(format!(" ({of}{})", o.compatible).into());
            }
            for (i, report::Include { name: inc, file: f }) in b.includes.iter().enumerate() {
                head.push(if i == 0 { "  include: " } else { " · " }.fg(colors.muted));
                head.push(inc.clone().into());
                picks.extend(f.clone().map(|f| (inc.clone(), f, 1)));
            }
            if !b.missing.is_empty() {
                head.push(format!(" · not loaded: {}", b.missing.join(", ")).fg(colors.error));
            }
            out.extend(rows(colors, Line::from(head), "", "  ", w, picks));
            let room = w.saturating_sub(chars(bar) + chars("required: "));
            for (lead, own) in [
                ("required: ".bold(), &b.required),
                ("optional: ".fg(colors.muted), &b.optional),
            ] {
                if !own.is_empty() {
                    let own: Vec<&str> = own.iter().map(String::as_str).collect();
                    let l = Line::from(vec![bar.fg(colors.muted), lead, cut(&own, room).into()]);
                    out.push((l, Vec::new()));
                }
            }
            if let Some(p) = &b.property {
                let from = p.from.iter().map(|f| format!("from {f}"));
                let about = from.chain(p.choices.iter().cloned()).chain(p.about.clone());
                let mut l = vec![prop_name(&p.name)];
                l.extend(about.map(|f| format!(" · {f}").fg(colors.muted)));
                // The include it comes from, a file Enter opens.
                let inc = b.includes.iter().find(|i| p.from.as_ref() == Some(&i.name));
                let pick = inc.and_then(|i| Some((i.name.clone(), i.file.clone()?, 1)));
                out.extend(rows(
                    colors,
                    Line::from(l),
                    bar,
                    bar,
                    w,
                    pick.into_iter().collect(),
                ));
            }
        }
    }
    let name = |p: &str| match Some(p) == cursor {
        true => prop_name(p),
        false => p.to_string().into(),
    };
    let effect = |x: &Write| {
        let note = " ←\u{a0}in\u{a0}effect";
        (x.in_effect && Some(x.name.as_str()) == cursor).then(|| note.fg(colors.accent))
    };
    if let Some(from) = &s.from {
        out.push((dim(colors, from.clone()), Vec::new()));
    }
    for (i, l) in s.layers.iter().enumerate() {
        // A blank row between files, the tree's line going on through it.
        if !out.is_empty() {
            let gap = format!("{}│", "  ".repeat(i)).fg(colors.muted);
            out.push((Line::from(gap), Vec::new()));
        }
        let mut head = vec![Span::from(l.place.clone())];
        let adds = l.added.iter().map(|x| {
            let mut s = vec![name(&x.name)];
            if Some(x.name.as_str()) == cursor {
                s.push(format!(" {}", x.new.as_deref().unwrap_or_default()).into());
            }
            s.extend(effect(x));
            s
        });
        let dels = (l.deleted.iter())
            .map(|x| [vec![name(&x.name)], effect(x).into_iter().collect()].concat());
        let groups = [
            ("+".fg(colors.ok), adds.collect::<Vec<_>>()),
            ("-".fg(colors.error), dels.collect()),
        ];
        for (sign, items) in groups {
            for (j, item) in items.into_iter().enumerate() {
                match j {
                    0 => head.extend(["  ".into(), sign.clone(), " ".into()]),
                    _ => head.push(" · ".fg(colors.muted)),
                }
                head.extend(item);
            }
        }
        let sets: Vec<Vec<Span>> = (l.changed.iter())
            .map(|x| {
                let mut s = vec![
                    "~ ".fg(colors.warning),
                    name(&x.name),
                    format!(" {}", x.old.as_deref().unwrap_or_default()).fg(colors.muted),
                ];
                s.extend([
                    " → ".fg(colors.muted),
                    x.new.clone().unwrap_or_default().into(),
                ]);
                s.extend(effect(x));
                s
            })
            .collect();
        let mut tail = Vec::new();
        for report::LayerProblem { severity, message } in &l.problems {
            tail.extend([
                "  ".into(),
                mark(colors, *severity),
                format!(" {message}").into(),
            ]);
        }
        let pad = "  ".repeat(i);
        let (first, rest, more) = match i + 1 == s.layers.len() {
            true => (
                format!("{pad}└── "),
                format!("{pad}    "),
                format!("{pad}     "),
            ),
            false => (
                format!("{pad}└─┬ "),
                format!("{pad}  │ "),
                format!("{pad}  │  "),
            ),
        };
        let wide = |s: &[Span]| s.iter().map(Span::width).sum::<usize>();
        let inline = chars(&first)
            + wide(&head)
            + wide(&tail)
            + sets.iter().map(|s| 2 + wide(s)).sum::<usize>()
            <= w;
        if inline {
            for s in &sets {
                head.push("  ".into());
                head.extend(s.iter().cloned());
            }
        }
        head.extend(tail);
        let pick = vec![(l.place.clone(), l.file.clone(), l.line)];
        out.extend(rows(colors, Line::from(head), &first, &rest, w, pick));
        for s in sets.into_iter().filter(|_| !inline) {
            out.extend(rows(colors, Line::from(s), &more, &more, w, Vec::new()));
        }
    }
    out
}

/// `line` broken to fit `width` columns behind `first` on its first row and `rest` on the others;
/// each of `picks` goes on the row that shows its text, else the first.
fn rows(
    c: &Colors,
    line: Line<'static>,
    first: &str,
    rest: &str,
    width: usize,
    picks: Vec<Pick>,
) -> Vec<Row> {
    let room = width.saturating_sub(chars(first).max(chars(rest)));
    let mut out: Vec<Row> = Vec::new();
    for (i, mut l) in wrap(line, room, Some(0)).into_iter().enumerate() {
        let lead = if i == 0 { first } else { rest };
        l.spans.insert(0, lead.to_string().fg(c.muted));
        out.push((l, Vec::new()));
    }
    for p in picks {
        let shows = |r: &Row| r.0.spans.iter().any(|s| s.content == p.0);
        let i = out.iter().position(shows).unwrap_or(0);
        out[i].1.push(p);
    }
    out
}

/// `names` joined by ` · `, cut to `room` columns with `… N` for the N left out.
fn cut(names: &[&str], room: usize) -> String {
    let mut s = String::new();
    for (i, n) in names.iter().enumerate() {
        let more = format!(" … {}", names.len() - i);
        let next = if s.is_empty() {
            n.to_string()
        } else {
            format!("{s} · {n}")
        };
        let left = names.len() - i - 1;
        if chars(&next) + if left > 0 { chars(&more) } else { 0 } > room {
            return format!("{s}{more}").trim_start().to_string();
        }
        s = next;
    }
    s
}

/// `names` joined by ` · ` into at most `max` dim lines `width` wide; what does not fit ends the
/// last line in `…`.
fn api_head(c: &Colors, names: &[String], width: usize, max: usize) -> Vec<Line<'static>> {
    let mut lines: Vec<String> = Vec::new();
    for n in names {
        let fits = lines
            .last()
            .is_some_and(|l| chars(l) + 3 + chars(n) <= width);
        let room = lines.len() < max;
        match lines.last_mut() {
            Some(l) if fits || !room => {
                *l = format!("{l} · {n}");
                if !fits {
                    break;
                }
            }
            _ if room => lines.push(n.clone()),
            _ => break,
        }
    }
    lines.iter().map(|l| dim(c, fit(l, width))).collect()
}

/// `lines` behind a dim column `w` wide that holds `tag` on the first.
fn tagged(c: &Colors, tag: &str, w: usize, lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    let lead = |i: usize| format!("{:<w$}", if i == 0 { tag } else { "" }).fg(c.muted);
    let lines = lines.into_iter().enumerate();
    lines
        .map(|(i, mut l)| {
            l.spans.insert(0, lead(i));
            l
        })
        .collect()
}

/// The node's API names, the first after `node = `, in at most `max` lines `width` wide; with
/// the CMake calls naming it, the C names tagged `C` and the CMake ones `CMake`, the first with
/// the path it gives.
pub(super) fn api_header(c: &Colors, api: &Api, width: usize, max: usize) -> Vec<Line<'static>> {
    let mut names = api.names.clone();
    if let Some(first) = names.first_mut() {
        *first = format!("node = {first}");
    }
    if api.cmake_names.is_empty() {
        return api_head(c, &names, width, max);
    }
    let cmake: Vec<String> = (api.cmake_names.iter().enumerate())
        .map(|(i, k)| match (i, &k.value) {
            (0, Some(v)) => format!("{} → {v}", k.call),
            _ => k.call.clone(),
        })
        .collect();
    let w = width.saturating_sub(7);
    // `max` lines for both: the C names get the larger half.
    let (cmax, kmax) = (max.div_ceil(2), (max / 2).max(1));
    let mut out = tagged(c, "C", 7, api_head(c, &names, w, cmax));
    out.extend(tagged(c, "CMake", 7, api_head(c, &cmake, w, kmax)));
    out
}

/// The macros `api_header` and `api_lines` draw, in their order: the node's, then the property's.
pub(super) fn macros(api: &Api) -> [Vec<String>; 2] {
    let calls = |c: &[Call], t: &Option<Table>| match t {
        Some(t) => [vec![t.len.call.clone()], t.shapes.clone()].concat(),
        None => c.iter().map(|c| c.call.clone()).collect(),
    };
    let names = api.names.iter().filter(|n| !n.starts_with("ord "));
    let mut node: Vec<String> = names.cloned().collect();
    let mut prop = calls(&api.prop, &api.table);
    if !api.cmake_names.is_empty() {
        node.extend(calls(&api.cmake_names, &None));
        prop.extend(calls(&api.cmake, &api.cmake_table));
    }
    [node, prop]
}

/// The helpers of the property asked about, `indent` columns in and `width` wide: the C macros,
/// then the CMake calls, each group tagged in a column of its own when there are CMake calls;
/// each group as a table when it has one.
pub(super) fn api_lines(
    c: &Colors,
    p: &Project,
    api: &Api,
    indent: usize,
    width: usize,
) -> Vec<Line<'static>> {
    let group = |calls: &[Call], table: &Option<Table>, sep: &str, indent, width| match table {
        Some(t) => table_rows(c, p, t, sep, indent, width),
        None => api_rows(c, p, calls, sep, indent, width),
    };
    if api.cmake_names.is_empty() {
        return group(&api.prop, &api.table, " = ", indent, width);
    }
    let lead = indent.saturating_sub(2);
    let w = width.saturating_sub(lead + 6);
    let mut out = tagged(c, "C", 6, group(&api.prop, &api.table, " = ", 0, w));
    let cmake = group(&api.cmake, &api.cmake_table, " → ", 0, w);
    out.extend(tagged(c, "CMake", 6, cmake));
    for l in &mut out {
        l.spans.insert(0, " ".repeat(lead).into());
    }
    out
}

/// A table of helpers `indent` columns in: the count, the macro shapes, then a row per entry up
/// to [`report::ROWS`], its index, its cells with the node a link, and the name the source gives
/// it; `… N more` for the rest.
fn table_rows(
    c: &Colors,
    p: &Project,
    t: &Table,
    sep: &str,
    indent: usize,
    width: usize,
) -> Vec<Line<'static>> {
    let pad = " ".repeat(indent);
    let mut out = api_rows(c, p, std::slice::from_ref(&t.len), sep, indent, width);
    for s in &t.shapes {
        out.extend(wrap(dim(c, format!("{pad}{s}")), width, Some(indent + 2)));
    }
    let shown = &t.rows[..t.rows.len().min(report::ROWS)];
    let mut heads: Vec<&str> = t.columns.iter().map(String::as_str).collect();
    let source = shown.iter().any(|r| r.source.is_some());
    if source {
        heads.push("source");
    }
    let cell = |r: &report::Entry, i: usize| match r.cells.get(i) {
        Some(s) => s.clone(),
        None => r.source.clone().unwrap_or_default(),
    };
    let widths: Vec<usize> = (0..heads.len())
        .map(|i| {
            shown
                .iter()
                .map(|r| chars(&cell(r, i)))
                .fold(chars(heads[i]), usize::max)
        })
        .collect();
    let iw = (t.rows.len().saturating_sub(1)).to_string().len().max(3);
    let row = |i: String, cells: Vec<Span<'static>>| {
        let mut spans = vec![format!("{pad}{i:>iw$}").fg(c.muted)];
        let last = cells.len().saturating_sub(1);
        for (k, s) in cells.into_iter().enumerate() {
            let gap = if k < last {
                widths[k].saturating_sub(s.width())
            } else {
                0
            };
            spans.extend(["  ".into(), s, " ".repeat(gap).into()]);
        }
        Line::from(spans)
    };
    out.push(row(
        "i".into(),
        heads.iter().map(|h| h.to_string().fg(c.muted)).collect(),
    ));
    for (i, r) in shown.iter().enumerate() {
        let cells = (0..heads.len()).map(|k| {
            let text = cell(r, k);
            match &r.node {
                Some(path) if Some(k) == t.link => {
                    let style = Style::new().fg(hue(c, p, path));
                    let link = p.merged.find_label(&text).is_some();
                    Span::styled(text, if link { style.underlined() } else { style })
                }
                _ => text.fg(c.muted),
            }
        });
        out.push(row(i.to_string(), cells.collect()));
    }
    if t.rows.len() > shown.len() {
        out.push(dim(
            c,
            format!("{pad}  … {} more", t.rows.len() - shown.len()),
        ));
    }
    out
}

/// Each API macro `indent` columns in, dim, with `sep` and its value; a value naming a node in
/// that node's colour, a label as a link. Lines go on under the macro's arguments.
fn api_rows(
    c: &Colors,
    p: &Project,
    calls: &[Call],
    sep: &str,
    indent: usize,
    width: usize,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for call in calls {
        let mut spans = vec![" ".repeat(indent).into(), call.call.clone().fg(c.muted)];
        if let Some(v) = &call.value {
            spans.push(sep.to_string().fg(c.muted));
            match (&call.node, v.split_once('(')) {
                (Some(path), Some((head, name))) => {
                    let style = Style::new().fg(hue(c, p, path));
                    let style = if head == "DT_NODELABEL" {
                        style.underlined()
                    } else {
                        style
                    };
                    spans.push(format!("{head}(").fg(c.muted));
                    spans.push(Span::styled(name.trim_end_matches(')').to_string(), style));
                    spans.push(")".fg(c.muted));
                }
                _ => spans.push(v.clone().fg(c.muted)),
            }
        }
        out.extend(wrap(Line::from(spans), width, Some(indent + 2)));
    }
    out
}
