//! The Sources block: view-only text with each row's file line number, rules across the whole
//! width, a cursor line, syntax colours, a find (`/`), and mouse placement and scrolling.

use std::ops::RangeInclusive;
use std::path::PathBuf;

use dtective::source::Span;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    Event, KeyCode as K, KeyModifiers as M, MouseButton, MouseEventKind as Mk,
};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span as Piece};
use ratatui::widgets::{Paragraph, Widget};

const TAB: usize = 4;

/// What a row shows: the file and 1-based line it comes from (none for a blank row), the
/// property it holds, whether it is the rule over a file's block, and the child node it leads to.
#[derive(Clone, Default)]
pub struct At {
    pub file: PathBuf,
    pub line: usize,
    pub prop: Option<String>,
    pub rule: bool,
    pub child: Option<String>,
}

#[derive(Clone, Default)]
pub struct Viewer {
    lines: Vec<String>,
    /// Per row, what it shows; a rule is drawn over the gutter as well.
    pub at: Vec<At>,
    /// The path of the node shown.
    pub node: String,
    /// Per row: (start, end, style), char columns.
    rows: Vec<Vec<(usize, usize, Style)>>,
    /// Per link, drawn underlined: its row and text.
    links: Vec<(usize, String)>,
    /// Rows drawn on a style over the whole width, such as the generated file's background.
    pub marked: Vec<(RangeInclusive<usize>, Style)>,
    /// Drawn over every row that holds the property under the cursor.
    pub prop_style: Style,
    /// A mark in the gutter's first column per row, such as a problem's `✗`.
    pub marks: Vec<(usize, Piece<'static>)>,
    /// The line numbers' colour.
    pub gutter: Color,
    /// Lines drawn above a row and under one, which the cursor never lands on: the node's names
    /// over its opening line, the macros of the cursor's property under its row.
    pub above: Option<(usize, Vec<Line<'static>>)>,
    pub below: Option<(usize, Vec<Line<'static>>)>,
    pub area: Rect,
    pub search: Option<String>,
    row: usize,
    /// The first row shown.
    pub top: usize,
    /// The first display column shown.
    left: usize,
}

impl Viewer {
    pub fn new(lines: Vec<String>) -> Self {
        Self {
            lines,
            ..Self::default()
        }
    }

    /// Each span in the style `style` gives its class and text; an underlined one is a link.
    pub fn set_spans(&mut self, spans: &[Span], style: impl Fn(&Span, &str) -> Style) {
        self.rows = vec![Vec::new(); self.lines.len()];
        self.links.clear();
        for s in spans {
            let line = self.lines.get(s.row);
            let text: String = line.map_or(String::new(), |l| {
                l.chars().take(s.end).skip(s.start).collect()
            });
            let style = style(s, &text);
            if style.add_modifier.contains(Modifier::UNDERLINED) {
                self.links.push((s.row, text));
            }
            if let Some(row) = self.rows.get_mut(s.row) {
                row.push((s.start, s.end, style));
            }
        }
    }

    /// `style` on chars `start..end` of `row`, over the syntax colours.
    pub fn add_style(&mut self, row: usize, start: usize, end: usize, style: Style) {
        if let Some(r) = self.rows.get_mut(row) {
            r.push((start, end, style));
        }
    }

    #[cfg(test)]
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn row(&self) -> usize {
        self.row
    }

    /// The text of row `r`.
    pub fn line(&self, r: usize) -> &str {
        self.lines.get(r).map_or("", String::as_str)
    }

    /// The first link on `row`.
    pub fn link(&self, row: usize) -> Option<&str> {
        self.links.iter().find(|l| l.0 == row).map(|l| l.1.as_str())
    }

    /// Put the cursor on `row` with the line above it at the top.
    pub fn jump(&mut self, row: usize) {
        self.row = row.min(self.lines.len().saturating_sub(1));
        self.top = self.row.saturating_sub(1);
    }

    /// Move the cursor `d` rows and keep it in view.
    fn go(&mut self, d: isize) {
        let last = self.lines.len().saturating_sub(1);
        self.row = self.row.saturating_add_signed(d).min(last);
        self.top = self.top.min(self.row);
        self.show_cursor();
    }

    /// The cursor row, with the lines under it, in view.
    pub fn show_cursor(&mut self) {
        let h = usize::from(self.area.height.max(1));
        // Scroll only as far as the cursor row and a third of the screen of the lines under it
        // need: lines under a property that do not fit run off the bottom instead of pushing the
        // rows above the cursor out of view.
        let under = notes(&self.below, self.row).len();
        let want = under.min(h / 3);
        while self.top < self.row && self.height(self.top..=self.row) - under + want > h {
            self.top += 1;
        }
        self.fill();
    }

    /// The first row of the cursor's property in the block that holds the cursor.
    pub fn prop_start(&self) -> usize {
        let prop = self.at.get(self.row).and_then(|a| a.prop.as_ref());
        (0..=self.row)
            .rev()
            .take_while(|&r| prop.is_some() && self.at[r].prop.as_ref() == prop && !self.at[r].rule)
            .last()
            .unwrap_or(self.row)
    }

    /// No empty lines under the last row while rows above the top would fit there, as when the
    /// lines under a property go away.
    fn fill(&mut self) {
        let (h, last) = (
            usize::from(self.area.height.max(1)),
            self.lines.len().saturating_sub(1),
        );
        while self.top > 0 && self.height(self.top - 1..=last) <= h {
            self.top -= 1;
        }
    }

    /// The lines that rows `rows` take on screen, with the lines above and under them.
    fn height(&self, rows: RangeInclusive<usize>) -> usize {
        let notes = rows
            .clone()
            .map(|r| notes(&self.above, r).len() + notes(&self.below, r).len());
        rows.count() + notes.sum::<usize>()
    }

    /// What each of `h` screen rows from the top shows: a row, with the line above or under it
    /// drawn there instead when there is one.
    fn screen(&self, h: usize) -> Vec<(usize, Option<&Line<'static>>)> {
        let mut out = Vec::new();
        for r in self.top..self.lines.len() {
            if out.len() >= h {
                break;
            }
            out.extend(notes(&self.above, r).iter().map(|l| (r, Some(l))));
            out.push((r, None));
            out.extend(notes(&self.below, r).iter().map(|l| (r, Some(l))));
        }
        out.truncate(h);
        out
    }

    /// The width of the line numbers' column.
    pub fn gutter(&self) -> u16 {
        let num = |a: &At| (!a.rule && a.line > 0).then_some(a.line);
        let w = self.at.iter().filter_map(num).max().unwrap_or(0);
        w.to_string().len() as u16 + 2
    }

    /// Row `r` with tabs expanded, syntax colours, find matches reversed.
    fn styled(&self, r: usize) -> Line<'static> {
        let line = &self.lines[r];
        let mut st = vec![Style::new(); line.chars().count()];
        for &(s, e, style) in self.rows.get(r).into_iter().flatten() {
            st.iter_mut()
                .take(e)
                .skip(s)
                .for_each(|x| *x = x.patch(style));
        }
        let q = self.search.as_deref().filter(|q| !q.is_empty());
        for (i, q) in q.into_iter().flat_map(|q| line.match_indices(q)) {
            let s = line[..i].chars().count();
            let hit = st.iter_mut().skip(s).take(q.chars().count());
            hit.for_each(|x| *x = x.add_modifier(Modifier::REVERSED));
        }
        let (mut out, mut w): (Vec<Piece>, usize) = (Vec::new(), 0);
        for (c, style) in line.chars().zip(st) {
            let t = match c {
                '\t' => " ".repeat(TAB - w % TAB),
                c => c.to_string(),
            };
            w += t.chars().count();
            match out.last_mut() {
                Some(p) if p.style == style => p.content.to_mut().push_str(&t),
                _ => out.push(Piece::styled(t, style)),
            }
        }
        Line::from(out)
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        self.area = area;
        let gutter = self.gutter();
        let screen = self.screen(usize::from(area.height));
        let row = |i: usize| Rect {
            y: area.y + i as u16,
            height: 1,
            ..area
        };
        let body = |r: Rect| Rect {
            x: r.x + gutter,
            width: r.width.saturating_sub(gutter),
            ..r
        };
        let prop = |r: usize| self.at.get(r).and_then(|a| a.prop.as_ref());
        for (i, &(r, note)) in screen.iter().enumerate() {
            let (at, a) = (row(i), self.at.get(r));
            let line = || match r == self.row {
                true => self.styled(r).underlined(),
                false => self.styled(r),
            };
            match note {
                Some(note) => note.clone().render(body(at), buf),
                // A rule spans the whole width, the gutter too, and never scrolls sideways.
                None if a.is_some_and(|a| a.rule) => line().render(
                    Rect {
                        x: at.x + 1,
                        width: at.width.saturating_sub(1),
                        ..at
                    },
                    buf,
                ),
                None => {
                    if let Some(n) = a.map(|a| a.line).filter(|&n| n > 0) {
                        let w = usize::from(gutter - 2);
                        Line::from(format!(" {n:>w$} "))
                            .fg(self.gutter)
                            .render(at, buf);
                    }
                    Paragraph::new(line())
                        .scroll((0, self.left as u16))
                        .render(body(at), buf);
                    if prop(r).is_some() && prop(r) == prop(self.row) {
                        buf.set_style(at, self.prop_style);
                    }
                }
            }
            for (_, style) in self.marked.iter().filter(|(rows, _)| rows.contains(&r)) {
                buf.set_style(at, *style);
            }
            if let (None, Some((_, m))) = (note, self.marks.iter().find(|(m, _)| *m == r)) {
                buf[(area.x, at.y)]
                    .set_symbol(&m.content)
                    .set_style(m.style);
            }
        }
    }

    /// Up, Down, PageUp, PageDown, Home, End move the cursor line; Left and Right scroll sideways;
    /// while `search` is set, keys type the find; the mouse places the cursor and scrolls.
    pub fn handle(&mut self, ev: &Event) {
        let key = match ev {
            Event::Key(k) => *k,
            Event::Mouse(m) => {
                let last = self.lines.len().saturating_sub(1);
                match m.kind {
                    Mk::Down(MouseButton::Left) => {
                        let y = usize::from(m.row.saturating_sub(self.area.y));
                        let screen = self.screen(usize::from(self.area.height));
                        if let Some(s) = screen.get(y).or(screen.last()) {
                            self.row = s.0;
                        }
                    }
                    Mk::ScrollDown => {
                        self.top = (self.top + 3).min(last);
                        self.fill();
                    }
                    Mk::ScrollUp => self.top = self.top.saturating_sub(3),
                    _ => {}
                }
                return;
            }
            _ => return,
        };
        let ctrl = key.modifiers.contains(M::CONTROL);
        if let Some(q) = &mut self.search {
            match key.code {
                K::Esc => self.search = None,
                K::Enter => self.find(1),
                K::Backspace => drop(q.pop()),
                K::Char(c) if !ctrl => q.push(c),
                _ => {}
            }
            if matches!(key.code, K::Backspace | K::Char(_)) {
                self.find(0);
            }
            return;
        }
        let page = self.area.height.max(2) as isize - 1;
        match key.code {
            K::Up => self.go(-1),
            K::Down => self.go(1),
            K::PageUp => self.go(-page),
            K::PageDown => self.go(page),
            K::Home => self.go(isize::MIN / 2),
            K::End => self.go(isize::MAX / 2),
            K::Left => self.left = self.left.saturating_sub(8),
            K::Right => self.left += 8,
            _ => {}
        }
    }

    /// Put the cursor on the first line holding the query, `from` rows on from the cursor, wrapping.
    fn find(&mut self, from: usize) {
        let Some(q) = self.search.as_deref().filter(|q| !q.is_empty()) else {
            return;
        };
        let n = self.lines.len();
        let rows = (0..n).map(|i| (self.row + from + i) % n);
        if let Some(r) = rows.into_iter().find(|&r| self.lines[r].contains(q)) {
            self.go(r as isize - self.row as isize);
        }
    }
}

/// The lines of `n` at row `r`.
fn notes<'a>(n: &'a Option<(usize, Vec<Line<'static>>)>, r: usize) -> &'a [Line<'static>] {
    n.as_ref()
        .filter(|(at, _)| *at == r)
        .map_or(&[], |(_, l)| l)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyModifiers, MouseEvent};

    /// A click under the last row shown, such as on the bottom border, stays on the screen.
    #[test]
    fn click_below_the_rows_stays_on_screen() {
        let mut v = Viewer::new((0..100).map(|i| i.to_string()).collect());
        v.area = Rect::new(0, 1, 20, 5);
        let click = |row| {
            Event::Mouse(MouseEvent {
                kind: Mk::Down(MouseButton::Left),
                column: 2,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        v.handle(&click(6));
        assert_eq!(v.row(), 4);
        v.handle(&click(2));
        assert_eq!(v.row(), 1);
    }
}
