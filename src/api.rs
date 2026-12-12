//! Zephyr's C and CMake names for the devicetree: the identifier rules of its scripts, and the
//! `DT_` macros and `dt_*` calls that reach a node, with what they expand to in a build.

use std::collections::HashMap;
use std::ops::{Range, RangeInclusive};

use crate::project::Project;
use crate::report::{Api, Call, Define, Entry, Macros, ROWS, Table, who};
use crate::source::{Node, squash};
use crate::usage;

/// Zephyr's identifier form of a name: lowercase, every other character than a letter or digit as `_`.
pub(crate) fn ident(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

/// How C and devicetree source name `node`: `DT_NODELABEL(x)` and `&x` when it has a label, else
/// `DT_PATH(a, b)` and its path, and `DT_ROOT` and `/` for the root.
pub fn refs(node: &Node) -> [String; 2] {
    if let Some(l) = node.labels.first() {
        return [format!("DT_NODELABEL({})", ident(l)), format!("&{l}")];
    }
    // A `&label { }` or `&{/path} { }` block of an overlay opened alone names its node through it.
    let path = match node.path.strip_prefix("&{").and_then(|p| p.split_once('}')) {
        Some((p, rest)) => format!("{p}{rest}"),
        None => node.path.clone(),
    };
    if let Some(l) = path.strip_prefix('&') {
        let mut parts = l.split('/');
        let label = format!("DT_NODELABEL({})", ident(parts.next().unwrap_or_default()));
        let c = parts.fold(label, |c, child| format!("DT_CHILD({c}, {})", ident(child)));
        return [c, path];
    }
    if path == "/" {
        return ["DT_ROOT".into(), path];
    }
    let parts: Vec<_> = path[1..].split('/').map(ident).collect();
    [format!("DT_PATH({})", parts.join(", ")), path]
}

/// The `DT_N_S_...` macro prefix for a node path.
pub(crate) fn path_ident(path: &str) -> String {
    path.split('/')
        .filter(|c| !c.is_empty())
        .fold("DT_N".to_string(), |s, c| s + "_S_" + &ident(c))
}

/// The symbol `gen_driver_kconfig_dts.py` makes for a compatible: upper case, `-,.@/+` as `_`.
pub fn dt_has_name(compat: &str) -> String {
    let c: String = compat
        .chars()
        .map(|c| {
            if "-,.@/+".contains(c) {
                '_'
            } else {
                c.to_ascii_uppercase()
            }
        })
        .collect();
    format!("DT_HAS_{c}_ENABLED")
}

/// The node's macros when the build was read; `prop` is the property asked about.
pub fn macros(p: &Project, n: &Node, prop: Option<&str>) -> Option<Macros> {
    let id = path_ident(&n.path);
    let d = p.index()?.defines(&id)?;
    let define = |(s, v): &(String, String)| Define {
        name: format!("{id}{s}"),
        value: v.clone(),
    };
    let node = ["_ORD", "_EXISTS"].map(|s| d.own.iter().find(|(n, _)| n == s));
    let prop = prop.map(ident).map(|x| {
        let (own, under) = (format!("_P_{x}"), format!("_P_{x}_"));
        // Another property whose name goes on from this one, as `foo-bar` from `foo`; its
        // `_EXISTS` tells it from `_P_foo_IDX_0` and the like, which are not lowercase.
        let longer: Vec<&str> = (d.own.iter())
            .filter_map(|(s, _)| s.strip_suffix("_EXISTS").filter(|s| s.starts_with(&under)))
            .filter(|s| !s[under.len()..].contains(|c: char| c.is_ascii_uppercase()))
            .collect();
        (d.own.iter())
            .filter(|(s, _)| *s == own || s.starts_with(&under))
            .filter(|(s, _)| !longer.iter().any(|l| s.starts_with(l)))
            .map(define)
            .collect()
    });
    Some(Macros {
        names: d.names.clone(),
        node: node.into_iter().flatten().map(define).collect(),
        prop: prop.unwrap_or_default(),
        id,
    })
}

/// The API names of `n` and the macros of `prop`, when the build was read.
pub fn api(p: &Project, n: &Node, prop: Option<&str>) -> Option<Api> {
    let index = p.index()?;
    // C code reaches a chosen or alias entry by its name, never through the node holding it.
    let entry = match n.path.as_str() {
        "/chosen" => Some(("DT_CHOSEN", "DT_HAS_CHOSEN", "DT_CHOSEN_")),
        "/aliases" => Some(("DT_ALIAS", "DT_HAS_ALIAS", "DT_N_ALIAS_")),
        _ => None,
    };
    if let Some((get, has, define)) = entry {
        let prop = prop.map_or_else(Vec::new, |x| {
            let x = ident(x);
            let name = format!("{define}{x}");
            let to = p.merged.walk().find_map(|m| {
                let d = index.defines(&path_ident(&m.path))?;
                d.names.contains(&name).then_some((m, d))
            });
            let target = to.map(|(m, d)| Call {
                call: format!("{get}({x})"),
                value: api_names(d, &m.path).into_iter().next(),
                node: Some(m.path.clone()),
            });
            let exists = Call {
                call: format!("{has}({x})"),
                value: Some(if to.is_some() { "1" } else { "0" }.into()),
                node: None,
            };
            target.into_iter().chain([exists]).collect()
        });
        return Some(Api {
            names: Vec::new(),
            prop,
            table: None,
            cmake_names: Vec::new(),
            cmake: Vec::new(),
            cmake_table: None,
        });
    }
    let d = index.defines(&path_ident(&n.path))?;
    let own = |s: &str| d.own.iter().find(|(k, _)| k == s).map(|(_, v)| v.as_str());
    let mut names = api_names(d, &n.path);
    names.extend(own("_ORD").map(|o| format!("ord {o}")));
    let chosen = d.names.iter().filter_map(|x| x.strip_prefix("DT_CHOSEN_"));
    names.extend(chosen.map(|c| format!("DT_CHOSEN({c})")));
    if index.device(&n.path).is_some() {
        names.push("DEVICE_DT_GET(node)".into());
    }
    let (prop_calls, table) = (prop.map(|x| api_calls(p, n, d, x))).unwrap_or_default();
    let (cmake_names, cmake, cmake_table) = cmake_api(p, n, prop);
    Some(Api {
        names,
        prop: prop_calls,
        table,
        cmake_names,
        cmake,
        cmake_table,
    })
}

/// How CMake names node `n`, and its calls for `prop` with what they return, from
/// [`Project::cmake`]: `dt_nodelabel(node NODELABEL usart2)`, then
/// `dt_reg_addr(v PATH ${node})` and the like.
fn cmake_api(p: &Project, n: &Node, prop: Option<&str>) -> (Vec<Call>, Vec<Call>, Option<Table>) {
    let (t, path) = (p.cmake(), &n.path);
    let get = |k: String| t.get(&k).cloned();
    let call = |c: String, v: Option<String>| Call {
        call: c,
        value: v,
        node: None,
    };
    if !t.contains_key(&format!("DT_NODE|{path}")) {
        return Default::default();
    }
    let mut names = Vec::new();
    for l in &n.labels {
        let v = get(format!("DT_NODELABEL|{l}"));
        names.extend(v.map(|v| call(format!("dt_nodelabel(node NODELABEL {l})"), Some(v))));
    }
    // The aliases and chosen names whose value is this node's path.
    let to = |pre: &'static str| {
        (t.range(pre.to_string()..))
            .take_while(move |(k, _)| k.starts_with(pre))
            .filter(|(_, v)| *v == path)
            .map(move |(k, v)| (k[pre.len()..].to_string(), v.clone()))
    };
    for (pre, f) in [("DT_ALIAS|", "dt_alias"), ("DT_CHOSEN|", "dt_chosen")] {
        names.extend(to(pre).map(|(a, v)| call(format!("{f}(node PROPERTY {a})"), Some(v))));
    }
    for c in n.compatibles() {
        let all = get(format!("DT_COMP|{c}")).unwrap_or_default();
        if let Some(i) = all.split(';').position(|x| x == path) {
            let c = format!("dt_comp_path(node COMPATIBLE {c} INDEX {i})");
            names.push(call(c, Some(path.clone())));
        }
    }
    if names.is_empty() {
        names.push(call(format!("set(node {path})"), Some(path.clone())));
    }
    let Some(prop) = prop else {
        return (names, Vec::new(), None);
    };
    let at = "v PATH ${node}";
    let value = get(format!("DT_PROP|{path}|{prop}"));
    let dt_prop =
        |v: Option<String>| v.map(|v| call(format!("dt_prop({at} PROPERTY {prop})"), Some(v)));
    let mut out = Vec::new();
    match prop {
        "status" => {
            let okay = matches!(value.as_deref(), None | Some("okay" | "ok"));
            let v = if okay { "TRUE" } else { "FALSE" };
            out.push(call(
                format!("dt_node_has_status({at} STATUS okay)"),
                Some(v.into()),
            ));
        }
        "reg" => {
            let Some(num) = get(format!("DT_REG|{path}|NUM")) else {
                return (names, dt_prop(value).into_iter().collect(), None);
            };
            let list = |f: &str| get(format!("DT_REG|{path}|{f}")).unwrap_or_default();
            let (addrs, sizes) = (list("ADDR"), list("SIZE"));
            let mut rows = Vec::new();
            for (i, (a, s)) in addrs.split(';').zip(sizes.split(';')).enumerate() {
                let index = if i == 0 {
                    String::new()
                } else {
                    format!(" INDEX {i}")
                };
                let calls = [("dt_reg_addr", a), ("dt_reg_size", s)]
                    .map(|(f, v)| call(format!("{f}({at}{index})"), Some(v.into())));
                rows.push(Entry {
                    cells: vec![a.into(), s.into()],
                    calls: calls.into(),
                    ..Entry::default()
                });
            }
            out.extend(rows.iter().flat_map(|e| e.calls.clone()));
            let len = call(format!("dt_num_regs({at})"), Some(num));
            out.push(len.clone());
            out.extend(dt_prop(value));
            let shapes = ["dt_reg_addr", "dt_reg_size"].map(|f| format!("{f}({at} INDEX i)"));
            let columns = ["ADDR", "SIZE"].map(String::from).into();
            let table = table(&out, len, shapes.into(), columns, rows);
            return (names, out, table);
        }
        _ => out.extend(dt_prop(value)),
    }
    (names, out, None)
}

