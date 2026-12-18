//! The Context block's lines.

use std::ops::Range;

use crate::tui::config::Colors;
use dtective::report::{self, Mark};
use ratatui::style::Stylize;
use ratatui::text::Line;

use super::{dim, fit, link, note};

/// Context's lines: why the node is not ready at boot, the scans still running, then its
/// sections; also the file and line each tooling line opens, and the tooling lines, which hold
/// no links.
pub(super) fn context_lines(
    c: &Colors,
    x: &report::Context,
) -> (Vec<Line<'static>>, Vec<link::Open>, Range<usize>) {
    let mut out = Vec::new();
    if !x.driver.is_empty() {
        out.extend(super::live::driver_lines(c, &x.driver, &x.modules));
    }
    // Only a live tree's driver section, or nothing at all: no legend.
    if x.sections.is_empty() && x.summary.is_none() && x.notes.is_empty() && x.not_ready.is_empty()
    {
        return (out, Vec::new(), 0..0);
    }
    for report::NotReady { chain, what, fix } in &x.not_ready {
        let chain = format!("{} {what}", chain.join(" → "));
        out.extend([
            Line::from("✗ not ready at boot").fg(c.error),
            Line::from(format!("  {chain}")),
            Line::from(vec!["  fix ".fg(c.muted), fix.clone().into()]),
            Line::default(),
        ]);
    }
    out.extend(x.notes.iter().map(|n| note(c, n)));
    out.extend(x.summary.iter().map(|s| Line::from(s.clone())));
    let (mut opens, mut plain) = (Vec::new(), None::<Range<usize>>);
    if x.summary.is_some() && x.sections.is_empty() {
        return (out, opens, 0..0);
    }
    let mark = |m: Mark| match m {
        Mark::Exact => "=".fg(c.ok),
        Mark::Text => "~".bold(),
        Mark::Node => "&".fg(c.ok),
        Mark::NotRun => "○".fg(c.muted),
        Mark::None => "".into(),
    };
    let mut skipped = false;
    for s in &x.sections {
        let from = out.len();
        out.push(dim(c, s.title));
        for g in &s.groups {
            match (&g.dir, s.tooling) {
                (Some(d), true) => out.push(dim(c, format!("  {d}"))),
                (Some(d), false) => out.push(Line::from(format!("  {d}"))),
                (None, _) => {}
            }
            let pad = if g.dir.is_some() { "    " } else { "  " };
            for i in &g.items {
                let line = match (s.tooling, i.mark) {
                    (false, Mark::None) => Line::from(vec![
                        format!("  {}  ", i.what).into(),
                        i.note.clone().fg(c.muted),
                    ]),
                    (false, m) => Line::from(vec![
                        "    ".into(),
                        mark(m),
                        format!(" {}  ", i.what).into(),
                        i.parts.join(" · ").into(),
                        fit(&i.note, 64).fg(c.muted),
                    ]),
                    (true, Mark::NotRun) => {
                        skipped = true;
                        let parts: String = i.parts.iter().map(|p| format!(" · {p}")).collect();
                        dim(c, format!("{pad}○ {}{parts}{}", i.what, i.note))
                    }
                    (true, m) => {
                        let mut sp = vec![pad.into(), mark(m), format!(" {}", i.what).into()];
                        for p in &i.parts {
                            sp.extend([" · ".fg(c.muted), p.clone().into()]);
                        }
                        sp.push(i.note.clone().fg(c.muted));
                        Line::from(sp)
                    }
                };
                if let (true, Some(at)) = (s.tooling, i.line) {
                    opens.push((out.len(), i.file.clone(), at));
                }
                out.push(line);
            }
        }
        if s.tooling {
            plain = Some(plain.map_or(from, |p| p.start)..out.len());
        }
    }
    let mut legend = vec![
        mark(Mark::Exact),
        " exact  ".fg(c.muted),
        mark(Mark::Text),
        " text match  ".fg(c.muted),
        mark(Mark::Node),
        " node".fg(c.muted),
    ];
    // A kernel tree's Context names no nodes, and shows no legend while it has nothing.
    if x.kernel {
        if x.sections.is_empty() {
            return (out, opens, 0..0);
        }
        legend.truncate(3);
        legend.push(" text match".fg(c.muted));
    }
    if skipped {
        legend.push("  ○ not run".fg(c.muted));
    }
    out.push(Line::from(legend));
    (out, opens, plain.unwrap_or(0..0))
}
