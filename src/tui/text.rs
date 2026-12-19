//! The reports as text for the command line: the lines the TUI's blocks show, in its colours on
//! a terminal.

use std::io::IsTerminal;

use crate::tui::config::{Colors, Config};
use dtective::NAME;
use dtective::check::Severity;
use dtective::dmesg::unmatched;
use dtective::project::Project;
use dtective::report::{self, Found, NodeReport, PinRow, PinUser, Problems};
use ratatui::backend::IntoCrossterm;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};

use super::files::{api_header, api_lines, file_rows};
use super::nodes::{Row, board_rows, pin_line};
use super::problems::problem_list;
use super::{App, context_lines, kconfig_lines};

/// Where the blocks break their lines.
const WIDTH: u16 = 120;

/// The colours the text is printed in; plain text laid out in the default ones when `on` is not
/// set.
#[derive(Clone, Copy, Default)]
pub struct Ink {
    pub(super) c: Colors,
    on: bool,
}

impl Ink {
    /// The config's colours when `color` says so, or for `None` when stdout is a terminal and
    /// `NO_COLOR` is not set, else plain. A config the explorer cannot read gives the default colours.
    pub fn stdout(color: Option<bool>) -> Self {
        let off = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        let on = color.unwrap_or_else(|| std::io::stdout().is_terminal() && !off);
        let c = Config::load_default().map(|c| c.colors);
        let c = c.ok().filter(|_| on).unwrap_or_default();
        Self { c, on }
    }

    /// The default colours, on.
    #[cfg(test)]
    pub(super) fn on() -> Self {
        Self {
            on: true,
            ..Self::default()
        }
    }

    /// Each line without its trailing blanks, its spans in ANSI colours when on.
    pub(super) fn text(&self, lines: impl IntoIterator<Item = Line<'static>>) -> String {
        let line = |l: Line| {
            let mut keep = l.to_string().trim_end().len();
            let mut out = String::new();
            for s in &l.spans {
                let t = &s.content[..keep.min(s.content.len())];
                keep -= t.len();
                let style = l.style.patch(s.style);
                match self.on && !t.is_empty() {
                    true => out += &style.into_crossterm().apply(t).to_string(),
                    false => out += t,
                }
            }
            out + "\n"
        };
        lines.into_iter().map(line).collect()
    }
}

/// The command line help: the mark's dot orange, headings bold, commands in the accent colour, options as properties
/// and the words to fill in muted, when on.
pub fn help(ink: Ink, text: &str) -> String {
    let c = &ink.c;
    let token = regex::Regex::new(r"\s+|[\[\]|●]|ssh:|[^\s\[\]|●]+").unwrap();
    let mut commands = false;
    let lines = text.lines().map(|l| {
        if !l.starts_with(' ') && l.ends_with(':') {
            commands = l == "commands:";
            return Line::from(l.to_string()).bold();
        }
        let (mut first, mut command) = (true, false);
        let spans = token.find_iter(l).map(|m| {
            let t = m.as_str();
            let fill = t.chars().any(|c| c.is_ascii_uppercase())
                && t.chars()
                    .all(|c| c.is_ascii_uppercase() || "-:".contains(c));
            let span = match t {
                _ if t.trim().is_empty() => Span::raw(t.to_string()),
                "usage:" | "{{" | "}}" => Span::raw(t.to_string()).bold(),
                "●" => Span::raw("●").fg(ratatui::style::Color::Indexed(208)),
                _ if t.starts_with('-') => Span::raw(t.to_string()).fg(c.property),
                _ if t.chars().all(|c| c.is_ascii_digit() || c == '.') => {
                    Span::raw(t.to_string()).fg(c.muted)
                }
                _ if (command || (commands && first)) && !"[|".contains(t) => {
                    Span::raw(t.to_string()).fg(c.accent).bold()
                }
                _ if fill => Span::raw(t.to_string()).fg(c.muted),
                _ => Span::raw(t.to_string()),
            };
            if !t.trim().is_empty() {
                (first, command) = (false, t == NAME);
            }
            span
        });
        Line::from(spans.collect::<Vec<_>>())
    });
    ink.text(lines.collect::<Vec<_>>())
}