/// The table of `rows` when `calls` are more than [`ROWS`]; `columns` and `link` as [`Table`]
/// has them.
fn table(
    calls: &[Call],
    len: Call,
    shapes: Vec<String>,
    columns: Vec<String>,
    rows: Vec<Entry>,
) -> Option<Table> {
    let link = columns
        .iter()
        .position(|c| ["PARENT", "CTLR", "PHANDLE"].contains(&c.as_str()));
    (calls.len() > ROWS).then_some(Table {
        len,
        shapes,
        columns,
        link,
        rows,
    })
}

/// The macro name each `< … >` entry of `raw` starts its cells with, up to its first reference,
/// without the part all such names share up to an `_`: `A0` of `ARDUINO_HEADER_R3_A0`.
fn entry_names(raw: &str) -> Vec<Option<String>> {
    fn name(g: &str) -> Option<&str> {
        let g = g.split('>').next().unwrap_or_default();
        let mut cells = g.split_whitespace().take_while(|t| !t.starts_with('&'));
        cells.find(|t| t.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'))
    }
    let names: Vec<Option<&str>> = raw.split('<').skip(1).map(name).collect();
    let all: Vec<&str> = names.iter().flatten().copied().collect();
    let first = all.first().copied().unwrap_or_default();
    let same = |n: usize, s: &&str| {
        first
            .bytes()
            .zip(s.bytes())
            .take(n)
            .take_while(|(a, b)| a == b)
            .count()
    };
    let common = all.iter().fold(first.len(), same);
    let cut = first.as_bytes()[..common]
        .iter()
        .rposition(|&b| b == b'_')
        .map_or(0, |i| i + 1);
    let short = |n: &str| n[cut..].to_string();
    names.into_iter().map(|n| n.map(short)).collect()
}

/// The labels, aliases, instances and path of a node as API names, the path first when it has
/// no label or alias.
fn api_names(d: &usage::Defines, path: &str) -> Vec<String> {
    let of = |pre: &'static str| d.names.iter().filter_map(move |x| x.strip_prefix(pre));
    let mut names: Vec<String> = (of("DT_N_NODELABEL_").map(|l| format!("DT_NODELABEL({l})")))
        .chain(of("DT_N_ALIAS_").map(|a| format!("DT_ALIAS({a})")))
        .collect();
    let named = !names.is_empty();
    let insts = of("DT_N_INST_").filter_map(|i| i.split_once('_'));
    names.extend(insts.map(|(i, c)| format!("DT_INST({i}, {c})")));
    let parts: Vec<String> = path
        .split('/')
        .filter(|c| !c.is_empty())
        .map(ident)
        .collect();
    names.push(match parts.is_empty() {
        true => "DT_ROOT".into(),
        false => format!("DT_PATH({})", parts.join(", ")),
    });
    if !named {
        names.rotate_right(1);
    }
    names
}

/// The macros C code writes for property `prop` of node `n` with macros `d`, by its type: one
/// helper per fact where Zephyr's `devicetree.h` and `devicetree/*.h` have one, else `DT_PROP`;
/// and, when they are many, the same one entry per row.
fn api_calls(p: &Project, n: &Node, d: &usage::Defines, prop: &str) -> (Vec<Call>, Option<Table>) {
    let own = |s: &str| d.own.iter().find(|(k, _)| k == s).map(|(_, v)| v.as_str());
    let num = |s: &str| own(s).and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    let call = |c: String, v: &str| Call {
        call: c,
        value: Some(shown(v)),
        node: None,
    };
    // The cells of one entry, as (name, value): `_IRQ_IDX_0_VAL_priority 0` is (`priority`, `0`).
    let cells = |pre: String| {
        (d.own.iter())
            .filter_map(move |(k, v)| Some((k.strip_prefix(&pre)?.to_string(), v)))
            .filter(|(k, _)| !k.ends_with("_EXISTS"))
    };
    let flat = |rows: &[Entry]| {
        rows.iter()
            .flat_map(|e| e.calls.clone())
            .collect::<Vec<_>>()
    };
    let x = ident(prop);
    let mut out = Vec::new();
    match prop {
        "status" => out.push(call(
            "DT_NODE_HAS_STATUS_OKAY(node)".into(),
            own("_STATUS_okay").unwrap_or("0"),
        )),
        "compatible" => {
            let compat = d
                .own
                .iter()
                .filter_map(|(k, v)| Some((k.strip_prefix("_COMPAT_MATCHES_")?, v)));
            for (c, v) in compat {
                out.push(call(format!("DT_NODE_HAS_COMPAT(node, {c})"), v));
            }
        }
        "reg" => {
            let mut rows = Vec::new();
            for i in 0..num("_REG_NUM") {
                let mut e = Entry::default();
                for (m, s) in [("ADDR", "ADDRESS"), ("SIZE", "SIZE")] {
                    let v = own(&format!("_REG_IDX_{i}_VAL_{s}"));
                    e.cells.push(v.map(shown).unwrap_or_default());
                    let Some(v) = v else { continue };
                    e.calls.push(call(
                        match i {
                            0 => format!("DT_REG_{m}(node)"),
                            i => format!("DT_REG_{m}_BY_IDX(node, {i})"),
                        },
                        v,
                    ));
                }
                rows.push(e);
            }
            out = flat(&rows);
            let Some(len) = own("_REG_NUM").map(|l| call("DT_NUM_REGS(node)".into(), l)) else {
                return (out, None);
            };
            out.push(len.clone());
            let shapes = ["ADDR", "SIZE"].map(|m| format!("DT_REG_{m}_BY_IDX(node, i)"));
            let columns = ["ADDR", "SIZE"].map(String::from).into();
            return (out.clone(), table(&out, len, shapes.into(), columns, rows));
        }
        "ranges" => {
            out.extend(own("_RANGES_NUM").map(|n| call("DT_NUM_RANGES(node)".into(), n)));
            for i in 0..num("_RANGES_NUM") {
                for f in [
                    "CHILD_BUS_FLAGS",
                    "CHILD_BUS_ADDRESS",
                    "PARENT_BUS_ADDRESS",
                    "LENGTH",
                ] {
                    if let Some(v) = own(&format!("_RANGES_IDX_{i}_VAL_{f}")) {
                        out.push(call(format!("DT_RANGES_{f}_BY_IDX(node, {i})"), v));
                    }
                }
            }
        }
        "interrupts" | "interrupts-extended" => {
            // DT_IRQN is the `irq` cell only on the first interrupt level.
            let level1 = own("_IRQ_LEVEL") == Some("1");
            for i in 0..num("_IRQ_NUM") {
                for (cell, v) in cells(format!("_IRQ_IDX_{i}_VAL_")) {
                    let c = match (i, level1 && cell == "irq") {
                        (0, true) => "DT_IRQN(node)".into(),
                        (i, true) => format!("DT_IRQN_BY_IDX(node, {i})"),
                        (0, false) => format!("DT_IRQ(node, {cell})"),
                        (i, false) => format!("DT_IRQ_BY_IDX(node, {i}, {cell})"),
                    };
                    out.push(call(c, v));
                }
            }
        }
        _ if prop
            .strip_prefix("pinctrl-")
            .is_some_and(|i| i.parse::<u32>().is_ok()) =>
        {
            out.push(Call {
                call: "PINCTRL_DT_DEV_CONFIG_GET(node)".into(),
                value: None,
                node: None,
            });
        }
        _ => {
            let at = format!("_P_{x}");
            let len = own(&format!("{at}_LEN"));
            // A node a value names, as its first API name and its path.
            let named = |ph: &str| {
                let to = p.merged.walk().find(|m| path_ident(&m.path) == ph);
                let name = to.and_then(|m| {
                    let d = p.index()?.defines(ph)?;
                    api_names(d, &m.path).into_iter().next()
                });
                (
                    name.unwrap_or_else(|| ph.to_string()),
                    to.map(|m| m.path.clone()),
                )
            };
            // The cell of a table that names a node: its label, else its name.
            let who_at = |path: &Option<String>| {
                let m = path.as_ref().and_then(|t| p.merged.find_path(t));
                m.map_or(String::new(), |m| who(m).to_string())
            };
            // A nexus map such as gpio-map or interrupt-map, read through devicetree/map.h.
            if own(&format!("{at}_MAP_ENTRY_0_EXISTS")).is_some() {
                let parts = [
                    "CHILD_ADDRESS",
                    "CHILD_SPECIFIER",
                    "PARENT",
                    "PARENT_ADDRESS",
                    "PARENT_SPECIFIER",
                ];
                let mut rows = Vec::new();
                for i in (0..).take_while(|i| own(&format!("{at}_MAP_ENTRY_{i}_EXISTS")).is_some())
                {
                    let (pre, mut e) = (format!("{at}_MAP_ENTRY_{i}_"), Entry::default());
                    for part in parts {
                        if part == "PARENT" {
                            let ph = own(&format!("{pre}PARENT"));
                            let (value, node) = ph.map(named).unzip();
                            let node = node.flatten();
                            e.cells.push(who_at(&node));
                            e.node.clone_from(&node);
                            e.calls.extend(value.map(|v| Call {
                                call: format!("DT_MAP_ENTRY_PARENT_BY_IDX(node, {x}, {i})"),
                                value: Some(v),
                                node,
                            }));
                            continue;
                        }
                        let vals: Vec<&str> = (0..)
                            .map_while(|k| own(&format!("{pre}{part}_IDX_{k}")))
                            .collect();
                        e.cells
                            .push(vals.iter().map(|v| shown(v)).collect::<Vec<_>>().join(" "));
                        e.calls.extend(vals.iter().enumerate().map(|(k, v)| {
                            call(
                                format!("DT_MAP_ENTRY_{part}_BY_IDX(node, {x}, {i}, {k})"),
                                v,
                            )
                        }));
                    }
                    rows.push(e);
                }
                // The columns some entry fills, and the macro names the source gives the entries.
                let keep: Vec<usize> = (0..parts.len())
                    .filter(|&c| rows.iter().any(|r| !r.cells[c].is_empty()))
                    .collect();
                let raw = n.prop(prop).map(|q| {
                    let o = q.origin.as_ref();
                    let v = o.and_then(|o| p.as_written(&p.full(&o.file), o.line, &q.name));
                    v.unwrap_or_else(|| squash(&q.raw))
                });
                let names = entry_names(&raw.unwrap_or_default());
                for (r, name) in rows
                    .iter_mut()
                    .zip(names.into_iter().chain(std::iter::repeat(None)))
                {
                    r.cells = keep
                        .iter()
                        .map(|&c| std::mem::take(&mut r.cells[c]))
                        .collect();
                    r.source = name;
                }
                let len = call(
                    format!("DT_MAP_LEN(node, {x})"),
                    len.unwrap_or(&rows.len().to_string()),
                );
                out.extend(own(&format!("{at}_LEN")).map(|_| len.clone()));
                out.extend(flat(&rows));
                let shapes = vec![format!("DT_MAP_ENTRY_<column>_BY_IDX(node, {x}, i[, k])")];
                let columns = keep.iter().map(|&c| parts[c].to_string()).collect();
                return (out.clone(), table(&out, len, shapes, columns, rows));
            }
            if own(&format!("{at}_IDX_0_PH")).is_none() {
                if let Some(v) = own(&at) {
                    out.push(call(format!("DT_PROP(node, {x})"), v));
                    if let Some(l) = len.filter(|_| v.starts_with('{')) {
                        out.push(call(format!("DT_PROP_LEN(node, {x})"), l));
                    }
                }
                return (out, None);
            }
            // The controller helpers of devicetree/clocks.h, reset.h, dma.h, pwms.h,
            // io-channels.h and gpio.h.
            let ctlr = match prop {
                "clocks" => Some("DT_CLOCKS_CTLR"),
                "resets" => Some("DT_RESET_CTLR"),
                "dmas" => Some("DT_DMAS_CTLR"),
                "pwms" => Some("DT_PWMS_CTLR"),
                "io-channels" => Some("DT_IO_CHANNELS_CTLR"),
                _ => None,
            };
            let gpio = prop == "gpios" || prop.ends_with("-gpios");
            let (mut rows, mut names) = (Vec::new(), Vec::<String>::new());
            let mut pha = Vec::new();
            for i in (0..).take_while(|i| own(&format!("{at}_IDX_{i}_EXISTS")).is_some()) {
                let Some(ph) = own(&format!("{at}_IDX_{i}_PH")) else {
                    continue;
                };
                let c = match (ctlr, i) {
                    (Some(h), 0) => format!("{h}(node)"),
                    (Some(h), i) => format!("{h}_BY_IDX(node, {i})"),
                    (None, 0) if gpio => format!("DT_GPIO_CTLR(node, {x})"),
                    (None, i) if gpio => format!("DT_GPIO_CTLR_BY_IDX(node, {x}, {i})"),
                    _ if own(&at) == Some(ph) => format!("DT_PHANDLE(node, {x})"),
                    _ => format!("DT_PHANDLE_BY_IDX(node, {x}, {i})"),
                };
                let (value, node) = named(ph);
                let mut e = Entry {
                    cells: vec![who_at(&node)],
                    node: node.clone(),
                    ..Entry::default()
                };
                e.calls.push(Call {
                    call: c,
                    value: Some(value),
                    node,
                });
                let mut vals = Vec::new();
                for (cell, v) in cells(format!("{at}_IDX_{i}_VAL_")) {
                    let v = v.parse::<u64>().map_or(v.clone(), |v| format!("{v:#x}"));
                    e.calls
                        .push(call(format!("DT_PHA_BY_IDX(node, {x}, {i}, {cell})"), &v));
                    if !names.contains(&cell) {
                        names.push(cell.clone());
                    }
                    vals.push((cell, v));
                }
                pha.push(vals);
                rows.push(e);
            }
            for (r, vals) in rows.iter_mut().zip(pha) {
                let cell = |name: &String| vals.iter().find(|(c, _)| c == name);
                r.cells.extend(
                    names
                        .iter()
                        .map(|n| cell(n).map_or(String::new(), |c| c.1.clone())),
                );
            }
            out = flat(&rows);
            let count = match prop {
                "clocks" => call("DT_NUM_CLOCKS(node)".into(), len.unwrap_or("0")),
                _ => call(format!("DT_PROP_LEN(node, {x})"), len.unwrap_or("0")),
            };
            match (prop, len) {
                ("clocks", Some(_)) => out.push(count.clone()),
                (_, Some(l)) if l != "1" => out.push(count.clone()),
                _ => {}
            }
            let head = match (ctlr, gpio) {
                (Some(h), _) => format!("{h}_BY_IDX(node, i)"),
                (None, true) => format!("DT_GPIO_CTLR_BY_IDX(node, {x}, i)"),
                (None, false) => format!("DT_PHANDLE_BY_IDX(node, {x}, i)"),
            };
            let mut shapes = vec![head];
            if !names.is_empty() {
                shapes.push(format!("DT_PHA_BY_IDX(node, {x}, i, <cell>)"));
            }
            let first = if ctlr.is_some() || gpio {
                "CTLR"
            } else {
                "PHANDLE"
            };
            let columns = std::iter::once(first.to_string()).chain(names).collect();
            return (out.clone(), table(&out, count, shapes, columns, rows));
        }
    }
    (out, None)
}

/// A value as the header writes it, each number that a comment gives in hex in that form:
/// `{1024 /* 0x400 */}` is `{0x400}`.
fn shown(v: &str) -> String {
    let (mut out, mut rest) = (String::new(), v);
    while let Some((head, tail)) = rest.split_once(" /* ") {
        let (hex, after) = tail.split_once(" */").unwrap_or((tail, ""));
        let num = head.trim_end_matches(|c: char| c.is_ascii_digit());
        out += num;
        out += hex;
        rest = after;
    }
    out + rest
}

/// What C code names: one node, or the nodes a macro runs for.
pub enum Named {
    Node(String),
    Each(Vec<Each>),
}

/// The nodes a function-like macro runs for: `what` they are, such as `okay child of /soc/tsc`,
/// and the `call` on 1-based `line` that runs it, such as `DT_FOREACH_CHILD_STATUS_OKAY`.
pub struct Each {
    pub what: String,
    pub call: String,
    pub line: usize,
    pub nodes: Vec<String>,
}

/// The value `devicetree_generated.h` gives property `prop` of node `n`, as [`shown`] writes it.
pub fn value(p: &Project, n: &Node, prop: &str) -> Option<String> {
    let d = p.index()?.defines(&path_ident(&n.path))?;
    let at = format!("_P_{}", ident(prop));
    d.own.iter().find(|(k, _)| *k == at).map(|(_, v)| shown(v))
}

/// The node, or the nodes, and the property that the C code at byte `col` of 0-based `row` of
/// `text` names: a node macro (`DT_NODELABEL`, `DT_ALIAS`, `DT_CHOSEN`, `DT_PATH`, `DT_CHILD`,
/// `DT_INST`, `DT_DRV_INST`, `DT_ROOT`) or a name the file `#define`s to one, else the innermost
/// call on one. The call's property is its second argument when a node has it or its binding
/// knows it (`DT_PROP(node, prop)`), `reg` for `DT_REG_*` and `interrupts` for `DT_IRQ*`; a
/// `DT_INST_*` call takes instance numbers of the file's `DT_DRV_COMPAT`. A parameter of a
/// function-like macro names the nodes that the macro's callers in `text` pass it, up to a
/// `DT_FOREACH_*` call that names the macro.
pub fn c_at(p: &Project, text: &str, row: usize, col: usize) -> Option<(Named, Option<String>)> {
    let mut defines: HashMap<&str, Vec<(usize, &str)>> = HashMap::new();
    let objects = text.lines().enumerate().filter_map(|(i, l)| {
        let (name, rest) = define(l)?;
        let body = rest.split("//").next()?.split("/*").next()?;
        let body = body.trim().trim_end_matches('\\').trim_end();
        (!body.starts_with('(')).then_some((name, (i, body)))
    });
    objects.for_each(|(name, d)| defines.entry(name).or_default().push(d));
    let macros = text.lines().enumerate().filter_map(|(i, l)| {
        let (name, rest) = define(l)?;
        let params = rest.strip_prefix('(')?.split_once(')')?.0;
        let more = (text.lines().skip(i)).take_while(|l| l.trim_end().ends_with('\\'));
        Some(Macro {
            name,
            params: params.split(',').map(str::trim).collect(),
            rows: i..=i + more.count(),
        })
    });
    let r = Resolver {
        p,
        defines,
        text,
        macros: macros.collect(),
    };
    let line = text.lines().nth(row)?;
    let (b, col) = (line.as_bytes(), col.min(line.len()));
    let start = b[..col]
        .iter()
        .rposition(|&c| !word(c))
        .map_or(0, |i| i + 1);
    let end = col
        + b[col..]
            .iter()
            .position(|&c| !word(c))
            .unwrap_or(b.len() - col);
    if start < end {
        if let Some(n) = r.node(&line[start..end], row, 4) {
            return Some((Named::Node(n), None));
        }
        if let Some(e) = r.param(row, &line[start..end], 4) {
            return Some((Named::Each(e), None));
        }
    }
    let (span, name, args) = (calls(line).into_iter())
        .filter(|(s, ..)| s.contains(&col))
        .min_by_key(|(s, ..)| s.len())?;
    if let Some(n) = r.node(&line[span], row, 4) {
        return Some((Named::Node(n), None));
    }
    let base = name.replacen("DT_INST_", "DT_", 1);
    let arg = args.first()?.trim();
    let n = match base != name {
        true => r.node(&format!("DT_DRV_INST({arg})"), row, 4),
        false => r.node(arg, row, 4),
    };
    let named = match n {
        Some(n) => Named::Node(n),
        None => Named::Each(r.param(row, arg, 4)?),
    };
    let paths = match &named {
        Named::Node(n) => vec![n],
        Named::Each(e) => e.iter().flat_map(|e| &e.nodes).collect(),
    };
    let nodes: Vec<&Node> = paths.iter().filter_map(|n| p.merged.find_path(n)).collect();
    let mut names: Vec<String> = nodes
        .iter()
        .flat_map(|n| &n.props)
        .map(|q| q.name.clone())
        .collect();
    if let Named::Each(_) = named {
        let bound = nodes.iter().filter_map(|n| p.node_binding(n));
        names.extend(bound.flat_map(|b| b.properties.into_keys()));
    }
    let prop = match () {
        _ if base.starts_with("DT_REG_") => Some("reg".to_string()),
        _ if base.starts_with("DT_IRQ") => Some("interrupts".to_string()),
        _ => args
            .get(1)
            .and_then(|a| names.iter().find(|x| ident(x) == a.trim()).cloned()),
    };
    let prop = prop.filter(|x| names.contains(x));
    Some((named, prop))
}

/// The name of the macro that line `l` `#define`s, and the rest of the line after it.
fn define(l: &str) -> Option<(&str, &str)> {
    let d = l.trim_start().strip_prefix('#')?.trim_start();
    let d = d
        .strip_prefix("define")?
        .strip_prefix([' ', '\t'])?
        .trim_start();
    let end = d.bytes().position(|b| !word(b)).unwrap_or(d.len());
    (end > 0).then(|| (&d[..end], &d[end..]))
}

/// A function-like macro of the file and the 0-based rows its `#define` spans.
struct Macro<'a> {
    name: &'a str,
    params: Vec<&'a str>,
    rows: RangeInclusive<usize>,
}

