//! The Kconfig block of a kernel tree: each driver's symbol, its value, where Kconfig defines it
//! and the Makefile line that builds it.

use std::path::{Path, PathBuf};

use crate::tui::config::Colors;
use dtective::kconfig::Value;
use dtective::linux_used::Kconfig;
use ratatui::style::Stylize;
use ratatui::text::Line;

use super::dim;
use super::kconfig::{chain_lines, entry_lines};

/// The block's lines, and the Kconfig line each underlined symbol leads to. `joined` puts the
/// Makefile line after its place, as the command line prints it, instead of under it.
pub(super) fn kconfig_lines(
    c: &Colors,
    k: &Kconfig,
    joined: bool,
) -> (Vec<Line<'static>>, Vec<(String, PathBuf, usize)>) {
    let (mut out, mut jumps) = (Vec::new(), Vec::new());
    // A line of the build's .config, else where a live tree's values come from.
    let at = |line: &usize| k.values.map_or(format!(".config:{line}"), String::from);
    for s in &k.symbols {
        if !out.is_empty() {
            out.push(Line::default());
        }
        let e = s.entry.as_ref().map(|e| &e.symbol);
        let name = match e {
            Some(e) => {
                jumps.push((s.name.clone(), e.file.clone(), e.line));
                s.name.clone().fg(c.reference).underlined()
            }
            None => s.name.clone().into(),
        };
        let prompt = (e.and_then(|e| e.prompt.as_ref()))
            .map(|p| format!(" · {p}"))
            .unwrap_or_default();
        let place = e.map(|e| format!("  {}", e.place));
        match &s.value {
            Value::Set { line, value } if (value == "y" || value == "m") && s.chain.is_empty() => {
                out.push(Line::from(vec![
                    "● ".fg(c.ok),
                    name,
                    format!(" {value}").fg(c.ok),
                    prompt.fg(c.muted),
                ]));
                let place = place.map_or(String::from(" "), |p| format!("{p} ·"));
                out.push(dim(c, format!("{place} {}", at(line))));
            }
            v => {
                out.push(Line::from(vec![
                    "✗ ".fg(c.error),
                    name,
                    " not built".fg(c.error),
                    prompt.fg(c.muted),
                ]));
                out.extend(place.map(|p| dim(c, p)));
                let mut name = |n: &str, f: &Path, l: usize| {
                    jumps.push((n.to_string(), f.to_path_buf(), l));
                    n.to_string().fg(c.reference).underlined()
                };
                out.extend(chain_lines(c, &s.chain, &mut name, k.values));
                // The steps say why a symbol not in .config is off.
                let fails = s.chain.iter().any(|s| !s.step.holds);
                let tail = s
                    .why
                    .as_deref()
                    .map(|w| format!(" · {w}"))
                    .unwrap_or_default();
                out.extend(
                    match v {
                        Value::Set { line, value } => {
                            Some(format!("  ={value} · {}{tail}", at(line)))
                        }
                        Value::NotSet { line } => Some(format!("  not set · {}{tail}", at(line))),
                        Value::Absent if fails => None,
                        Value::Absent => {
                            Some(format!("  not in {}{tail}", k.values.unwrap_or(".config")))
                        }
                    }
                    .map(|t| dim(c, t)),
                );
            }
        }
        if let Some(f) = &s.from {
            out.push(Line::default());
            let mut from = vec!["from ".fg(c.muted), f.place.clone().into()];
            let text = format!("  {}", f.text);
            match joined {
                true => {
                    from.push(text.fg(c.muted));
                    out.push(Line::from(from));
                }
                false => out.extend([Line::from(from), dim(c, text)]),
            }
        }
    }
    (out, jumps)
}

/// The symbols' full Kconfig entries, as the `?` popup and `node` show them.
pub(super) fn entries(c: &Colors, k: &Kconfig) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for e in k.symbols.iter().filter_map(|s| s.entry.as_ref()) {
        if !out.is_empty() {
            out.push(Line::default());
        }
        out.extend(entry_lines(c, e, k.values));
    }
    out
}

/// The Kconfig files and Makefiles the block names.
pub(super) fn files(k: &Kconfig) -> Vec<PathBuf> {
    let defined = k.symbols.iter().flat_map(|s| &s.entry);
    let mut out: Vec<PathBuf> = defined.map(|e| e.symbol.file.clone()).collect();
    out.extend(
        k.symbols
            .iter()
            .flat_map(|s| &s.from)
            .map(|f| f.file.clone()),
    );
    let chain = k.symbols.iter().flat_map(|s| &s.chain);
    out.extend(chain.map(|s| s.step.file.clone()));
    out
}
