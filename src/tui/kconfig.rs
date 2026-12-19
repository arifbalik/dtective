//! The Kconfig block's lines and its full entries.

use std::path::{Path, PathBuf};

use crate::tui::config::Colors;
use dtective::kconfig;
use dtective::report::{self, Driver};
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};

use super::{App, dim, note, used_by};

impl App {
    /// `?` in the Kconfig block: the symbols naming the node's `DT_HAS` symbols, each as its
    /// Kconfig entry has it, with the conditions around it.
    pub(super) fn kconfig_entry(c: &Colors, k: &report::Kconfig) -> Vec<Line<'static>> {
        if let Some(n) = &k.note {
            return vec![note(c, n)];
        }
        if let Some(x) = &k.kernel {
            return used_by::entries(c, x);
        }
        let mut out = Vec::new();
        for l in &k.entries {
            let d = &l.symbol;
            out.push(symbol(c, &d.name, &d.value, None));
            out.push(dim(
                c,
                match (&d.note, l.enabled) {
                    (Some(note), _) => format!("  {note}"),
                    (None, true) => format!("  y: an okay node has {}", d.compatible),
                    (None, false) => format!("  n: no okay node has {}", d.compatible),
                },
            ));
            if d.generated && l.symbols.is_empty() {
                out.push(dim(c, "  no Kconfig symbol of this build depends on it"));
            }
            for e in &l.symbols {
                out.push(Line::default());
                out.extend(entry_lines(c, e, None));
            }
        }
        if !k.why.is_empty() {
            out.extend([
                Line::default(),
                dim(c, "─── why this node gets no device ───"),
            ]);
        }
        out.extend(
            k.why
                .iter()
                .map(|w| Line::from(format!("✗ {w}")).fg(c.error)),
        );
        out
    }
}

/// A Kconfig entry: its value, prompt and place, then its lines. `values` names where the value
/// comes from when not the build's `.config`, such as a live tree's /proc/config.gz.
pub(super) fn entry_lines(
    c: &Colors,
    e: &report::FullEntry,
    values: Option<&str>,
) -> Vec<Line<'static>> {
    let s = &e.symbol;
    let mut out = vec![symbol(c, &s.name, &s.value, values)];
    out.extend(s.prompt.iter().map(|p| dim(c, format!("  \"{p}\""))));
    out.push(dim(c, format!("  {}", s.place)));
    out.extend(e.attrs.iter().map(|a| match &a.place {
        Some(at) => dim(c, format!("  {}  ({at})", a.text)),
        None => dim(c, format!("  {}", a.text)),
    }));
    out
}