/// The C code of one file and the macros it defines, an object-like one with the 0-based row
/// of each `#define`.
struct Resolver<'a> {
    p: &'a Project,
    defines: HashMap<&'a str, Vec<(usize, &'a str)>>,
    text: &'a str,
    macros: Vec<Macro<'a>>,
}

impl Resolver<'_> {
    /// The body of object-like macro `name` on 0-based `row`: its last `#define` above the row,
    /// else its first, as a file that defines `DT_DRV_COMPAT` again for each driver it holds.
    fn def(&self, name: &str, row: usize) -> Option<&str> {
        let all = self.defines.get(name)?;
        all.iter()
            .rev()
            .find(|d| d.0 <= row)
            .or(all.first())
            .map(|d| d.1)
    }

    /// The nodes that parameter `name` of the macro around 0-based `row` stands for, through at
    /// most `depth` macros.
    fn param(&self, row: usize, name: &str, depth: usize) -> Option<Vec<Each>> {
        let m = self.macros.iter().find(|m| m.rows.contains(&row))?;
        let i = m.params.iter().position(|x| *x == name)?;
        let mut out = Vec::new();
        self.each(m, i, depth, &mut out);
        out.retain(|e| !e.nodes.is_empty());
        (!out.is_empty()).then_some(out)
    }

    /// Into `out`, the nodes that parameter `i` of macro `m` takes from its callers: a call of
    /// `m` with a node or an instance number, another macro that passes on one of its own
    /// parameters, through at most `depth` of them, or a `DT_FOREACH_*` call that names `m`.
    fn each(&self, m: &Macro, i: usize, depth: usize, out: &mut Vec<Each>) {
        for (row, line) in self.text.lines().enumerate() {
            for (_, name, args) in calls(line) {
                let around = self.macros.iter().find(|c| c.rows.contains(&row));
                let found = match name {
                    _ if name == m.name => {
                        let Some(a) = args.get(i).map(|a| a.trim()) else {
                            continue;
                        };
                        if around.is_some_and(|c| c.name == m.name) {
                            continue;
                        }
                        if around.is_some_and(|c| c.params.contains(&a)) {
                            if depth > 0 {
                                out.extend(self.param(row, a, depth - 1).into_iter().flatten());
                            }
                            continue;
                        }
                        let inst = || self.node(&format!("DT_DRV_INST({a})"), row, 4);
                        let n = self.node(a, row, 4).or_else(inst);
                        n.map(|n| vec![(format!("{} call", m.name), vec![n])])
                    }
                    _ if i == 0 && depth > 0 => self.foreach(row, name, &args, m.name, depth - 1),
                    _ => None,
                };
                for (what, nodes) in found.into_iter().flatten() {
                    let same =
                        |e: &&mut Each| e.what == what && e.call == name && e.line == row + 1;
                    match out.iter_mut().find(same) {
                        Some(e) => {
                            let new: Vec<String> =
                                nodes.into_iter().filter(|n| !e.nodes.contains(n)).collect();
                            e.nodes.extend(new);
                        }
                        None => out.push(Each {
                            what,
                            call: name.to_string(),
                            line: row + 1,
                            nodes,
                        }),
                    }
                }
            }
        }
    }

    /// What call `name(args)` on 0-based `row` runs macro `f` for and the nodes, when it is a
    /// `DT_FOREACH_*` call that names `f`: `DT_FOREACH_CHILD` and `DT_INST_FOREACH_CHILD` with
    /// their `_STATUS_OKAY`, `_SEP` and `_VARGS` forms, `DT_FOREACH_STATUS_OKAY` and
    /// `DT_INST_FOREACH_STATUS_OKAY`. A parent that is a parameter of the macro around the call
    /// is followed through at most `depth` macros.
    fn foreach(
        &self,
        row: usize,
        name: &str,
        args: &[&str],
        f: &str,
        depth: usize,
    ) -> Option<Vec<(String, Vec<String>)>> {
        let arg = |k: usize| args.get(k).map(|a| a.trim());
        let vargs = |rest: &str| ["", "_VARGS"].contains(&rest);
        let okay = |n: &&Node| n.status() == "okay";
        // A compatible as its macros name it, as the devicetree writes it.
        let compat = |c: &str| {
            let mut all = self.p.merged.walk().flat_map(|n| n.compatibles());
            all.find(|x| ident(x) == c).unwrap_or(c).to_string()
        };
        let child = (name.strip_prefix("DT_FOREACH_CHILD").map(|r| (false, r)))
            .or_else(|| Some((true, name.strip_prefix("DT_INST_FOREACH_CHILD")?)));
        if let Some((inst, rest)) = child {
            let (ok, rest) = rest
                .strip_prefix("_STATUS_OKAY")
                .map_or((false, rest), |r| (true, r));
            let forms = ["", "_SEP", "_VARGS", "_SEP_VARGS"];
            if !forms.contains(&rest) || arg(1)? != f {
                return None;
            }
            let a = arg(0)?;
            let parent = match inst {
                true => self.node(&format!("DT_DRV_INST({a})"), row, 4),
                false => self.node(a, row, 4),
            };
            let parents = match parent {
                Some(n) => vec![n],
                None => (self.param(row, a, depth)?.into_iter())
                    .flat_map(|e| e.nodes)
                    .collect(),
            };
            let kids = |parent: String| {
                let n = self.p.merged.find_path(&parent)?;
                let kids = n.children.iter().filter(|c| !ok || okay(c));
                let what = format!("{}child of {parent}", if ok { "okay " } else { "" });
                Some((what, kids.map(|c| c.path.clone()).collect()))
            };
            return Some(parents.into_iter().filter_map(kids).collect());
        }
        if name
            .strip_prefix("DT_FOREACH_STATUS_OKAY")
            .is_some_and(vargs)
            && arg(1)? == f
        {
            let c = arg(0)?;
            let all = self.p.merged.walk().filter(okay);
            let nodes = all.filter(|n| n.compatibles().any(|x| ident(x) == c));
            let what = format!("okay {} node", compat(c));
            return Some(vec![(what, nodes.map(|n| n.path.clone()).collect())]);
        }
        if name
            .strip_prefix("DT_INST_FOREACH_STATUS_OKAY")
            .is_some_and(vargs)
            && arg(0)? == f
        {
            let c = self.def("DT_DRV_COMPAT", row)?;
            let all = (0..).map_while(|k| self.node(&format!("DT_INST({k}, {c})"), row, 4));
            let ok = |n: &String| self.p.merged.find_path(n).is_some_and(|n| okay(&n));
            let nodes = all.filter(ok);
            let what = format!("okay instance of {}", compat(c));
            return Some(vec![(what, nodes.collect())]);
        }
        None
    }

    /// The path of the node C expression `e` on 0-based `row` names, through at most `depth` of
    /// the file's macros.
    fn node(&self, e: &str, row: usize, depth: usize) -> Option<String> {
        let e = e.trim();
        if let Some(body) = self.def(e, row) {
            return self.node(body, row, depth.checked_sub(1)?);
        }
        if e == "DT_ROOT" {
            return Some("/".into());
        }
        let (_, name, args) = calls(e).into_iter().find(|(s, ..)| *s == (0..e.len()))?;
        let arg = |i: usize| {
            args.get(i)
                .map(|a| self.def(a.trim(), row).unwrap_or(a.trim()))
        };
        let key = match name {
            "DT_NODELABEL" => format!("DT_N_NODELABEL_{}", arg(0)?),
            "DT_ALIAS" => format!("DT_N_ALIAS_{}", arg(0)?),
            "DT_CHOSEN" => format!("DT_CHOSEN_{}", arg(0)?),
            "DT_INST" => format!("DT_N_INST_{}_{}", arg(0)?, arg(1)?),
            "DT_DRV_INST" => {
                let compat = self.def("DT_DRV_COMPAT", row)?;
                format!("DT_N_INST_{}_{compat}", arg(0)?)
            }
            "DT_PATH" => args.iter().fold("DT_N".into(), |s, a| s + "_S_" + a.trim()),
            "DT_CHILD" => path_ident(&self.node(arg(0)?, row, depth)?) + "_S_" + arg(1)?,
            _ => return None,
        };
        let index = self.p.index();
        let m = self.p.merged.walk().find(|m| {
            let id = path_ident(&m.path);
            id == key
                || (index.and_then(|i| i.defines(&id))).is_some_and(|d| d.names.contains(&key))
        });
        m.map(|m| m.path.clone())
    }
}

fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Every call `name(args)` that closes on `line`: its span, its name and its arguments, split
/// at the commas outside parentheses.
fn calls(line: &str) -> Vec<(Range<usize>, &str, Vec<&str>)> {
    let b = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if !word(b[i]) {
            i += 1;
            continue;
        }
        let end = i + b[i..].iter().position(|&c| !word(c)).unwrap_or(b.len() - i);
        let open = end
            + b[end..]
                .iter()
                .take_while(|c| c.is_ascii_whitespace())
                .count();
        let (mut depth, mut from, mut args) = (0, open + 1, Vec::new());
        let call = b.get(open) == Some(&b'(');
        for (j, &c) in b.iter().enumerate().skip(open).filter(|_| call) {
            match c {
                b'(' => depth += 1,
                b',' if depth == 1 => {
                    args.push(&line[from..j]);
                    from = j + 1;
                }
                b')' if depth == 1 => {
                    args.push(&line[from..j]);
                    out.push((i..j + 1, &line[i..end], args));
                    break;
                }
                b')' => depth -= 1,
                _ => {}
            }
        }
        i = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_nodes_and_compatibles() {
        assert_eq!(ident("st,stm32-uart"), "st_stm32_uart");
        assert_eq!(
            path_ident("/soc/serial@40010000"),
            "DT_N_S_soc_S_serial_40010000"
        );
        assert_eq!(path_ident("/"), "DT_N");
        let node = |path: &str, labels: &[&str]| Node {
            path: path.into(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
            ..Node::default()
        };
        let uart4 = ["DT_NODELABEL(uart4)", "&uart4"];
        assert_eq!(refs(&node("/soc/serial@40010000", &["uart4"])), uart4);
        assert_eq!(refs(&node("&uart4", &[])), uart4);
        let pin = node("/soc/pin-controller@50002000/usart2_tx_pa2", &[]);
        let c = "DT_PATH(soc, pin_controller_50002000, usart2_tx_pa2)";
        assert_eq!(
            refs(&pin),
            [c, "/soc/pin-controller@50002000/usart2_tx_pa2"]
        );
        assert_eq!(refs(&node("/", &[])), ["DT_ROOT", "/"]);
        assert_eq!(
            refs(&node("&i2c1/sensor@1", &[])),
            ["DT_CHILD(DT_NODELABEL(i2c1), sensor_1)", "&i2c1/sensor@1"]
        );
        assert_eq!(
            refs(&node("&{/soc/serial@40010000}", &[])),
            ["DT_PATH(soc, serial_40010000)", "/soc/serial@40010000"]
        );
        assert_eq!(dt_has_name("st,stm32-uart"), "DT_HAS_ST_STM32_UART_ENABLED");
        assert_eq!(dt_has_name("vnd,a.b@c/d+e"), "DT_HAS_VND_A_B_C_D_E_ENABLED");
    }

    /// Entry names that part inside a multibyte character keep their whole names.
    #[test]
    fn entry_names_part_inside_a_character() {
        let names = entry_names("<PIN_Aé 0 &gpio0 1 0>, <PIN_Aè 0 &gpio0 2 0>");
        assert_eq!(names, [Some("Aé".into()), Some("Aè".into())]);
    }

    #[test]
    fn values_in_the_hex_their_comments_give() {
        assert_eq!(shown("{1024 /* 0x400 */, 7 /* 0x7 */}"), "{0x400, 0x7}");
        assert_eq!(shown("115200"), "115200");
    }
}
