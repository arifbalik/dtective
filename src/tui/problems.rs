//! The Problems panel (`p`): binding and reference checks, dtc's messages and the devicetree errors
//! of a build log in one list, grouped by kind, each with the source line to fix. A build error
//! opens a popup that explains it.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use crate::tui::config::Colors;
use dtective::check::{Check, Problem, Severity};
use dtective::explain::Explained;
use dtective::project::Done;
use dtective::report::{self, ProblemRow, Problems};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::{App, Popup, chars, dim, fit, wrap};

#[derive(Default)]
pub(super) struct State {
    pub(super) open: bool,
    sel: usize,
    /// The first line shown.
    top: usize,
    /// The problems found so far.
    pub(super) report: Problems,
    /// dtc and the build log, which run in the background.
    pub(super) running: Option<Receiver<Done>>,
}

impl App {
    /// Check the merged tree, then scan the kernel bindings, run dtc and explain the build log in
    /// the background.
    pub(super) fn check(&mut self) {
        let (tx, rx) = mpsc::channel();
        if let Some(scan) = self.p.binding_scan() {
            let tx = tx.clone();
            std::thread::spawn(move || drop(tx.send(scan())));
        }
        let slow = self.p.check();
        if let Some(s) = dtective::linux_used::scan(&self.p) {
            let tx = tx.clone();
            std::thread::spawn(move || drop(tx.send(s.run(true))));
        }
        std::thread::spawn(move || slow.run(|d| drop(tx.send(d))));
        self.problems.running = Some(rx);
        self.refresh();
    }