/// The Kconfig block, one line per symbol: the drivers the node needs, or why none is built and
/// the line to add; the symbols the devicetree switches for it; and the `DT_HAS` symbols it
/// comes from. Also the Kconfig line each underlined symbol leads to.
pub(super) fn kconfig_lines(
    c: &Colors,
    k: &report::Kconfig,
) -> (Vec<Line<'static>>, Vec<(String, PathBuf, usize)>) {
    use kconfig::Value::{NotSet, Set};
    if let Some(n) = &k.note {
        return (vec![note(c, n)], Vec::new());
    }
    if let Some(x) = &k.kernel {
        return used_by::kconfig_lines(c, x, false);
    }
    let (mut out, mut jumps) = (Vec::new(), Vec::new());
    let mut name = |s: &str, f: &Path, l: usize| {
        jumps.push((s.to_string(), f.to_path_buf(), l));
        s.to_string().fg(c.reference).underlined()
    };
    let config = |v: &kconfig::Value| match v {
        Set { line, .. } | NotSet { line } => format!(" · .config:{line}"),
        _ => String::new(),
    };
    let prompt = |s: &report::Symbol| s.prompt.as_ref().map(|p| format!(" · {p}"));
    for d in &k.drivers {
        match d {
            Driver::Built { symbol: s, needed } => {
                let p = prompt(s).unwrap_or_default();
                if *needed {
                    let file = s.file.file_name().unwrap_or_default().to_string_lossy();
                    out.push(Line::from(vec![
                        "● ".fg(c.muted),
                        name(&s.name, &s.file, s.line),
                        " y".fg(c.ok),
                        format!("{p} · {file}:{}", s.line).fg(c.muted),
                    ]));
                } else {
                    out.push(Line::from(vec![
                        "● ".fg(c.ok),
                        name(&s.name, &s.file, s.line),
                        " y".fg(c.ok),
                        p.fg(c.muted),
                    ]));
                    out.push(dim(c, format!("  {}{}", s.place, config(&s.value))));
                }
            }
            Driver::NoDevice { node, others } => {
                let text = format!("  ○ built, but {node} is disabled: no device");
                let mut l = Line::from(text.fg(c.warning));
                if !others.is_empty() {
                    l.push_span(format!(" · used by {}", others.join(" · ")).fg(c.muted));
                }
                out.push(l);
            }
            Driver::Unused { node, compatible } => out.push(Line::from(
                format!("○ {node} is disabled, and no okay node has {compatible}: no driver built")
                    .fg(c.warning),
            )),
            Driver::NotBuilt {
                name: d,
                symbol,
                chain,
                disabled,
                fix,
            } => {
                out.push(Line::from(vec![
                    "✗ ".fg(c.error),
                    match symbol {
                        Some(s) => name(d, &s.file, s.line),
                        None => d.clone().into(),
                    },
                    " not built".fg(c.error),
                    symbol
                        .as_ref()
                        .and_then(prompt)
                        .unwrap_or_default()
                        .fg(c.muted),
                ]));
                out.extend(symbol.iter().map(|s| dim(c, format!("  {}", s.place))));
                out.extend(chain_lines(c, chain, &mut name, None));
                // Nothing fails: the driver is off by itself.
                let value = symbol.as_ref().map(|s| &s.value);
                if chain.iter().all(|s| s.step.holds) {
                    out.push(match value {
                        Some(v @ (Set { .. } | NotSet { .. })) => {
                            dim(c, format!("  not set{}", config(v)))
                        }
                        _ => dim(c, "  a dependency is unmet"),
                    });
                }
                if let Some(node) = disabled {
                    out.push(Line::from(vec![
                        "  ○ ".fg(c.warning),
                        node.clone().into(),
                        " is disabled · no okay node uses it".fg(c.muted),
                    ]));
                    let mut l = Line::from("  to use it ".fg(c.muted));
                    if fix.is_some() {
                        l.push_span("1. ".fg(c.muted));
                    }
                    l.extend([
                        "status".fg(c.property),
                        " = ".into(),
                        "\"okay\"".fg(c.string),
                        " on ".fg(c.muted),
                        node.clone().into(),
                    ]);
                    out.push(l);
                }
                if let Some(report::ConfigFix { settings, file }) = fix {
                    out.push(Line::from(vec![
                        match disabled {
                            Some(_) => "            2. ".fg(c.muted),
                            None => "  fix ".fg(c.muted),
                        },
                        settings.join(" ").into(),
                        " in ".fg(c.muted),
                        file.clone().into(),
                    ]));
                }
            }
            Driver::NoSymbol { symbols } => {
                let s = if *symbols > 1 { "s" } else { "" };
                out.push(dim(c, format!(
                    "no driver: no Kconfig symbol of this build depends on the DT_HAS symbol{s} below"
                )));
            }
        }
    }
    if !k.switches.is_empty() && !out.is_empty() {
        out.push(Line::default());
    }
    for s in &k.switches {
        let mut l = Line::from(vec!["▲ ".fg(c.muted), name(&s.name, &s.file, s.line)]);
        match &s.value {
            Set { value, .. } => l.extend([
                format!(" {}", value.trim_matches('"')).fg(c.ok),
                format!(" · {}", s.why).fg(c.muted),
            ]),
            _ => l.push_span(format!(" off: {}", s.why).fg(c.muted)),
        }
        if s.more > 0 {
            l.push_span(format!(" · {} more", s.more).fg(c.muted));
        }
        out.push(l);
    }
    if !out.is_empty() {
        out.push(Line::default());
    }
    for l in &k.symbols {
        out.push(match &l.note {
            None => Line::from(vec![
                "from ".fg(c.muted),
                l.name.clone().into(),
                match l.value.is_y() {
                    true => " y".fg(c.ok),
                    false => " n".fg(c.muted),
                },
                config(&l.value).fg(c.muted),
            ]),
            Some(n) => dim(c, n.clone()),
        });
    }
    (out, jumps)
}