/// A node: its path and labels, what it is, then its Files, Kconfig, Context and Problems
/// blocks; `prop` is the property asked about.
pub fn node(ink: Ink, p: &Project, r: &NodeReport, prop: Option<&str>) -> String {
    let c = &ink.c;
    let fg = c.family(r.kind.as_ref().map(|k| k.family));
    let mut head = vec![r.path.clone().fg(fg).bold()];
    head.extend(r.labels.iter().map(|l| format!(" &{l}").fg(fg)));
    let mut what = vec![format!("status {}", r.status)];
    what.extend(r.compatible.first().cloned());
    if let Some(k) = &r.kind {
        // A kernel tree's kind is its binding folder's name alone.
        what.push(match p.zephyr() {
            true => format!("{} ({})", k.word, k.family.name()),
            false => k.word.clone(),
        });
        what.extend(k.fact.clone());
        let on = (r.bus.iter().zip(&k.bus)).map(|(b, (_, a))| format!("on {b} {a}"));
        what.extend(on);
        what.extend(k.home.map(String::from));
    }
    let mut out = ink.text([Line::from(head), what.join(" · ").fg(c.muted).into()]);
    let files = file_rows(c, &r.binding, &r.files, prop, WIDTH);
    let problems = Problems {
        checked: Vec::new(),
        rows: r.problems.clone(),
    };
    // The full Kconfig entries, as the `?` popup shows them, when there are any.
    let k = &r.kconfig;
    let defined = k
        .kernel
        .iter()
        .flat_map(|x| &x.symbols)
        .any(|s| s.entry.is_some());
    let entries =
        (!k.entries.is_empty() || !k.why.is_empty() || defined).then(|| App::kconfig_entry(c, k));
    // A kernel tree's Makefile line beside its place, no block for a node without a driver,
    let kconfig = match &k.kernel {
        Some(x) => Some(super::used_by::kconfig_lines(c, x, true).0).filter(|l| !l.is_empty()),
        None => Some(kconfig_lines(c, k).0),
    };
    // and no legend after a kernel tree's Context.
    let mut context = context_lines(c, &r.context).0;
    if r.context.kernel && !r.context.sections.is_empty() {
        context.pop();
    }
    let blocks = [
        // A blob names no file.
        (
            "Files",
            (!files.is_empty()).then(|| files.into_iter().map(|r| r.0).collect()),
        ),
        ("Kconfig", kconfig),
        ("Kconfig entries", entries),
        ("Context", Some(context)),
        (
            "Problems",
            Some(problem_list(c, &problems, WIDTH.into(), None).0),
        ),
    ];
    for (title, lines) in blocks {
        let Some(lines) = lines else { continue };
        out += &ink.text([Line::default(), title.bold().into()]);
        out += &ink.text(lines);
    }
    let Some(api) = &r.api else { return out };
    let mut lines = api_header(c, api, usize::from(WIDTH - 2), usize::MAX);
    lines.extend(prop.map(|p| Line::from(p.to_string())));
    lines.extend(api_lines(c, p, api, 2, usize::from(WIDTH - 2)));
    let lines = lines.into_iter().map(|mut l| {
        l.spans.insert(0, "  ".into());
        l
    });
    out + &ink.text([Line::default(), "Macros".bold().into()]) + &ink.text(lines)
}

/// Every problem with why, fix and the line to fix, by group.
pub fn problems(ink: Ink, r: &Problems) -> String {
    ink.text(problem_list(&ink.c, r, WIDTH.into(), None).0)
}