    /// Take what the background thread has sent.
    pub(super) fn poll_checks(&mut self) {
        let Some(rx) = &self.problems.running else {
            return;
        };
        let mut got = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(d) => got.push(d),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.problems.running = None;
                    break;
                }
            }
        }
        for d in got {
            // The text colours names by the kinds the kernel bindings give.
            let kinds = matches!(d, Done::Bindings(_));
            self.p.take(d);
            self.refresh();
            if kinds {
                self.retext();
            }
        }
    }

    /// The worst problem on the text cursor's line; with `fixable`, the worst that has a fix.
    pub(super) fn cursor_problem(&self, fixable: bool) -> Option<&Problem> {
        let a = self.txt.at.get(self.txt.row()).filter(|a| !a.rule)?;
        let here = Some((a.file.clone(), a.line));
        let all = self
            .p
            .all_problems()
            .filter(|p| !fixable || p.edit.is_some());
        all.filter(|p| self.problem_lines(p).contains(&here))
            .min_by_key(|p| p.severity)
    }

    /// The lines a problem points at, as file and 1-based line: its row of the merged text and
    /// the line its `at` names. One that names no node, such as an overlay the build did not
    /// read, has none.
    pub(super) fn problem_lines(&self, p: &Problem) -> [Option<(PathBuf, usize)>; 2] {
        if p.node.is_empty() {
            return [None, None];
        }
        let at = p.at.as_ref().map(|o| (self.p.full(&o.file), o.line));
        [Some((self.p.dts.clone(), p.row + 1)), at]
    }

    pub(super) fn refresh(&mut self) {
        self.problems.report = report::problems(&self.p);
        self.nodes.forget();
        // The Files rows show the problems too, Kconfig and Context the scans.
        self.files.sources.take();
        self.reports.take();
        let n = self.problems.report.rows.len();
        self.problems.sel = self.problems.sel.min(n.saturating_sub(1));
    }

    /// The node's worst problem: its severity and message.
    pub(super) fn worst_problem(&self, path: &str) -> Option<(Severity, &str)> {
        let r = self.problems.report.worst(path)?;
        Some((r.severity, &r.message))
    }

    /// `✗ 2 ▲ 4` for the status line, empty when there is nothing.
    pub(super) fn problem_counts(&self) -> Vec<Span<'static>> {
        let (c, (e, w)) = (&self.cfg.colors, self.problems.report.counts());
        let mut out = Vec::new();
        if e > 0 {
            out.push(format!("✗ {e} ").fg(c.error));
        }
        if w > 0 {
            out.push(format!("▲ {w} ").fg(c.warning));
        }
        if !out.is_empty() {
            out.push("p problems  ".fg(c.muted));
        }
        out
    }

    pub(super) fn draw_problems(&mut self, f: &mut Frame, area: Rect) {
        // The counts are on the status line.
        let block = Block::bordered()
            .title(" Problems ".bold())
            .border_style(self.cfg.colors.accent);
        let inner = block.inner(area);
        f.render_widget(Clear, area);
        f.render_widget(block, area);
        let (p, c) = (&self.problems, &self.cfg.colors);
        let (lines, at) = problem_list(c, &p.report, inner.width as usize, Some(p.sel));
        let (h, top) = (inner.height as usize, &mut self.problems.top);
        if at.0 < *top + 2 {
            *top = at.0.saturating_sub(2);
        } else if at.0 + at.1 > *top + h {
            *top = (at.0 + at.1).saturating_sub(h).min(at.0);
        }
        let para = Paragraph::new(self.link_lines(lines)).scroll((self.problems.top as u16, 0));
        f.render_widget(para, inner);
    }

    /// The panel's own keys; false for the rest.
    pub(super) fn problems_key(&mut self, key: KeyEvent) -> bool {
        let p = &mut self.problems;
        let last = p.report.rows.len().saturating_sub(1);
        match key.code {
            K::Up => p.sel = p.sel.saturating_sub(1),
            K::Down => p.sel = (p.sel + 1).min(last),
            K::PageUp => p.sel = p.sel.saturating_sub(10),
            K::PageDown => p.sel = (p.sel + 10).min(last),
            K::Home => p.sel = 0,
            K::End => p.sel = last,
            K::Esc | K::Char('p') => p.open = false,
            K::Enter => match p.report.rows.get(p.sel).map(|r| r.build) {
                Some(Some(i)) => self.popup = Popup::Build(i),
                Some(None) => self.go_to_problem(),
                None => {}
            },
            K::Char('e') => self.edit_problem(),
            _ => return false,
        }
        true
    }

    /// Select the selected row's node in the tree and close the panel.
    fn go_to_problem(&mut self) {
        let Some(node) = self
            .problems
            .report
            .rows
            .get(self.problems.sel)
            .map(|r| r.node.clone())
        else {
            return;
        };
        if self.p.merged.find_path(&node).is_none() {
            self.status = match node.is_empty() {
                true => "this error names no node".into(),
                false => format!("{node}: not in the merged tree"),
            };
            return;
        }
        self.follow(&node);
    }

    fn edit_problem(&mut self) {
        if let Some(r) = self.problems.report.rows.get(self.problems.sel) {
            self.edit_at(r.file.clone(), r.line);
        }
    }

    /// The build error popup: Enter goes to the node, `e` edits the fix, ↑↓ step through errors.
    pub(super) fn build_key(&mut self, i: usize, key: KeyEvent) {
        self.popup = Popup::None;
        let rows = &self.problems.report.rows;
        let to = |j: usize| rows.iter().position(|r| r.build == Some(j));
        // A refused pin is told on its conflict's row and has none of its own.
        let shown: Vec<usize> = rows.iter().filter_map(|r| r.build).collect();
        match key.code {
            K::Enter => self.go_to_problem(),
            K::Char('e') => self.edit_problem(),
            K::Up | K::Down => {
                let j = match key.code {
                    K::Up => shown.iter().rfind(|&&j| j < i),
                    _ => shown.iter().find(|&&j| j > i),
                };
                let j = j.copied().unwrap_or(i);
                self.problems.sel = to(j).unwrap_or(self.problems.sel);
                self.popup = Popup::Build(j);
            }
            _ => {}
        }
    }

    /// The popup's text: the log line, the decoding, the checks and the fix.
    pub(super) fn build_lines(&self, i: usize) -> Vec<Line<'static>> {
        let Some(e) = self.p.explained.iter().flatten().flatten().nth(i) else {
            return Vec::new();
        };
        let shown: Vec<usize> = (self.problems.report.rows.iter())
            .filter_map(|r| r.build)
            .collect();
        let (k, n) = (shown.iter().position(|&j| j == i).unwrap_or(i), shown.len());
        let log = self.p.log.as_deref().map(|l| self.p.rel(l));
        let (log, what) = match e.severity {
            Some(_) => (Some(self.p.log_name()), "message"),
            None => (log, "error"),
        };
        let c = &self.cfg.colors;
        let mut out = vec![
            dim(
                c,
                format!(
                    "{}:{}   {what} {} of {n}",
                    log.unwrap_or_default(),
                    e.line,
                    k + 1
                ),
            ),
            Line::from(e.raw[0].clone()),
            Line::default(),
        ];
        out.extend(explained(c, e, &|f| self.p.rel(f)));
        out
    }

    /// Footer keys while the panel or the build popup is open.
    pub(super) fn problem_keys(&self) -> Option<Vec<(String, &'static str)>> {
        let keys = match self.popup {
            Popup::Build(_) => vec![
                ("Enter", "go to node"),
                ("e", "edit the fix in your editor"),
                (
                    "↑↓",
                    if self.p.zephyr() {
                        "other errors"
                    } else {
                        "other lines"
                    },
                ),
                ("Esc", "close"),
            ],
            Popup::None if self.problems.open => {
                let quit = self.cfg.keys.named("Quit").find(|k| k.starts_with("Ctrl-"));
                let close = self
                    .cfg
                    .keys
                    .named("Problems")
                    .chain(self.cfg.keys.named("Close"));
                return Some(vec![
                    (quit.unwrap_or_default().into(), "quit"),
                    ("↑↓".into(), "problem"),
                    (
                        "Enter".into(),
                        match self.p.zephyr() {
                            true => "go to node, explain a build error",
                            false => "go to node, explain a log line",
                        },
                    ),
                    ("e".into(), "edit in your editor"),
                    (close.collect::<Vec<_>>().join(" "), "close"),
                ]);
            }
            _ => return None,
        };
        Some(keys.into_iter().map(|(k, w)| (k.into(), w)).collect())
    }
}