/// The rows of `chain`, the steps of a driver that is not built: each condition under the one
/// above, ├ or └ as it is the last of its level. `name` underlines a symbol and keeps where it
/// leads; `values` names where values come from when not the build's `.config`.
pub(super) fn chain_lines(
    c: &Colors,
    chain: &[report::Step],
    name: &mut dyn FnMut(&str, &Path, usize) -> Span<'static>,
    values: Option<&str>,
) -> Vec<Line<'static>> {
    use kconfig::Value::{NotSet, Set};
    use kconfig::Via;
    let config = |v: &kconfig::Value| match (v, values) {
        (Set { .. } | NotSet { .. }, Some(at)) => format!(" · {at}"),
        (Set { line, .. } | NotSet { line }, None) => format!(" · .config:{line}"),
        _ => String::new(),
    };
    let mut out = Vec::new();
    // Each condition under the one above, ├ or └ as it is the last of its level.
    for (i, report::Step { step: s, place }) in chain.iter().enumerate() {
        let rest = chain[i + 1..].iter().map(|n| n.step.depth);
        let last = rest.take_while(|&d| d >= s.depth).all(|d| d > s.depth);
        let lead = format!(
            "  {}{} ",
            "  ".repeat(s.depth),
            ["├", "└"][usize::from(last)]
        );
        let mut l = Line::from(lead.fg(c.muted));
        let keyword = match s.via {
            Via::DependsOn => "depends on",
            Via::If => "if",
            Via::Menu => "menu on",
            Via::Menuconfig => "menuconfig",
            Via::Needs => "needs",
            Via::Makefile => "directory on",
        };
        if matches!(s.via, Via::If | Via::Menu | Via::Menuconfig | Via::Makefile) {
            l.push_span("inside ".fg(c.muted));
        }
        if s.holds {
            l.extend([format!("{keyword} ").fg(c.muted), s.cond.clone().into()]);
            if let Some(Set { value, .. }) = &s.value {
                l.push_span(format!(" {}", value.trim_matches('"')).fg(c.ok));
            } else if let Some(w) = &s.why {
                l.push_span(format!(" {w}").fg(c.ok));
            }
            out.push(l);
            continue;
        }
        l.push_span(format!("{keyword} ").fg(c.error));
        l.push_span(match s.value {
            Some(_) => name(&s.cond, &s.file, s.line),
            None => s.cond.clone().into(),
        });
        match &s.value {
            Some(Set { value, .. }) => l.push_span(format!(" ={value}").fg(c.error)),
            Some(NotSet { .. }) => l.push_span(" not set".fg(c.error)),
            Some(_) => l.push_span(format!(" not in {}", values.unwrap_or(".config")).fg(c.error)),
            None => {}
        }
        l.push_span(s.value.as_ref().map(config).unwrap_or_default().fg(c.muted));
        out.push(l);
        let why = s
            .why
            .as_ref()
            .map(|w| format!(" · {w}"))
            .unwrap_or_default();
        let pad = "  ".repeat(s.depth);
        out.push(dim(c, format!("    {pad}  {place}{why}")));
    }
    out
}

/// The Kconfig files `k` names: where its symbols are defined and where its conditions are.
pub(super) fn kconfig_files(k: &report::Kconfig) -> Vec<PathBuf> {
    if let Some(x) = &k.kernel {
        return used_by::files(x);
    }
    let mut out = Vec::new();
    for d in &k.drivers {
        match d {
            Driver::Built { symbol, .. } => out.push(symbol.file.clone()),
            Driver::NotBuilt { symbol, chain, .. } => {
                out.extend(symbol.iter().map(|s| s.file.clone()));
                out.extend(chain.iter().map(|s| s.step.file.clone()));
            }
            _ => {}
        }
    }
    out.extend(k.switches.iter().map(|s| s.file.clone()));
    let entries = k.entries.iter().flat_map(|e| &e.symbols);
    out.extend(entries.map(|e| e.symbol.file.clone()));
    out
}

/// `NAME=value  .config:line`, marked `=` when set, `-` when not; `values` in place of the line.
fn symbol(c: &Colors, name: &str, v: &kconfig::Value, values: Option<&str>) -> Line<'static> {
    use kconfig::Value::*;
    let at = |line: &usize| values.map_or(format!(".config:{line}"), String::from);
    let (mark, what, at) = match v {
        Set { line, value } => ("=".fg(c.ok), format!("{name}={value}"), at(line)),
        NotSet { line } => ("-".fg(c.muted), format!("{name} is not set"), at(line)),
        Absent => (
            "-".fg(c.muted),
            name.to_string(),
            format!("not in {}", values.unwrap_or(".config")),
        ),
    };
    Line::from(vec![mark, format!(" {what}  ").into(), at.fg(c.muted)])
}