/// Every problem as a GitHub Actions annotation, which a pull request shows at the line. A path
/// is relative to the checkout (`GITHUB_WORKSPACE`, else the current directory) when the file is
/// in it, else to the west workspace.
pub fn github(p: &Project, r: &Problems) -> String {
    let base = std::env::var_os("GITHUB_WORKSPACE").map(Into::into);
    let base = base
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    // Escaping per the workflow command syntax; properties also escape `:` and `,`.
    let data = |s: &str| (s.replace('%', "%25").replace('\r', "%0D")).replace('\n', "%0A");
    let prop = |s: &str| data(s).replace(':', "%3A").replace(',', "%2C");
    let line = |q: &report::ProblemRow| {
        let level = match q.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "notice",
        };
        let full = std::path::absolute(&q.file).unwrap_or(q.file.clone());
        let file = full
            .strip_prefix(&base)
            .map_or(p.rel(&q.file), dtective::slashed);
        let text = format!("{}\n{}", q.message, q.fix);
        let (file, title) = (prop(&file), prop(&format!("{NAME} {}", q.group)));
        // Line 0 is a blob's: the annotation goes on the file.
        let line = match q.line {
            0 => String::new(),
            n => format!(",line={n}"),
        };
        format!(
            "::{level} file={file}{line},title={title}::{}\n",
            data(text.trim_end())
        )
    };
    r.rows.iter().map(line).collect()
}