/// The panel's lines `width` wide: what was checked, then the problems by group, `sel` reversed
/// with its why, fix and the line to fix below it; without `sel` every row has them and the
/// messages are not cut. Also where `sel`'s lines start and how many there are.
pub(super) fn problem_list(
    c: &Colors,
    r: &Problems,
    width: usize,
    sel: Option<usize>,
) -> (Vec<Line<'static>>, (usize, usize)) {
    let nw = (r.rows.iter())
        .map(|r| chars(&r.who))
        .max()
        .unwrap_or(0)
        .min(16);
    let mut lines = Vec::new();
    if !r.checked.is_empty() {
        let checked = dim(c, format!("checked: {}", r.checked.join(" · ")));
        lines = wrap(checked, width, None);
        lines.push(Line::default());
    }
    if r.rows.is_empty() {
        lines.push(dim(c, "no problems found"));
    }
    let mut at = (0, 0);
    for (i, row) in r.rows.iter().enumerate() {
        if i == 0 || r.rows[i - 1].group != row.group {
            let n = r.rows.iter().filter(|x| x.group == row.group).count();
            lines.push(Line::from(format!("{} · {n}", row.group).bold()));
        }
        // The node is in its own column.
        let who = format!("{} ", row.who);
        let message = row.message.strip_prefix(&who).unwrap_or(&row.message);
        let (room, place) = match sel {
            Some(_) => {
                let avail = width.saturating_sub(nw + 9);
                let pmax = avail.saturating_sub(chars(message).min(avail / 2));
                let place = fit_left(&row.place, pmax.max(avail.min(20)));
                let room = avail.saturating_sub(chars(&place));
                (room, place)
            }
            None => (chars(message), row.place.clone()),
        };
        let line = Line::from(vec![
            "  ".into(),
            mark(c, row.severity),
            " ".into(),
            format!("{:nw$}  ", fit(&row.who, nw))
                .fg(c.family(row.family))
                .bold(),
            format!("{:room$}  ", fit(message, room)).into(),
            place.fg(c.muted),
        ]);
        match sel {
            Some(s) if s != i => {
                lines.push(line);
                continue;
            }
            Some(_) => {
                at.0 = lines.len();
                lines.push(line.patch_style(Modifier::REVERSED));
            }
            None => lines.push(line),
        }
        lines.extend(details(c, row, width));
        at.1 = lines.len() - at.0;
    }
    (lines, at)
}