/// The pins two enabled nodes set up at run time, each user on a line with the line that claims
/// the pin, then on a live tree the pins whose holder the kernel tells otherwise, then every pin
/// in port order with its users and what the kernel says holds it, when there are any.
pub fn pins(ink: Ink, p: &Project, rows: &[PinRow]) -> String {
    let (c, kinds) = (&ink.c, p.kinds());
    let family = |n: &str| kinds.get(n).map(|k| k.family);
    let bad: Vec<&PinRow> = rows.iter().filter(|r| r.conflict).collect();
    let n = bad.len();
    let used = rows.iter().filter(|r| !r.users.is_empty()).count();
    let differ: Vec<(&PinRow, &report::Kernel)> = (rows.iter())
        .filter_map(|r| Some((r, r.kernel.as_ref().filter(|k| k.differs.is_some())?)))
        .collect();
    let mut head = vec![
        format!("{used} pins used").fg(c.muted),
        format!(" · {n} conflict{}", if n == 1 { "" } else { "s" }).fg(if n > 0 {
            c.error
        } else {
            c.muted
        }),
    ];
    let read = rows.iter().any(|r| r.kernel.is_some());
    if read {
        let d = differ.len();
        let text = format!(
            " · {d} differ{} from the kernel",
            if d == 1 { "s" } else { "" }
        );
        head.push(text.fg(if d > 0 { c.warning } else { c.muted }));
    }
    let mut lines = vec![Line::from(head)];
    let on = report::no_debugfs(p);
    if let Some(on) = &on {
        let text =
            format!("/sys/kernel/debug cannot be read{on}: pins show as the tree claims them");
        lines.push(text.fg(c.muted).into());
    }
    for note in report::pin_notes(p) {
        lines.push(note.fg(c.muted).into());
    }
    // A node once per pin, by a claim in the conflict; one that holds the pin only in another
    // pinctrl state takes no part.
    fn users(r: &PinRow) -> Vec<&PinUser> {
        let mut u: Vec<&PinUser> = r.users.iter().filter(|u| u.conflict).collect();
        u.dedup_by_key(|u| u.row);
        u
    }
    let prop = |u: &PinUser| Some(u.property.clone()).filter(|p| *p != u.what);
    let all: Vec<&PinUser> = bad.iter().flat_map(|r| users(r)).collect();
    let ww = all.iter().map(|u| u.who.len()).max().unwrap_or(0);
    let wf = all.iter().map(|u| u.what.len()).max().unwrap_or(0);
    let wp = all.iter().filter_map(|u| prop(u)).map(|p| p.len()).max();
    if n > 0 {
        let settled = match p.zephyr() {
            true => ": two enabled nodes set up the same pin, the one set up last wins",
            false => ": two enabled nodes request the same pin, the second request fails",
        };
        lines.push(Line::default());
        lines.push(Line::from(vec![
            "Conflicts".fg(c.error).bold(),
            settled.fg(c.error),
        ]));
    }
    for r in bad {
        lines.push(format!("  {}", r.pin).into());
        for u in users(r) {
            let at =
                (u.at.as_ref()).map_or(String::new(), |o| format!("{}:{}", p.rel(&o.file), o.line));
            let mut sp = vec!["    ✗ ".fg(c.error)];
            sp.push(format!("{:<ww$}  ", u.who).fg(c.family(family(&u.node))));
            sp.push(format!("{:<wf$}  ", u.what).into());
            if let Some(wp) = wp {
                sp.push(format!("{:<wp$}  ", prop(u).unwrap_or_default()).into());
            }
            sp.push(at.fg(c.muted));
            lines.push(Line::from(sp));
        }
        if let Some(k) = &r.kernel {
            lines.push(Line::from(vec![
                "      kernel ".fg(c.muted),
                says(&k.held, true).into(),
            ]));
        }
    }
    if !differ.is_empty() {
        let on = p
            .live
            .as_ref()
            .and_then(|l| l.host())
            .map(|h| format!(" on {h}"));
        let what = format!(
            ": what /sys/kernel/debug{} says holds the pin",
            on.unwrap_or_default()
        );
        lines.push(Line::default());
        lines.push(Line::from(vec!["Kernel differs".bold(), what.fg(c.muted)]));
    }
    // The free pins by the node they are given to, with its state; then each pin held otherwise.
    let mut free: Vec<(&PinUser, Vec<&str>, &[String])> = Vec::new();
    for (r, k) in differ
        .iter()
        .filter(|(_, k)| k.differs == Some(report::Differs::Unclaimed))
    {
        let Some(u) = r.users.iter().find(|u| u.enabled && u.runtime) else {
            continue;
        };
        match free.iter_mut().find(|f| f.0.node == u.node && f.2 == k.why) {
            Some(f) => f.1.push(&r.pin),
            None => free.push((u, vec![&r.pin], &k.why)),
        }
    }
    let ww = free.iter().map(|f| f.0.who.len()).max().unwrap_or(0);
    for (u, pins, why) in &free {
        let n = format!(
            "{} pin{} UNCLAIMED",
            pins.len(),
            if pins.len() == 1 { "" } else { "s" }
        );
        // An expander's pins, `pinctrl@21 3`, have a space in their names.
        let sep = if pins.iter().any(|p| p.contains(' ')) {
            ", "
        } else {
            " "
        };
        lines.push(Line::from(vec![
            "  ○ ".fg(c.warning),
            format!("{:<ww$}  ", u.who).fg(c.family(family(&u.node))),
            format!("{n}  {}  ", pins.join(sep)).into(),
            why.join("; ").fg(c.muted),
        ]));
    }
    let other: Vec<_> = (differ.iter())
        .filter(|(_, k)| k.differs == Some(report::Differs::Other))
        .collect();
    let wp = other.iter().map(|(r, _)| r.pin.len()).max().unwrap_or(0);
    for (r, k) in other {
        let users: Vec<String> = (r.users.iter().filter(|u| u.enabled && u.runtime))
            .map(|u| format!("{} {}", u.who, u.what))
            .collect();
        let tree = if users.is_empty() {
            "nothing".into()
        } else {
            users.join(" · ")
        };
        lines.push(Line::from(vec![
            "  ▲ ".fg(c.warning),
            format!(
                "{:<wp$}  tree {tree} · kernel {}  ",
                r.pin,
                says(&k.held, false)
            )
            .into(),
            k.why.join("; ").fg(c.muted),
        ]));
    }
    if rows.is_empty() {
        return ink.text(lines);
    }
    let w = rows.iter().map(|r| r.pin.len()).max().unwrap_or(0);
    lines.push(Line::default());
    lines.push("All pins".bold().into());
    let all: Vec<Line> = (rows.iter())
        .map(|r| pin_line(c, r, w, &family, !ink.on, false))
        .collect();
    // The kernel's column two after the widest.
    let wk = all.iter().map(|l| l.width()).max().unwrap_or(0) + 2;
    let kernel = match read {
        true => format!("{:<1$}KERNEL", "USED BY", wk - w - 3),
        false => "USED BY".into(),
    };
    lines.push(format!("  {:<1$}{kernel}", "PIN", w + 3).fg(c.muted).into());
    lines.extend(rows.iter().zip(all).map(|(r, mut l)| {
        if let Some(k) = &r.kernel {
            let gap = wk - l.width();
            let short = Span::from(k.held.short());
            l.spans.push(" ".repeat(gap).into());
            l.spans.push(match k.differs {
                Some(_) => short.fg(c.warning),
                None => short,
            });
        }
        l.spans.insert(0, "  ".into());
        l.spans.extend(
            r.shared
                .map(|s| format!("   shared on purpose: {s}").fg(c.muted)),
        );
        l
    }));
    ink.text(lines)
}

/// What the kernel says of a pin: its pinmux-pins line without the group, and without the pin
/// unless `pin`, then the GPIO consumer that holds it.
fn says(h: &dtective::live::Held, pin: bool) -> String {
    let mux = h.mux.as_ref().map(|m| {
        let said = (m.line.split_once("): "))
            .filter(|_| !pin)
            .map_or(&*m.line, |(_, s)| s);
        said.rsplit_once(" group ")
            .map_or(said, |(s, _)| s)
            .to_string()
    });
    let gpio = h
        .gpio
        .as_ref()
        .map(|g| format!("{} {}", g.consumer, g.state));
    let parts: Vec<String> = mux.into_iter().chain(gpio).collect();
    match parts.is_empty() {
        true => h.short(),
        false => parts.join(" · "),
    }
}

/// The memory map, the buses with their devices and the roles, as the Board view shows them.
pub fn board(ink: Ink, p: &Project, b: &report::Board) -> String {
    fn walk(rows: &[Row], depth: usize, out: &mut Vec<Line<'static>>) {
        for r in rows {
            if depth == 0 && !out.is_empty() {
                out.push(Line::default());
            }
            let mut l = r.line.clone();
            l.spans.insert(0, "  ".repeat(depth).into());
            out.push(l);
            walk(&r.kids, depth + 1, out);
        }
    }
    let mut out = Vec::new();
    let rows = board_rows(&ink.c, p, &Problems::default(), b, &[], 0);
    walk(&rows, 0, &mut out);
    ink.text(out)
}

/// Each node find found: its label or name, its path, and why when not by name, label or
/// compatible, in columns.
pub fn find(ink: Ink, p: &Project, found: &[Found]) -> String {
    let (c, kinds) = (&ink.c, p.kinds());
    let ww = found
        .iter()
        .map(|f| f.who.chars().count())
        .max()
        .unwrap_or(0);
    let wp = found
        .iter()
        .map(|f| f.node.chars().count())
        .max()
        .unwrap_or(0);
    ink.text(found.iter().map(|f| {
        let family = kinds.get(&f.node).map(|k| k.family);
        Line::from(vec![
            format!("{:<ww$}  ", f.who).fg(c.family(family)),
            format!("{:<wp$}  ", f.node).fg(c.muted),
            f.reason.clone().unwrap_or_default().into(),
        ])
    }))
}

/// Each devicetree error of a build log: its log line, then what the build error popup shows
/// below it; then how many there are.
pub fn explain(ink: Ink, r: &report::BuildLog) -> String {
    let c = &ink.c;
    let mut out: String = r.note.iter().map(|n| format!("{n}\n\n")).collect();
    for e in &r.errors {
        let at = format!("{}:{}  ", r.log, e.line).fg(c.muted);
        let style = super::problems::mark(c, e.severity.unwrap_or(Severity::Error)).style;
        out += &ink.text([Line::from(vec![at, Span::styled(e.raw[0].clone(), style)])]);
        out += "\n";
        out += &ink.text(super::problems::explained(c, e, &|f| dtective::slashed(f)));
        out += "\n";
    }
    let s = |n| if n == 1 { "" } else { "s" };
    out + &match (r.errors.len(), r.unmatched) {
        (0, None) => format!("no devicetree errors in {}\n", r.log),
        (n, None) => format!("{n} devicetree error{} explained\n", s(n)),
        (0, Some(0)) => format!("no line of {} names a node of this tree\n", r.log),
        (n, Some(0)) => format!("{n} kernel log line{} explained\n", s(n)),
        (n, Some(m)) => format!("{n} kernel log line{} explained; {}\n", s(n), unmatched(m)),
    }
}