/// `s` trimmed from the left to at most `max` chars with a leading `…` so the file name and line
/// stay visible.
fn fit_left(s: &str, max: usize) -> String {
    let len = chars(s);
    if len <= max {
        return s.to_string();
    }
    if max <= 1 {
        return "…".into();
    }
    let skip = len - (max - 1);
    format!("…{}", s.chars().skip(skip).collect::<String>())
}

/// Why, fix and the line to fix with a caret, below a row.
fn details(c: &Colors, r: &ProblemRow, width: usize) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for (name, text) in [("why", &r.why), ("fix", &r.fix)] {
        if !text.is_empty() {
            let line = Line::from(vec![
                format!("      {name:5}").fg(c.muted),
                text.clone().into(),
            ]);
            out.extend(wrap(line, width, Some(11)));
        }
    }
    let line = read_line(&r.file, r.line);
    let style = mark(c, r.severity).style;
    out.extend(quote(
        c,
        style,
        line.as_deref(),
        r.line,
        &r.needle,
        &r.message,
        width,
    ));
    match (r.build, r.group) {
        (Some(_), Check::Boot) => out.push(dim(c, "      Enter explains this log line")),
        (Some(_), _) => out.push(dim(c, "      Enter explains this build error")),
        _ => {}
    }
    out.push(Line::default());
    out
}

/// A build log error below its log line: the decoding, the checks and the fix with its line
/// quoted, each file named by `rel`.
pub(super) fn explained(
    c: &Colors,
    e: &Explained,
    rel: &dyn Fn(&Path) -> String,
) -> Vec<Line<'static>> {
    let loc = |file: &Path, line| format!("{}:{line}", rel(file));
    let mut out = vec![
        Line::from("Decoded".bold()),
        Line::from(vec![
            format!("  {}  ", e.symbol).fg(c.directive),
            e.meaning.clone().into(),
        ]),
    ];
    let kv = |k: &str, v: String| Line::from(vec![format!("  {k:10}").fg(c.muted), v.into()]);
    if let Some(node) = &e.node {
        let labels: Vec<String> = e.labels.iter().map(|l| format!("&{l}")).collect();
        out.push(kv("node", format!("{node} {}", labels.join(" "))));
    }
    if let Some(u) = &e.used_at {
        let text = u.text.clone().unwrap_or_default();
        out.push(kv("used at", format!("{}  {text}", loc(&u.file, u.line))));
    }
    if !e.checks.is_empty() {
        out.extend([Line::default(), Line::from("Checks".bold())]);
    }
    for ch in &e.checks {
        let (mark, color) = match ch.ok {
            true => ("  ● ", c.ok),
            false => ("  ✗ ", c.error),
        };
        let at = (ch.at.as_ref())
            .map(|a| loc(&a.file, a.line))
            .unwrap_or_default();
        out.push(Line::from(vec![
            mark.fg(color),
            format!("{}  ", ch.what).into(),
            at.fg(c.muted),
        ]));
    }
    if let Some(fix) = &e.fix {
        let at = &fix.at;
        out.extend([
            Line::default(),
            Line::from(vec!["Fix   ".bold(), fix.what.clone().into()]),
            kv("edit", loc(&at.file, at.line)),
        ]);
        let text = read_line(&at.file, at.line).or(at.text.clone());
        let needle = e.prop.clone().unwrap_or_default();
        let style = Style::new().fg(c.error);
        out.extend(quote(
            c,
            style,
            text.as_deref(),
            at.line,
            &needle,
            &fix.what,
            usize::MAX,
        ));
    }
    out
}