/// The devicetree errors of a failed compile or link, for `wrap` to print under the compiler's own
/// output: the error line is already above, so each starts at its decoding.
pub fn wrapped(ink: Ink, r: &report::BuildLog) -> String {
    let c = &ink.c;
    let mut out = String::new();
    for (i, e) in r.errors.iter().enumerate() {
        // gcc often names two symbols of one mistake: its cause is told once.
        if (r.errors[..i].iter()).any(|p| p.checks == e.checks && p.fix == e.fix) {
            continue;
        }
        let head = vec![
            format!("{{●}} {NAME}").fg(c.accent).bold(),
            " on the error above".fg(c.muted),
        ];
        out += &ink.text([Line::from(head)]);
        out += "\n";
        out += &ink.text(super::problems::explained(c, e, &|f| dtective::slashed(f)));
        out += "\n\n";
    }
    out
}

/// The nodes that differ, marked `+` when only the second build has them, `-` when only the
/// first does and `~` when both do, each with the property values that differ; then the
/// problems the second build adds and drops.
pub fn diff(ink: Ink, d: &report::Diff) -> String {
    let c = &ink.c;
    let sign = |s: &'static str| {
        let fg = match s {
            "+" => c.ok,
            "-" => c.error,
            _ => c.warning,
        };
        Span::from(s).fg(fg)
    };
    let prop = |name: &str, v: &str| match v {
        "" => name.to_string(),
        v => format!("{name} = {v}"),
    };
    let mut lines = Vec::new();
    for n in &d.nodes {
        let (s, status) = match (&n.old, &n.new) {
            (Some(a), Some(b)) if a != b => ("~", format!("{a} → {b}")),
            (Some(_), Some(_)) => ("~", String::new()),
            (Some(s), None) => ("-", s.clone()),
            (None, s) => ("+", s.clone().unwrap_or_default()),
        };
        let path = n.path.clone().fg(c.node);
        lines.push(Line::from(vec![
            sign(s),
            " ".into(),
            path,
            format!("  {status}").into(),
        ]));
        for p in &n.props {
            let (s, text) = match (&p.old, &p.new) {
                (Some(a), Some(b)) => ("~", format!("{} → {b}", prop(&p.name, a))),
                (Some(a), None) => ("-", prop(&p.name, a)),
                (None, b) => ("+", prop(&p.name, b.as_deref().unwrap_or(""))),
            };
            lines.push(Line::from(vec![
                "    ".into(),
                sign(s),
                format!(" {text}").into(),
            ]));
        }
    }
    for (s, rows) in [("+", &d.problems_added), ("-", &d.problems_removed)] {
        for r in rows {
            let words = [r.node.as_str(), &r.message, &r.place];
            let words: Vec<&str> = words.into_iter().filter(|w| !w.is_empty()).collect();
            let mark = super::problems::mark(c, r.severity);
            let words = format!(" {}", words.join("  "));
            lines.push(Line::from(vec![sign(s), " ".into(), mark, words.into()]));
        }
    }
    let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let (nodes, added) = (
        count(d.nodes.len(), "node"),
        count(d.problems_added.len(), "problem"),
    );
    lines.push(Line::from(match d.is_empty() {
        true => "no differences".to_string(),
        false if !d.checked => format!("{nodes} changed"),
        false => format!(
            "{nodes} changed · {added} added · {} gone",
            d.problems_removed.len()
        ),
    }));
    ink.text(lines)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::tui::config::{Block as B, NodeView, Percent};
    use ratatui::layout::Rect;
    use serde::Serialize;
    use serde_json::Value;

    use super::super::gallery::scanned;
    use super::super::tests::{area, draw, has, settle, text as shown, uart4, workspace};
    use super::*;

    /// Every non-empty string under one of `keys` in `v`.
    fn facts<'a>(v: &'a Value, keys: &[&str], out: &mut Vec<&'a str>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    match x.as_str() {
                        Some(s) if keys.contains(&k.as_str()) && !s.is_empty() => out.push(s),
                        _ => facts(x, keys, out),
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|x| facts(x, keys, out)),
            _ => {}
        }
    }

    /// The text and the TUI's `tui` both show what the JSON of `report` holds under `keys`.
    fn agree<T: Serialize>(report: &T, keys: &[&str], text: &str, tui: &str) {
        let json = serde_json::to_value(report).unwrap();
        let mut found = Vec::new();
        facts(&json, keys, &mut found);
        assert!(!found.is_empty(), "no {keys:?} in the report");
        has(text, &found);
        has(tui, &found);
    }

    /// The selected node's report as text and JSON, and its Files, Kconfig and Context blocks.
    fn node_agrees(app: &mut App) {
        let buf = draw(app, 300, 120);
        let blocks = [B::Files, B::Kconfig, B::Context].map(|b| shown(&buf, area(app, b)));
        let n = app.selected().unwrap();
        let r = report::node(&app.p, n, None, &app.problems.report);
        // The full Kconfig entries are in the `?` popup.
        let popup = Ink::default().text(App::kconfig_entry(&app.cfg.colors, &r.kconfig));
        let tui = blocks.join("\n") + "\n" + &popup;
        let keys = ["place", "title", "dir", "what", "compatible"];
        agree(&r, &keys, &node(Ink::default(), &app.p, &r, None), &tui);
    }

    /// On, each span carries its style and a line ends at its last visible character; off, the
    /// same text plain.
    #[test]
    fn ink_colours_spans() {
        let c = Colors::default();
        let line = || {
            Line::from(vec![
                "uart4".fg(c.error).bold(),
                " ok  ".into(),
                "  ".fg(c.ok),
            ])
        };
        let coloured = Ink::on().text([line()]);
        assert!(
            coloured.starts_with("\x1b[") && coloured.ends_with(" ok\n"),
            "{coloured:?}"
        );
        let stripped = strip_ansi_escapes::strip_str(&coloured);
        assert_eq!(stripped, "uart4 ok\n");
        assert_eq!(Ink::default().text([line()]), stripped);
    }

    /// uart4 of the MP135 tree opened alone: its files, binding and what refers to it.
    #[test]
    fn node_on_the_fixture() {
        let mut app = uart4();
        settle(&mut app);
        node_agrees(&mut app);
    }

    /// The tsc of the tsc test build: three files write it, a driver builds it, a test names it.
    #[test]
    fn node_on_the_tsc_build() {
        let Some(dir) = workspace().map(|w| w.join(dtective::build_dir("tsc"))) else {
            return;
        };
        let Some(mut app) = scanned(&dir.to_string_lossy()) else {
            return eprintln!("skipped: no build at {}", dir.display());
        };
        app.goto_row(app.p.merged.find_label("tsc").unwrap().row);
        node_agrees(&mut app);
        let n = app.selected().unwrap();
        // Its macros as C code writes them, not those of `st,spread-spectrum-prescaler`; the
        // generated names only in the JSON.
        let prop = Some("st,spread-spectrum");
        let r = report::node(&app.p, n, prop, &app.problems.report);
        let text = node(Ink::default(), &app.p, &r, prop);
        has(
            &text,
            &[
                "node = DT_NODELABEL(tsc)",
                "DT_PROP(node, st_spread_spectrum) = ",
            ],
        );
        assert!(!text.contains("st_spread_spectrum_prescaler"), "{text}");
        assert!(!text.contains("DT_N_"), "{text}");
        let json = serde_json::to_string(&r).unwrap();
        has(&json, &["DT_N_NODELABEL_tsc", "_P_st_spread_spectrum\""]);
    }

    /// Every problem's group and place, in the text and in the Problems panel.
    #[test]
    fn problems_agree() {
        let mut app = uart4();
        settle(&mut app);
        app.problems.open = true;
        let tui = shown(&draw(&mut app, 300, 120), Rect::new(0, 0, 300, 120));
        let r = &app.problems.report;
        agree(r, &["group", "place"], &problems(Ink::default(), r), &tui);
    }

    /// A build log's errors as the build error popup shows them, each under its log line, and
    /// the count; the JSON holds the decoding.
    #[test]
    fn explain_as_the_popup() {
        let logs = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/logs");
        let dts = std::fs::read_to_string(super::super::tests::FIXTURE).unwrap();
        let doc = dtective::source::parse(&dts);
        let header = std::fs::read_to_string(format!("{logs}/devicetree_generated.h")).unwrap();
        let ctx = dtective::explain::Context {
            labels: doc.walk().flat_map(|n| n.labels.clone()).collect(),
            doc,
            ords: dtective::explain::ords(&header),
            root: logs.into(),
            ..Default::default()
        };
        let log = std::fs::read_to_string(format!("{logs}/e-bad-label.log")).unwrap();
        let log = log.replace("/ws/apps", &format!("{logs}/apps"));
        let r = report::build_log("build.log".into(), &log, Path::new("b"), &ctx);
        let text = explain(Ink::default(), &r);
        has(
            &text,
            &[
                "Decoded",
                "Checks",
                "  ✗ no node has label uart9",
                "Fix   use an existing label: uart4, uart5, uart7, uart8",
                "       1 │ &uart9 {",
                "1 devicetree error explained\n",
            ],
        );
        assert!(text.starts_with("build.log:"), "{text}");
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["errors"][0]["checks"][0]["ok"], false);
        let none = report::build_log(
            "b.log".into(),
            "ninja: no work to do.\n",
            Path::new("b"),
            &ctx,
        );
        assert_eq!(
            explain(Ink::default(), &none),
            "no devicetree errors in b.log\n"
        );
    }

    /// The tsc test build's one conflict first, pwm2 and the blue LED on PA5 with their lines,
    /// then every pin.
    #[test]
    fn pins_on_the_tsc_build() {
        let Some(app) = super::super::tests::tsc() else {
            return;
        };
        let text = pins(Ink::default(), &app.p, &report::pins(&app.p, &|_| true));
        let block: Vec<&str> = text.lines().skip(3).take(3).collect();
        assert_eq!(block[0], "  PA5", "{text}");
        assert!(
            block[1].starts_with("    ✗ pwm2        CH1    pinctrl-0  "),
            "{text}"
        );
        assert!(block[1].ends_with("stm32u083c_dk.dts:157"), "{text}");
        assert!(
            block[2].starts_with("    ✗ blue_led_1  gpios             "),
            "{text}"
        );
        has(
            &text,
            &["All pins", "  PA0    wkup@1 wkup-gpios (disabled)"],
        );
    }

    /// Every pin and user, and every memory region, bus, device and role, in the text and in
    /// the Board view with every row open.
    #[test]
    fn pins_and_board_agree() {
        let mut app = uart4();
        app.cfg.layout.nodes_width = Percent(60);
        app.set_view(NodeView::Board);
        draw(&mut app, 300, 200);
        app.fold_outline(true);
        let buf = draw(&mut app, 300, 200);
        let tui = shown(&buf, area(&app, B::Nodes));
        let rows = report::pins(&app.p, &|_| true);
        agree(
            &rows,
            &["pin", "who"],
            &pins(Ink::default(), &app.p, &rows),
            &tui,
        );
        let b = report::board(&app.p, &|_| true);
        agree(
            &b,
            &["who", "at", "kind"],
            &board(Ink::default(), &app.p, &b),
            &tui,
        );
    }
}