/// The mark of a problem of severity `s`, in its colour.
pub(super) fn mark(c: &Colors, s: Severity) -> Span<'static> {
    match s {
        Severity::Error => "✗".fg(c.error),
        Severity::Warning => "▲".fg(c.warning),
        Severity::Note => "○".fg(c.muted),
    }
}

/// The 1-based `line` of `file`, tabs as four spaces.
fn read_line(file: &Path, line: usize) -> Option<String> {
    let text = fs::read_to_string(file).ok()?;
    let l = text.lines().nth(line.checked_sub(1)?)?;
    Some(l.replace('\t', "    "))
}

/// The line numbered `n` with a caret under `needle` (else its first word) and `note` after it,
/// both in `style`. When wider than `width`, each continuation keeps the gutter bar and the caret
/// sits on the wrapped line that holds `needle`.
fn quote(
    c: &Colors,
    style: Style,
    text: Option<&str>,
    n: usize,
    needle: &str,
    note: &str,
    width: usize,
) -> Vec<Line<'static>> {
    let Some(text) = text else {
        return Vec::new();
    };
    let found = (!needle.is_empty()).then(|| text.find(needle)).flatten();
    let col = found.unwrap_or(text.len() - text.trim_start().len());
    let gutter = format!("  {n:>6} │ ");
    let blank = format!("  {:>6} │ ", "");
    let gw = chars(&gutter);
    let body = width.saturating_sub(gw);
    if width == usize::MAX
        || body < 12
        || (chars(text) <= body && chars(&text[..col]) + 2 + chars(note) <= body)
    {
        let pad = " ".repeat(chars(&text[..col]));
        return vec![
            Line::default(),
            Line::from(vec![gutter.fg(c.muted), text.to_string().into()]),
            Line::from(vec![
                blank.fg(c.muted),
                Span::styled(format!("{pad}^ {note}"), style),
            ]),
        ];
    }
    let chunks: Vec<String> = wrap(Line::from(text.to_string()), body, Some(0))
        .into_iter()
        .map(|l| l.to_string())
        .collect();
    let (mut at, mut where_caret) = (0usize, (chunks.len().saturating_sub(1), 0usize));
    for (i, ch) in chunks.iter().enumerate() {
        let pos = text[at..].find(ch.as_str()).map_or(at, |o| at + o);
        let end = pos + ch.len();
        if col <= end {
            where_caret = (i, chars(&text[pos..col.max(pos)]));
            break;
        }
        at = end;
    }
    let mut out = vec![Line::default()];
    for (i, ch) in chunks.iter().enumerate() {
        let lead = if i == 0 { &gutter } else { &blank };
        out.push(Line::from(vec![
            lead.clone().fg(c.muted),
            ch.clone().into(),
        ]));
        if i == where_caret.0 {
            let pad = " ".repeat(where_caret.1.min(body.saturating_sub(2)));
            let room = body.saturating_sub(chars(&pad) + 2);
            if room >= 12 {
                let lines = wrap(Line::from(note.to_string()), room, Some(0));
                for (j, nl) in lines.into_iter().enumerate() {
                    let mark = if j == 0 { "^ " } else { "  " };
                    out.push(Line::from(vec![
                        blank.clone().fg(c.muted),
                        Span::styled(format!("{pad}{mark}{nl}"), style),
                    ]));
                }
            } else {
                out.push(Line::from(vec![
                    blank.clone().fg(c.muted),
                    Span::styled(format!("{pad}^"), style),
                ]));
                for nl in wrap(Line::from(note.to_string()), body, Some(0)) {
                    out.push(Line::from(vec![
                        blank.clone().fg(c.muted),
                        Span::styled(nl.to_string(), style),
                    ]));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::tests::{FIXTURE, area, draw, has, press, settle, text};
    use super::*;
    use crate::tui::config::{Block as B, Config};
    use dtective::explain::{self, Context};
    use dtective::source;
    use ratatui::buffer::Buffer;

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

    /// `file` opened alone, with Zephyr's bindings when `bindings`, once the background thread is
    /// done, the Problems panel open; `None` without a Zephyr tree for the bindings.
    fn open(file: &str, log: Option<PathBuf>, bindings: bool) -> Option<App> {
        let mut cfg = Config::default();
        if bindings {
            cfg.zephyr.base = Some(super::super::tests::workspace()?.join("zephyr"));
        }
        let mut app = App::open(Path::new(file), log, cfg).unwrap();
        settle(&mut app);
        press(&mut app, K::Char('p'));
        Some(app)
    }

    /// The screen at 160x45 and the panel's part of it, right of the Nodes block.
    fn screen(app: &mut App) -> (Buffer, String) {
        let buf = draw(app, 160, 45);
        let x = area(app, B::Nodes).right();
        let panel = text(&buf, Rect::new(x, 1, 160 - x, 42));
        (buf, panel)
    }

    /// The MP135 tree: the dtsi's /chosen names the disabled crc, and the board gives two pins
    /// and a stretch of SYSRAM to two users each.
    #[test]
    fn problems_on_the_real_tree() {
        let Some(mut app) = open(FIXTURE, None, true) else {
            return;
        };
        let (buf, panel) = screen(&mut app);
        has(
            &panel,
            &[
                "┌ Problems ─",
                "checked: bindings, references · dtc",
                "reference · 1",
                "▲ chosen     zephyr,crc points to disabled crc",
                "conflict · 3",
                "✗ eth1       PF6 is also spi5's pin (NSS)",
                "▲ eth_ram    overlaps sysram at 0x2fff8000",
                "zephyr/dts/arm/st/mp13/stm32mp13.dtsi:22",
                "why  Zephyr makes devices only for okay nodes, so crc has none.",
                "fix  if code reads zephyr,crc: enable it with `&crc { status = \"okay\"; };`",
                "zephyr,crc = &crc;",
                "^ chosen zephyr,crc points to disabled crc",
            ],
        );
        assert!(!panel.contains("binding ·") && !panel.contains("dtc ·"));
        has(&text(&buf, area(&app, B::Nodes)), &["chosen ▲"]);
        has(
            &text(&buf, Rect::new(0, 43, 160, 1)),
            &["✗ 2 ▲ 2 p problems"],
        );

        // Enter selects the node and closes the panel.
        press(&mut app, K::Enter);
        assert!(!app.problems.open);
        assert_eq!(app.selected().unwrap().path, "/chosen");
    }

    /// The six faults of the checks, dtc's unknown label and a build error, grouped, each with
    /// its place; the selected one expanded; `e` opens it; Enter goes to its node.
    #[test]
    fn faults_grouped_with_details() {
        let faults = format!("{FIXTURES}/faults.dts");
        let log = PathBuf::from(format!("{FIXTURES}/logs/a-console-off.log"));
        let Some(mut app) = open(&faults, Some(log), true) else {
            return;
        };
        let (_, panel) = screen(&mut app);
        let src = fs::read_to_string(&faults).unwrap();
        let line = |s: &str| src.lines().position(|l| l.contains(s)).unwrap() + 1;
        has(
            &panel,
            &[
                "┌ Problems ─",
                "binding · 2",
                "✗ uart4   parity \"bogus\" not in enum",
                "app/boards/stm32mp135f_dk.overlay:14",
                "why",
                "fix",
                &format!("{:>6} │ ", line("parity = \"bogus\"")),
                "^ parity \"bogus\" not in enum",
                "reference · 4",
                "▲ chosen  zephyr,console points to disabled uart5",
                "✗ chosen  &spi9 unknown label",
                "dtc · 1",
                "path_references: Reference to non-existent node or label \"spi9\"",
                "build · 1",
                "__device_dts_ord_59: device object of dependency ordinal 59",
            ],
        );

        // The next row expands instead; `e` opens the line to fix (the file itself, opened alone).
        press(&mut app, K::Down);
        let (_, panel) = screen(&mut app);
        assert!(!panel.contains("^ parity"));
        has(&panel, &["^ usart1 missing required resets"]);
        app.cfg.editor = Some("ed {line} {file}".into());
        press(&mut app, K::Char('e'));
        let (_, file, at) = app.launch.take().unwrap();
        assert_eq!(file, Path::new(&faults));
        assert_eq!(at, line("in app/boards/stm32mp135f_dk.overlay:21"));

        press(&mut app, K::Enter);
        assert!(!app.problems.open);
        assert_eq!(app.selected().unwrap().path, "/soc/serial@4c000000");
        let (buf, _) = screen(&mut app);
        has(
            &text(&buf, area(&app, B::Nodes)),
            &["usart1: serial@4c000000 ✗"],
        );
    }

    /// A build error from a real log, checked against the build it came from: the popup decodes
    /// it, shows the checks and quotes the overlay line to fix.
    #[test]
    fn build_error_popup() {
        let logs = format!("{FIXTURES}/logs");
        let app_dir = format!("{logs}/apps/a-console-off");
        let overlay = PathBuf::from(format!("{app_dir}/boards/stm32mp135f_dk.overlay"));
        let dts = fs::read_to_string(FIXTURE).unwrap().replace(
            r#"status = "okay";                             /* in zephyr/boards/st/stm32mp135f_dk/stm32mp135f_dk.dts:166 */"#,
            r#"status = "disabled";                         /* in apps/a-console-off/boards/stm32mp135f_dk.overlay:4 */"#,
        );
        let doc = source::parse(&dts);
        let header = fs::read_to_string(format!("{logs}/devicetree_generated.h")).unwrap();
        let ctx = Context {
            labels: doc.walk().flat_map(|n| n.labels.clone()).collect(),
            doc,
            ords: explain::ords(&header),
            root: PathBuf::from(&logs),
            overlays: vec![overlay.clone()],
            ..Context::default()
        };
        let log = fs::read_to_string(format!("{logs}/a-console-off.log")).unwrap();
        let log = log.replace("/ws/apps", &format!("{logs}/apps"));
        let mut app = open(FIXTURE, None, false).unwrap();
        // The workspace of the log, so the popup names files alike wherever the checkout is.
        app.p.root = Some(PathBuf::from(&logs));
        app.p.log = Some(format!("{logs}/a-console-off.log").into());
        app.p.explained = Some(Ok(explain::explain(&log, &ctx)));
        app.refresh();
        press(&mut app, K::End);
        let (_, panel) = screen(&mut app);
        has(
            &panel,
            &["build · 1", "✗ uart4", "Enter explains this build error"],
        );

        press(&mut app, K::Enter);
        assert!(matches!(app.popup, Popup::Build(0)));
        let (buf, _) = screen(&mut app);
        let popup = text(&buf, Rect::new(0, 1, 160, 42));
        has(
            &popup,
            &[
                "Build error explained",
                "a-console-off.log:11   error 1 of 1",
                "error: '__device_dts_ord_59' undeclared here",
                "__device_dts_ord_59  device object of dependency ordinal 59",
                "node      /soc/serial@40010000 &uart4",
                "used at   ",
                "DT_CHOSEN(zephyr_console)",
                "● chosen zephyr,console = &uart4",
                "✗ status \"disabled\"",
                "Fix   set status = \"okay\"",
                "  edit      apps/a-console-off/boards/stm32mp135f_dk.overlay:4",
                "     4 │ ",
                "^ set status = \"okay\"",
            ],
        );
        let keys = text(&buf, Rect::new(0, 44, 160, 1));
        has(&keys, &["Enter go to node", "e edit the fix"]);

        // `e` opens the overlay line; Enter goes to the node and closes popup and panel.
        app.cfg.editor = Some("ed {line} {file}".into());
        press(&mut app, K::Char('e'));
        let (_, file, line) = app.launch.take().unwrap();
        assert_eq!((file, line), (overlay, 4));
        press(&mut app, K::Enter);
        press(&mut app, K::Enter);
        assert!(matches!(app.popup, Popup::None) && !app.problems.open);
        assert_eq!(app.selected().unwrap().labels, ["uart4"]);
    }

    /// A kernel log on a kernel blob: the refused pin on its conflict's row, the other lines in
    /// the boot group, and the popup that steps over the pin that has no row of its own.
    #[test]
    fn kernel_log_lines() {
        let dir = format!("{FIXTURES}/linux/dmesg");
        let log = PathBuf::from(format!("{dir}/boot.log"));
        let mut app = open(&format!("{dir}/board.dtb"), Some(log), false).unwrap();
        let (_, panel) = screen(&mut app);
        has(
            &panel,
            &[
                "The kernel refused it too:",
                "boot · 7",
                "▲ usbotg  490",
                "○ pmic",
                "boot.log:12",
            ],
        );
        assert!(!panel.contains("PA9 is &dcmipp's"), "{panel}");
        let checked = app.problems.report.checked.last().unwrap();
        assert!(
            checked.ends_with("boot.log (1 line names no node of this tree)"),
            "{checked}"
        );
        // The OF line is the first boot row and the first line explained.
        press(&mut app, K::Down);
        let (_, panel) = screen(&mut app);
        has(&panel, &["Enter explains this log line"]);
        press(&mut app, K::Enter);
        assert!(matches!(app.popup, Popup::Build(0)));
        let (buf, _) = screen(&mut app);
        let popup = text(&buf, Rect::new(0, 1, 160, 42));
        has(
            &popup,
            &["Kernel log line explained", "boot.log:3   message 1 of 7"],
        );
        // Down skips the refused pin, the third line explained, told on the conflict's row.
        press(&mut app, K::Down);
        press(&mut app, K::Down);
        assert!(matches!(app.popup, Popup::Build(3)));
        let (buf, _) = screen(&mut app);
        has(&text(&buf, Rect::new(0, 1, 160, 42)), &["message 3 of 7"]);
        press(&mut app, K::Up);
        assert!(matches!(app.popup, Popup::Build(1)));
    }

    #[test]
    fn quote_wraps_long_log_line_keeping_gutter_and_caret() {
        let c = Colors::default();
        let line = "[    0.990127] stm32mp135-pinctrl soc:pinctrl@50002000: pin PA9 already requested by 5a000000.dcmipp; cannot claim for 4c000000.serial";
        let got: Vec<String> = quote(
            &c,
            Style::new(),
            Some(line),
            6,
            "4c000000.serial",
            "4c000000.serial: pin PA9 is &dcmipp's already, so the kernel refused it to this device",
            120,
        )
        .into_iter()
        .map(|l| l.to_string())
        .collect();
        assert!(got.iter().all(|l| l.trim_end() != "         │"), "{got:?}");
        assert_eq!(
            got[1],
            "       6 │ [    0.990127] stm32mp135-pinctrl soc:pinctrl@50002000: pin PA9 already requested by 5a000000.dcmipp; cannot"
        );
        assert_eq!(got[2], "         │ claim for 4c000000.serial");
        assert!(
            got[3].starts_with("         │           ^ 4c000000.serial:"),
            "{got:?}"
        );
    }

    #[test]
    fn problem_row_truncates_long_path_from_left() {
        let c = Colors::default();
        let long_place = "/home/arifb/.local/share/actions-runner/dtective/_work/dtective/dtective/tests/fixtures/linux/dmesg/boot.log:5";
        let r = Problems {
            rows: vec![ProblemRow {
                group: Check::Boot,
                severity: Severity::Warning,
                family: None,
                node: "/soc/usb@49000000".into(),
                who: "usbotg".into(),
                message:
                    "49000000.usb: supply vusb_d not found, so the kernel gave it a dummy regulator"
                        .into(),
                why: String::new(),
                fix: String::new(),
                file: PathBuf::from("/tmp/boot.log"),
                line: 5,
                place: long_place.into(),
                needle: String::new(),
                build: None,
                edit: None,
            }],
            checked: Vec::new(),
        };
        let (lines, _) = problem_list(&c, &r, 116, Some(0));
        let row = lines[1].to_string();
        assert!(row.contains("▲ usbotg  490"), "{row}");
        assert!(row.contains("…") && row.ends_with("boot.log:5"), "{row}");
        assert!(chars(&row) <= 116, "{row}");
    }
}
