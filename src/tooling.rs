//! Where the build's tooling uses a node: the `dt_*` calls of the CMake files the build read, the
//! memory regions of the linker script, the `filter:` of the application's test scenarios, the
//! address of the flash runner's `--dt-flash` and the other images of a sysbuild build.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::Deserialize;

use crate::kconfig::Value;
use crate::source::{Doc, Node};
use crate::usage::{How, Use, node_uses, path_ident};

/// The chosen nodes Zephyr's linker scripts make a `MEMORY` region of.
const CHOSEN_REGIONS: [(&str, &str); 5] = [
    ("zephyr,sram", "RAM"),
    ("zephyr,flash", "FLASH"),
    ("zephyr,code-partition", "FLASH"),
    ("zephyr,itcm", "ITCM"),
    ("zephyr,dtcm", "DTCM"),
];

/// Build tooling data read once and reused for every node.
#[derive(Debug, Default)]
pub struct Tooling {
    calls: Vec<Call>,
    /// `zephyr/linker.cmd` and its text.
    pub(crate) linker: Option<(PathBuf, String)>,
    regions: Vec<Region>,
    /// Node path to the address and size of its first `reg` entry, from `devicetree_generated.h`:
    /// translated as Zephyr's `DT_REG_ADDR` gives it.
    regs: HashMap<String, (u64, u64)>,
    filters: Vec<Filter>,
    runner: Option<Runner>,
    /// The other images of a sysbuild build: name, `zephyr.dts` and its tree.
    images: Vec<(String, PathBuf, Doc)>,
}

/// Whether a CMake call ran, decided on the `if()` blocks around it and the build's `.config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    Yes,
    /// Not run: the condition that is false and the `.config` values that make it so.
    No(String),
    /// A condition dtective cannot decide, as written.
    Maybe(String),
}

/// A `dt_*` call in a CMake file.
#[derive(Debug)]
struct Call {
    file: PathBuf,
    line: usize,
    func: String,
    /// The variable it sets.
    out: String,
    /// How it names a node: kind and name as written.
    names: Option<(Kind, String)>,
    /// The variable of a `PATH "${var}"` argument.
    path_var: Option<String>,
    guards: Vec<Guard>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Label,
    Alias,
    Chosen,
    Path,
    Compat,
}

/// A condition a call needs: `cond` must evaluate to `want`.
#[derive(Debug, Clone)]
struct Guard {
    /// The condition's tokens; empty for one dtective cannot read, such as a function body.
    cond: Vec<String>,
    want: bool,
    /// As written, e.g. `if(NOT CONFIG_XIP)` or `else of if(CONFIG_X)`.
    text: String,
}

/// A `MEMORY` region of the linker script.
#[derive(Debug)]
struct Region {
    line: usize,
    name: String,
    attrs: String,
    origin: Option<u64>,
    length: Option<u64>,
}

impl Region {
    /// `RAM (wx) : ORIGIN = 0x20000000, LENGTH = 32 KiB`, when both values compute.
    fn text(&self) -> Option<String> {
        let (o, l) = (self.origin?, self.length?);
        let (name, attrs) = (&self.name, &self.attrs);
        // The linker's own length, exact when it is not a round size.
        let len = match l % 1024 {
            0 => size(l),
            _ => format!("{l:#x}"),
        };
        Some(format!(
            "{name} ({attrs}) : ORIGIN = {o:#x}, LENGTH = {len}"
        ))
    }
}

impl Guard {
    fn new(cond: Vec<String>, want: bool, text: String) -> Self {
        Guard { cond, want, text }
    }
}

/// A test scenario's filter and the names its `dt_*` functions take.
#[derive(Debug)]
struct Filter {
    file: PathBuf,
    line: usize,
    scenario: String,
    expr: String,
    args: Vec<String>,
}

/// `zephyr/runners.yaml`: the line of the first `--dt-flash=y`, the runners that pass it and
/// the default flash runner.
#[derive(Debug)]
struct Runner {
    file: PathBuf,
    line: usize,
    dt_flash: Vec<String>,
    default: String,
}

impl Tooling {
    /// Reads the build in `build`, the test scenarios of `app` and, through `header` (the text of
    /// `devicetree_generated.h`) and `ords` (its node paths), the address of every node.
    pub fn new(
        build: &Path,
        app: Option<&Path>,
        header: &str,
        ords: &HashMap<String, u32>,
    ) -> Self {
        let linker = build.join("zephyr/linker.cmd");
        let linker = fs::read_to_string(&linker).ok().map(|t| (linker, t));
        Tooling {
            calls: cmake_calls(&cmake_files(build)),
            regions: linker.as_ref().map(|(_, t)| regions(t)).unwrap_or_default(),
            linker,
            regs: regs(header, ords),
            filters: app.map(filters).unwrap_or_default(),
            runner: runner(&build.join("zephyr/runners.yaml")),
            images: images(build),
        }
    }

    /// The `MEMORY` region named `name` on 1-based `line` of the linker script, its values decoded.
    pub(crate) fn region_at(&self, line: usize, name: &str) -> Option<String> {
        let r = self
            .regions
            .iter()
            .find(|r| r.line == line && r.name == name);
        r.and_then(Region::text)
    }

    /// Every use of `node` by the build tooling; `config` gives a `.config` value by name without
    /// `CONFIG_`, `None` while the values are unknown.
    pub fn uses(&self, doc: &Doc, node: &Node, config: &dyn Fn(&str) -> Option<Value>) -> Vec<Use> {
        let node = doc.resolve(node);
        let names = names_of(doc, node);
        let mut out = Vec::new();

        for (k, c) in self.calls.iter().enumerate() {
            let Some((_, arg)) = (c.names.as_ref()).filter(|(kind, n)| named(&names, *kind, n))
            else {
                continue;
            };
            // The calls after it in the file that take the path it returned, until it is set again.
            let mut outputs = Vec::new();
            for d in self.calls[k + 1..].iter().take_while(|d| d.file == c.file) {
                if d.path_var.as_ref() == Some(&c.out) && !outputs.contains(&d.out) {
                    outputs.push(d.out.clone());
                }
                if d.out == c.out {
                    break;
                }
            }
            out.push(Use {
                file: c.file.clone(),
                line: Some(c.line),
                how: How::Cmake {
                    call: format!("{}(… \"{arg}\")", c.func),
                    outputs,
                    run: run(&c.guards, config),
                },
            });
        }

        out.extend(self.linker_uses(doc, node, &names));
        out.extend(self.runner_uses(node, &names, config));

        for f in &self.filters {
            if (f.args.iter()).any(|a| names.iter().any(|(k, n)| *k != Kind::Alias && n == a)) {
                out.push(Use {
                    file: f.file.clone(),
                    line: Some(f.line),
                    how: How::Filter {
                        scenario: f.scenario.clone(),
                        expr: f.expr.clone(),
                    },
                });
            }
        }

        for (name, dts, other) in &self.images {
            let Some(n) = other.find_path(&node.path) else {
                continue;
            };
            let chosen = (names_of(other, n).into_iter())
                .filter_map(|(k, c)| (k == Kind::Chosen).then_some(c))
                .collect();
            out.push(Use {
                file: dts.clone(),
                line: Some(n.row + 1),
                how: How::Image {
                    name: name.clone(),
                    okay: n.okay(),
                    chosen,
                },
            });
        }
        out
    }

    /// The `MEMORY` regions made from a chosen node: the region the chosen name maps to whose
    /// `ORIGIN` is the node's address and whose `LENGTH` fits its size, the smallest such node
    /// of those chosen for the region when several are.
    fn linker_uses(&self, doc: &Doc, node: &Node, names: &[(Kind, String)]) -> Vec<Use> {
        let Some((file, _)) = &self.linker else {
            return Vec::new();
        };
        let own = node
            .prop("zephyr,memory-region")
            .and_then(|p| p.strs().next());
        let chosen = doc.find_path("/chosen");
        let mut out = Vec::new();
        for (c, region) in CHOSEN_REGIONS {
            if !named(names, Kind::Chosen, c) || own == Some(region) {
                continue;
            }
            for r in self.regions.iter().filter(|r| r.name == region) {
                let (Some(origin), Some(length), Some(text)) = (r.origin, r.length, r.text())
                else {
                    continue;
                };
                // Every node chosen for this region, by path.
                let candidates = CHOSEN_REGIONS.iter().filter(|(_, x)| *x == region);
                let paths = candidates.filter_map(|(c, _)| {
                    let p = chosen?.prop(c)?;
                    let n = p
                        .refs()
                        .first()
                        .and_then(|r| crate::binding::target(doc, r));
                    let path = n.map(|n| n.path.as_str()).or(p.strs().next())?;
                    Some(path)
                });
                let fits = |p: &&str| {
                    self.regs
                        .get(*p)
                        .is_some_and(|(a, s)| *a == origin && *s >= length)
                };
                let best = paths.filter(fits).min_by_key(|p| self.regs[*p].1);
                if best == Some(node.path.as_str()) {
                    out.push(Use {
                        file: file.clone(),
                        line: Some(r.line),
                        how: How::Linker(text),
                    });
                }
            }
        }
        out
    }

    /// `west flash` writes where a runner with `--dt-flash=y` puts it, as Zephyr's runners do:
    /// the `zephyr,code-partition` address when `FLASH_USES_MAPPED_PARTITION` is set, else
    /// `FLASH_BASE_ADDRESS` (the `zephyr,flash` address) plus `FLASH_LOAD_OFFSET`.
    fn runner_uses(
        &self,
        node: &Node,
        names: &[(Kind, String)],
        config: &dyn Fn(&str) -> Option<Value>,
    ) -> Vec<Use> {
        let Some(r) = self.runner.as_ref().filter(|r| !r.dt_flash.is_empty()) else {
            return Vec::new();
        };
        let y = |n: &str| config(n).is_some_and(|v| v.is_y());
        let num = |n: &str| match config(n)? {
            Value::Set { value, .. } => number(&value),
            _ => None,
        };
        let chosen = |c: &str| named(names, Kind::Chosen, c);
        let reg = self.regs.get(&node.path).map(|r| r.0);
        let address = if y("FLASH_USES_MAPPED_PARTITION") {
            reg.filter(|_| chosen("zephyr,code-partition"))
        } else {
            let base = num("FLASH_BASE_ADDRESS");
            let base = base.filter(|b| chosen("zephyr,flash") && reg == Some(*b));
            let offset = match y("HAS_FLASH_LOAD_OFFSET") {
                true => num("FLASH_LOAD_OFFSET").unwrap_or(0),
                false => 0,
            };
            base.map(|b| b + offset)
        };
        let Some(address) = address else {
            return Vec::new();
        };
        vec![Use {
            file: r.file.clone(),
            line: Some(r.line),
            how: How::Runner {
                runners: r.dt_flash.clone(),
                default: r.dt_flash.contains(&r.default),
                address,
            },
        }]
    }
}

/// The names a node goes by in `doc`: labels, path, compatibles, aliases (also as a path, which
/// they stand for) and chosen names.
fn names_of(doc: &Doc, node: &Node) -> Vec<(Kind, String)> {
    let mut out: Vec<(Kind, String)> = (node.labels.iter())
        .map(|l| (Kind::Label, l.clone()))
        .chain([(Kind::Path, node.path.clone())])
        .chain(node.compatibles().map(|c| (Kind::Compat, c.to_string())))
        .collect();
    for u in node_uses(doc, Path::new(""), node) {
        match u.how {
            How::Node { node, prop } if node == "/aliases" => {
                out.extend([(Kind::Alias, prop.clone()), (Kind::Path, prop)])
            }
            How::Node { node, prop } if node == "/chosen" => out.push((Kind::Chosen, prop)),
            _ => {}
        }
    }
    out
}

/// Whether `names` hold `name` of `kind`.
fn named(names: &[(Kind, String)], kind: Kind, name: &str) -> bool {
    names.iter().any(|(k, n)| *k == kind && n == name)
}

/// Whether a call with `guards` ran.
fn run(guards: &[Guard], config: &dyn Fn(&str) -> Option<Value>) -> Run {
    let mut maybe = None;
    for g in guards {
        match eval(&g.cond, config) {
            Some(v) if v == g.want => {}
            Some(_) => {
                let values = g.cond.iter().filter_map(|t| t.strip_prefix("CONFIG_"));
                let values: Vec<String> = values.map(|n| shown(n, config(n))).collect();
                let mut why = g.text.clone();
                if !values.is_empty() {
                    why = format!("{why}, {}", values.join(", "));
                }
                return Run::No(why);
            }
            None => maybe = maybe.or(Some(g.text.clone())),
        }
    }
    maybe.map_or(Run::Yes, Run::Maybe)
}

/// `XIP=y · .config:85`, `XIP is not set · .config:85` or `XIP is not in .config`.
fn shown(name: &str, v: Option<Value>) -> String {
    match v {
        Some(Value::Set { line, value }) => format!("{name}={value} · .config:{line}"),
        Some(Value::NotSet { line }) => format!("{name} is not set · .config:{line}"),
        _ => format!("{name} is not in .config"),
    }
}

/// A CMake `if()` condition on `CONFIG_` symbols: `NOT`, `AND`, `OR`, parentheses, `DEFINED`
/// and constants; `None` when it holds anything else that decides it.
fn eval(t: &[String], config: &dyn Fn(&str) -> Option<Value>) -> Option<bool> {
    let mut i = 0;
    let v = or(t, &mut i, config);
    if i == t.len() { v } else { None }
}

type Config<'a> = &'a dyn Fn(&str) -> Option<Value>;

fn or(t: &[String], i: &mut usize, c: Config) -> Option<bool> {
    join(t, i, c, "OR", and)
}

fn and(t: &[String], i: &mut usize, c: Config) -> Option<bool> {
    join(t, i, c, "AND", not)
}

/// Operands of `next` joined by `word`: `OR` is true when one side is, `AND` false when one is,
/// whatever the other side.
fn join(t: &[String], i: &mut usize, c: Config, word: &str, next: Step) -> Option<bool> {
    let wins = word == "OR";
    let mut v = next(t, i, c);
    while t.get(*i).is_some_and(|w| w == word) {
        *i += 1;
        let r = next(t, i, c);
        v = match (v, r) {
            _ if v == Some(wins) || r == Some(wins) => Some(wins),
            (Some(_), Some(_)) => Some(!wins),
            _ => None,
        };
    }
    v
}

type Step = fn(&[String], &mut usize, Config) -> Option<bool>;

fn not(t: &[String], i: &mut usize, c: Config) -> Option<bool> {
    if t.get(*i).is_some_and(|w| w == "NOT") {
        *i += 1;
        return not(t, i, c).map(|b| !b);
    }
    atom(t, i, c)
}

fn atom(t: &[String], i: &mut usize, c: Config) -> Option<bool> {
    let word = |w: &String| w.chars().all(|c| c.is_ascii_uppercase() || c == '_');
    let op =
        |w: &String| word(w) && !w.starts_with("CONFIG_") && !["AND", "OR"].contains(&w.as_str());
    let tok = t.get(*i)?;
    *i += 1;
    let v = match tok.as_str() {
        "(" => {
            let v = or(t, i, c);
            *i += usize::from(t.get(*i).is_some_and(|w| w == ")"));
            v
        }
        "DEFINED" => {
            *i += 1;
            let name = t.get(*i - 1).and_then(|n| n.strip_prefix("CONFIG_"));
            name.and_then(c).map(|v| matches!(v, Value::Set { .. }))
        }
        // Another test of the next word: EXISTS, TARGET, COMMAND...
        _ if op(tok) => {
            *i += 1;
            None
        }
        w => truth(w, c),
    };
    // A comparison: STREQUAL, GREATER, IN_LIST...
    if t.get(*i).is_some_and(op) {
        *i += 2;
        return None;
    }
    v
}

/// A word of a condition as CMake reads it: a `CONFIG_` variable or a constant.
fn truth(w: &str, c: Config) -> Option<bool> {
    let falsy = |v: &str| {
        let v = v.trim_matches('"').to_ascii_uppercase();
        ["", "0", "OFF", "NO", "FALSE", "N", "IGNORE", "NOTFOUND"].contains(&v.as_str())
            || v.ends_with("-NOTFOUND")
    };
    match w.strip_prefix("CONFIG_") {
        Some(name) => c(name).map(|v| matches!(v, Value::Set { value, .. } if !falsy(&value))),
        None if falsy(w) => Some(false),
        None => ["1", "ON", "YES", "TRUE", "Y"]
            .contains(&w.to_ascii_uppercase().as_str())
            .then_some(true),
    }
}

/// The CMake files the build read: the inputs of `build.ninja`'s `RERUN_CMAKE` edge.
fn cmake_files(build: &Path) -> Vec<PathBuf> {
    let Ok(text) = fs::read_to_string(build.join("build.ninja")) else {
        return Vec::new();
    };
    let edge = text
        .lines()
        .find(|l| l.starts_with("build build.ninja") && l.contains(": RERUN_CMAKE"))
        .map(|l| l.replace("$$", "\0").replace("$ ", "\x01"));
    let inputs = edge
        .as_deref()
        .and_then(|l| l.split_once(" | "))
        .map_or("", |(_, r)| r);
    let inputs = inputs.split(" || ").next().unwrap_or_default();
    inputs
        .split(' ')
        .filter(|f| f.ends_with(".cmake") || f.ends_with("CMakeLists.txt"))
        .map(|f| build.join(f.replace("$:", ":").replace('\x01', " ").replace('\0', "$")))
        .collect()
}

/// A CMake command: lowercase name, arguments as written, 1-based line.
struct Cmd {
    name: String,
    args: String,
    line: usize,
}

/// Where the comment starting at `i` (a `#`) ends: after its closing `]==]` for a bracket comment
/// `#[==[`, else at the end of the line; and the lines it spans.
fn comment_end(b: &[char], i: usize) -> (usize, usize) {
    let eq = b[i + 1..].iter().skip(1).take_while(|c| **c == '=').count();
    let end = match (b.get(i + 1), b.get(i + 2 + eq)) {
        (Some('['), Some('[')) => {
            let close: Vec<char> = format!("]{}]", "=".repeat(eq)).chars().collect();
            let from = i + 3 + eq;
            let at = b[from..].windows(close.len()).position(|w| w == close);
            at.map_or(b.len(), |at| from + at + close.len())
        }
        _ => (b[i..].iter().position(|c| *c == '\n')).map_or(b.len(), |n| i + n),
    };
    (end, b[i..end].iter().filter(|c| **c == '\n').count())
}

/// The commands of a CMake file, comments dropped.
fn commands(text: &str) -> Vec<Cmd> {
    let b: Vec<char> = text.chars().collect();
    let (mut i, mut line, mut out) = (0, 1, Vec::new());
    let id = |c: char| c.is_ascii_alphanumeric() || c == '_';
    while i < b.len() {
        match b[i] {
            '\n' => line += 1,
            '#' => {
                let (end, lines) = comment_end(&b, i);
                (i, line) = (end, line + lines);
                continue;
            }
            c if id(c) => {
                let start = i;
                while i < b.len() && id(b[i]) {
                    i += 1;
                }
                let name: String = b[start..i].iter().collect::<String>().to_ascii_lowercase();
                while i < b.len() && (b[i] == ' ' || b[i] == '\t') {
                    i += 1;
                }
                if b.get(i) != Some(&'(') {
                    continue;
                }
                let (first, mut depth, mut quoted, mut args) = (line, 0, false, String::new());
                i += 1;
                while i < b.len() {
                    match b[i] {
                        '\n' => line += 1,
                        '\\' if quoted => {
                            args.push('\\');
                            i += 1;
                            line += usize::from(b.get(i) == Some(&'\n'));
                        }
                        '"' => quoted = !quoted,
                        '#' if !quoted => {
                            let (end, lines) = comment_end(&b, i);
                            (i, line) = (end, line + lines);
                            continue;
                        }
                        '(' if !quoted => depth += 1,
                        ')' if !quoted && depth == 0 => break,
                        ')' if !quoted => depth -= 1,
                        _ => {}
                    }
                    args.extend(b.get(i));
                    i += 1;
                }
                out.push(Cmd {
                    name,
                    args,
                    line: first,
                });
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// The arguments of a command: quoted strings keep their quotes, parentheses stand alone.
fn tokens(args: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted) = (Vec::new(), String::new(), false);
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.is_empty() {
            out.push(std::mem::take(cur));
        }
    };
    for c in args.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            '(' | ')' if !quoted => {
                flush(&mut cur, &mut out);
                out.push(c.into());
            }
            c if c.is_whitespace() && !quoted => flush(&mut cur, &mut out),
            c => cur.push(c),
        }
    }
    flush(&mut cur, &mut out);
    out
}

/// An `if()` or a function body open around the commands that follow it.
struct Frame {
    func: bool,
    /// The conditions of the `if()` and `elseif()` seen so far, as written.
    seen: Vec<(Vec<String>, String)>,
    /// What the current branch needs.
    guards: Vec<Guard>,
}

/// The `dt_*` calls of `files`, for the functions with that prefix that one of them defines.
fn cmake_calls(files: &[PathBuf]) -> Vec<Call> {
    let parsed: Vec<(&PathBuf, Vec<Cmd>)> = (files.iter())
        .filter_map(|f| {
            let bytes = fs::read(f).ok()?;
            Some((f, commands(&String::from_utf8_lossy(&bytes))))
        })
        .collect();
    let defined: Vec<String> = (parsed.iter())
        .flat_map(|(_, cmds)| cmds.iter().filter(|c| c.name == "function"))
        .filter_map(|c| c.args.split_whitespace().next())
        .filter(|f| f.starts_with("dt_") && !f.ends_with("_internal"))
        .map(str::to_string)
        .collect();
    let mut out = Vec::new();
    for (file, cmds) in parsed {
        let (mut frames, mut returned): (Vec<Frame>, Vec<Guard>) = (Vec::new(), Vec::new());
        for c in cmds {
            let t = tokens(&c.args);
            let written = format!("{}({})", c.name, crate::source::squash(&c.args));
            match c.name.as_str() {
                "if" => frames.push(Frame {
                    func: false,
                    seen: vec![(t.clone(), written.clone())],
                    guards: vec![Guard::new(t, true, written)],
                }),
                "elseif" | "else" => {
                    let Some(f) = frames.last_mut().filter(|f| !f.func) else {
                        continue;
                    };
                    f.guards = (f.seen.iter())
                        .map(|(cond, text)| {
                            Guard::new(cond.clone(), false, format!("else of {text}"))
                        })
                        .collect();
                    if c.name == "elseif" {
                        f.seen.push((t.clone(), written.clone()));
                        f.guards.push(Guard::new(t, true, written));
                    }
                }
                "function" | "macro" => {
                    let name = t.first().map_or("", String::as_str);
                    frames.push(Frame {
                        func: true,
                        seen: Vec::new(),
                        guards: vec![Guard::new(Vec::new(), true, format!("inside {name}()"))],
                    });
                }
                "endif" | "endfunction" | "endmacro" => {
                    frames.pop();
                }
                // A return at file level skips the rest of the file.
                "return" if !frames.iter().any(|f| f.func) => {
                    let at = format!("return() at line {}", c.line);
                    returned.push(match frames.as_slice() {
                        [] => Guard::new(vec!["FALSE".into()], true, at),
                        [f] if f.guards.len() == 1 => {
                            let g = &f.guards[0];
                            Guard::new(g.cond.clone(), !g.want, format!("{at} under {}", g.text))
                        }
                        _ => Guard::new(Vec::new(), true, at),
                    });
                }
                name if defined.iter().any(|d| d == name) => {
                    let arg = |key: &str| {
                        let at = t.iter().position(|w| w == key)?;
                        Some(t.get(at + 1)?.trim_matches('"').to_string())
                    };
                    if arg("TARGET").is_some() {
                        continue;
                    }
                    let path = arg("PATH");
                    let var = path
                        .as_deref()
                        .and_then(|p| p.strip_prefix("${")?.strip_suffix('}'));
                    let kind = |key| match (key, name) {
                        ("NODELABEL", _) => Some(Kind::Label),
                        ("COMPATIBLE", _) => Some(Kind::Compat),
                        ("PATH", _) => Some(Kind::Path),
                        ("PROPERTY", "dt_alias") => Some(Kind::Alias),
                        ("PROPERTY", "dt_chosen" | "dt_has_chosen") => Some(Kind::Chosen),
                        _ => None,
                    };
                    let names = ["NODELABEL", "COMPATIBLE", "PATH", "PROPERTY"]
                        .into_iter()
                        .find_map(|k| Some((kind(k)?, arg(k).filter(|v| !v.contains("${"))?)));
                    let mut guards: Vec<Guard> = returned.clone();
                    guards.extend(frames.iter().flat_map(|f| f.guards.iter().cloned()));
                    out.push(Call {
                        file: file.clone(),
                        line: c.line,
                        func: name.into(),
                        out: t.first().cloned().unwrap_or_default(),
                        names,
                        path_var: var.map(str::to_string),
                        guards,
                    });
                }
                _ => {}
            }
        }
    }
    out
}

/// The `MEMORY` regions of a linker script.
fn regions(text: &str) -> Vec<Region> {
    let re = regex::Regex::new(r"(\w+)\s*\(\s*([!\w]*)\s*\)\s*:\s*ORIGIN\s*=").expect("regex");
    let (mut inside, mut out) = (false, Vec::new());
    for (i, l) in text.lines().enumerate() {
        match l.trim() {
            "MEMORY" => inside = true,
            t if t.starts_with('}') => inside = false,
            _ if inside => {
                let found: Vec<_> = re.captures_iter(l).collect();
                for (k, cap) in found.iter().enumerate() {
                    let whole = cap.get(0).expect("match");
                    let end = found
                        .get(k + 1)
                        .map_or(l.len(), |n| n.get(0).expect("match").start());
                    let rest = &l[whole.end()..end];
                    let (origin, length) = rest.split_once("LENGTH").unwrap_or((rest, ""));
                    let origin = origin.trim().trim_end_matches(',');
                    let length = length.trim_start().trim_start_matches('=');
                    out.push(Region {
                        line: i + 1,
                        name: cap[1].into(),
                        attrs: cap[2].into(),
                        origin: expr(origin),
                        length: expr(length),
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// The value of a linker script expression of numbers (`0x`, decimal, `K` and `M` suffixes),
/// `+ - * /` and parentheses.
fn expr(s: &str) -> Option<u64> {
    /// Level 0 adds and subtracts, 1 multiplies and divides, 2 is a number or a parenthesis.
    fn level(t: &[&str], i: &mut usize, l: usize) -> Option<u64> {
        if l == 2 {
            *i += 1;
            return match *t.get(*i - 1)? {
                "(" => {
                    let v = level(t, i, 0)?;
                    *i += 1;
                    (t.get(*i - 1) == Some(&")")).then_some(v)
                }
                n => number(n),
            };
        }
        let mut v = level(t, i, l + 1)?;
        while let Some(&op) = t
            .get(*i)
            .filter(|o| [["+", "-"], ["*", "/"]][l].contains(o))
        {
            *i += 1;
            let r = level(t, i, l + 1)?;
            v = match op {
                "+" => v.checked_add(r),
                "-" => v.checked_sub(r),
                "*" => v.checked_mul(r),
                _ => v.checked_div(r),
            }?;
        }
        Some(v)
    }
    let words = regex::Regex::new(r"\w+|\S").expect("regex");
    let t: Vec<&str> = words.find_iter(s).map(|m| m.as_str()).collect();
    let mut i = 0;
    let v = level(&t, &mut i, 0)?;
    (i == t.len()).then_some(v)
}

/// `0x8000`, `32768`, `32K` or `1M`.
fn number(s: &str) -> Option<u64> {
    let (s, scale) = match s.strip_suffix(['K', 'k']) {
        Some(s) => (s, 1024),
        None => match s.strip_suffix(['M', 'm']) {
            Some(s) => (s, 1024 * 1024),
            None => (s, 1),
        },
    };
    let v = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16).ok()?,
        None => s.parse().ok()?,
    };
    v.checked_mul(scale)
}

/// `32 KiB`, `256 MiB`, else hexadecimal.
pub(crate) fn size(n: u64) -> String {
    match n {
        n if n % (1 << 20) == 0 && n > 0 => format!("{} MiB", n >> 20),
        n if n % 1024 == 0 && n > 0 => format!("{} KiB", n >> 10),
        // Not a round size, such as 32 MiB less a trailer: near enough to read.
        n if n >= 1 << 20 => format!("~{} MiB", (n + (1 << 19)) >> 20),
        n if n >= 1024 => format!("~{} KiB", (n + 512) >> 10),
        n => format!("{n} B"),
    }
}

/// Node path to the address and size of its first `reg` entry in `devicetree_generated.h`.
fn regs(header: &str, ords: &HashMap<String, u32>) -> HashMap<String, (u64, u64)> {
    let ids: HashMap<String, &str> = ords.keys().map(|p| (path_ident(p), p.as_str())).collect();
    let mut out: HashMap<String, (u64, u64)> = HashMap::new();
    for l in header.lines() {
        let mut w = l
            .strip_prefix("#define ")
            .unwrap_or_default()
            .split_whitespace();
        let (Some(name), Some(v)) = (w.next(), w.next()) else {
            continue;
        };
        let (id, size) = match name.strip_suffix("_REG_IDX_0_VAL_ADDRESS") {
            Some(id) => (id, false),
            None => match name.strip_suffix("_REG_IDX_0_VAL_SIZE") {
                Some(id) => (id, true),
                None => continue,
            },
        };
        let (Some(path), Some(v)) = (ids.get(id), number(v.trim_end_matches(['U', 'L']))) else {
            continue;
        };
        let e = out.entry(path.to_string()).or_default();
        match size {
            true => e.1 = v,
            false => e.0 = v,
        }
    }
    out
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Scenarios {
    common: Scenario,
    tests: IndexMap<String, Scenario>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Scenario {
    filter: String,
}

/// The `filter:` expressions of the test scenarios in `app` (`sample.yaml`, `testcase.yaml`,
/// `tests.yaml`) that call a `dt_*` function.
fn filters(app: &Path) -> Vec<Filter> {
    let call = regex::Regex::new(r"(dt_\w+)\s*\(([^)]*)\)").expect("regex");
    let quoted = regex::Regex::new(r#""([^"]*)"|'([^']*)'"#).expect("regex");
    let mut out = Vec::new();
    for name in ["sample.yaml", "testcase.yaml", "tests.yaml"] {
        let file = app.join(name);
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        let Ok(s) = serde_saphyr::from_str::<Scenarios>(&text) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        let common = ("common".to_string(), &s.common);
        for (scenario, sc) in
            std::iter::once(common).chain(s.tests.iter().map(|(n, s)| (n.clone(), s)))
        {
            let mut args = Vec::new();
            for cap in call.captures_iter(&sc.filter) {
                let all = (quoted.captures_iter(&cap[2]))
                    .filter_map(|q| Some(q.get(1).or(q.get(2))?.as_str().to_string()));
                // The second argument of a `_prop` function is a property name.
                let n = if cap[1].contains("_prop") {
                    1
                } else {
                    usize::MAX
                };
                args.extend(all.take(n));
            }
            if args.is_empty() {
                continue;
            }
            // The scenario's key, then its first `filter:` line.
            let key = format!("{scenario}:");
            let at = lines.iter().position(|l| l.trim() == key).unwrap_or(0);
            let line = (at..lines.len()).find(|&i| lines[i].trim_start().starts_with("filter:"));
            out.push(Filter {
                file: file.clone(),
                line: line.unwrap_or(at) + 1,
                scenario,
                expr: crate::source::squash(&sc.filter),
                args,
            });
        }
    }
    out
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct RunnersYaml {
    flash_runner: String,
    args: IndexMap<String, Option<Vec<String>>>,
}

fn runner(file: &Path) -> Option<Runner> {
    let text = fs::read_to_string(file).ok()?;
    let y: RunnersYaml = serde_saphyr::from_str(&text).ok()?;
    let dt = |a: &String| {
        let v = a.strip_prefix("--dt-flash=").unwrap_or_default();
        ["y", "yes", "true"].contains(&v.to_ascii_lowercase().as_str())
    };
    let dt_flash: Vec<String> = (y.args.iter())
        .filter(|(_, a)| a.iter().flatten().any(dt))
        .map(|(r, _)| r.clone())
        .collect();
    let line = text.lines().position(|l| l.contains("--dt-flash="))?;
    Some(Runner {
        file: file.to_path_buf(),
        line: line + 1,
        dt_flash,
        default: y.flash_runner,
    })
}

/// The other images of the sysbuild build `build` is an image of.
fn images(build: &Path) -> Vec<(String, PathBuf, Doc)> {
    let Some((_, all)) = build.parent().and_then(crate::build::domains) else {
        return Vec::new();
    };
    let me = dunce::canonicalize(build).ok();
    if !all.iter().any(|(_, d)| dunce::canonicalize(d).ok() == me) {
        return Vec::new();
    }
    (all.into_iter())
        .filter(|(_, d)| dunce::canonicalize(d).ok() != me)
        .filter_map(|(name, dir)| {
            let dts = dir.join("zephyr/zephyr.dts");
            let doc = crate::source::parse(&fs::read_to_string(&dts).ok()?);
            Some((name, dts, doc))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(name: &str) -> Option<Value> {
        let set = |line, value: &str| Value::Set {
            line,
            value: value.into(),
        };
        Some(match name {
            "XIP" => set(85, "y"),
            "SIZE" => set(90, "0"),
            "OFF" => Value::NotSet { line: 99 },
            _ => Value::Absent,
        })
    }

    /// A sysbuild image of an MCUboot build, made up: the code partition makes the `FLASH` region
    /// (the length short of its trailer), `jlink` flashes there, a test filters on it, and the
    /// bootloader image has it disabled.
    #[test]
    fn tooling_of_a_sysbuild_image() {
        let t =
            std::env::temp_dir().join(format!("{}-sysbuild-{}", crate::NAME, std::process::id()));
        let (build, boot, app) = (t.join("app"), t.join("boot"), t.join("src"));
        for d in [build.join("zephyr"), boot.join("zephyr"), app.clone()] {
            fs::create_dir_all(d).unwrap();
        }
        let files = [
            (
                t.join("domains.yaml"),
                format!(
                    "default: app\ndomains:\n  - name: app\n    build_dir: {}\n  - name: boot\n    build_dir: {}\n",
                    build.display(),
                    boot.display()
                ),
            ),
            (
                boot.join("zephyr/zephyr.dts"),
                "/ {\n soc {\n  flash@8000000 {\n   partitions {\n    partition@c000 { status = \"disabled\"; };\n   };\n  };\n };\n};\n".into(),
            ),
            (
                build.join("zephyr/linker.cmd"),
                "MEMORY\n    {\n    FLASH (rx) : ORIGIN = ((134266880)), LENGTH = ((102400) - 0x950)\n    }\n".into(),
            ),
            (
                build.join("zephyr/runners.yaml"),
                "flash-runner: stm32cubeprogrammer\nargs:\n  stm32cubeprogrammer:\n    - --port=swd\n  jlink:\n    - --dt-flash=y\n".into(),
            ),
            (
                app.join("tests.yaml"),
                "tests:\n  sample.a:\n    tags: x\n    filter: dt_nodelabel_enabled(\"slot0_partition\")\n  sample.b:\n    filter: CONFIG_X\n".into(),
            ),
        ];
        for (f, text) in &files {
            fs::write(f, text).unwrap();
        }
        let header = "/*\n * Node dependency ordering (ordinal and path):\n *   0   /\n *   1   /soc/flash@8000000\n \
                      *   2   /soc/flash@8000000/partitions/partition@c000\n *\n */\n\
                      #define DT_N_S_soc_S_flash_8000000_REG_IDX_0_VAL_ADDRESS 134217728\n\
                      #define DT_N_S_soc_S_flash_8000000_REG_IDX_0_VAL_SIZE 262144\n\
                      #define DT_N_S_soc_S_flash_8000000_S_partitions_S_partition_c000_REG_IDX_0_VAL_ADDRESS 134266880 /* 0x800c000 */\n\
                      #define DT_N_S_soc_S_flash_8000000_S_partitions_S_partition_c000_REG_IDX_0_VAL_SIZE 102400\n";
        let tools = Tooling::new(&build, Some(&app), header, &crate::usage::ords(header));
        fs::remove_dir_all(&t).unwrap();

        let doc = crate::source::parse(
            "/ {\n chosen { zephyr,flash = &flash0; zephyr,code-partition = &slot0_partition; };\n soc {\n  \
             flash0: flash@8000000 {\n   reg = <0x8000000 0x40000>;\n   partitions {\n    \
             slot0_partition: partition@c000 { reg = <0xc000 0x19000>; };\n   };\n  };\n };\n};\n",
        );
        let config = |n: &str| match n {
            "FLASH_USES_MAPPED_PARTITION" => Some(Value::Set {
                line: 1,
                value: "y".into(),
            }),
            _ => Some(Value::Absent),
        };
        let uses = |label| {
            let u = tools.uses(&doc, doc.find_label(label).unwrap(), &config);
            u.into_iter()
                .map(|u| (u.file.file_name().unwrap().to_owned(), u.line, u.how))
                .collect::<Vec<_>>()
        };
        let name = |s: &str| std::ffi::OsString::from(s);
        assert_eq!(
            uses("slot0_partition"),
            [
                (
                    name("linker.cmd"),
                    Some(3),
                    How::Linker("FLASH (rx) : ORIGIN = 0x800c000, LENGTH = 0x186b0".into())
                ),
                (
                    name("runners.yaml"),
                    Some(6),
                    How::Runner {
                        runners: vec!["jlink".into()],
                        default: false,
                        address: 0x800c000
                    }
                ),
                (
                    name("tests.yaml"),
                    Some(4),
                    How::Filter {
                        scenario: "sample.a".into(),
                        expr: "dt_nodelabel_enabled(\"slot0_partition\")".into()
                    }
                ),
                (
                    name("zephyr.dts"),
                    Some(5),
                    How::Image {
                        name: "boot".into(),
                        okay: false,
                        chosen: Vec::new()
                    }
                ),
            ]
        );
        // The FLASH region starts at the partition, not at the flash; the runner takes the partition.
        let flash0 = uses("flash0");
        assert!(
            flash0
                .iter()
                .all(|u| matches!(u.2, How::Image { okay: true, .. })),
            "{flash0:#?}"
        );
    }

    #[test]
    fn conditions() {
        let e = |s: &str| eval(&tokens(s), &config);
        assert_eq!(e("CONFIG_XIP"), Some(true));
        assert_eq!(e("NOT CONFIG_XIP"), Some(false));
        assert_eq!(e("CONFIG_SIZE"), Some(false));
        assert_eq!(e("CONFIG_OFF OR CONFIG_XIP"), Some(true));
        assert_eq!(
            e("CONFIG_XIP AND (CONFIG_OFF OR NOT CONFIG_NONE)"),
            Some(true)
        );
        assert_eq!(e("DEFINED CONFIG_OFF"), Some(false));
        assert_eq!(e("DEFINED chosen_itcm"), None);
        assert_eq!(e("${status_result}"), None);
        // A comparison is not decided, but AND with a false side is.
        assert_eq!(e("CONFIG_SIZE GREATER 0"), None);
        assert_eq!(e("CONFIG_OFF AND CONFIG_SIZE GREATER 0"), Some(false));
        assert_eq!(e("CONFIG_XIP AND EXISTS ${f}"), None);
        assert_eq!(eval(&tokens("CONFIG_XIP"), &|_| None), None);
    }

    #[test]
    fn linker_expressions() {
        assert_eq!(expr("(0x8000000 + 0x0)"), Some(0x800_0000));
        assert_eq!(expr("(256 * 1024 - 0x0 - 0x0)"), Some(256 * 1024));
        assert_eq!(expr("(262144*1K - 0x0 - 0x0)"), Some(256 << 20));
        assert_eq!(expr("((102400) - 0x950)"), Some(102400 - 0x950));
        assert_eq!(expr("32K"), Some(32 * 1024));
        assert_eq!(expr("(_region_min_align)"), None);
        assert_eq!(size(32768), "32 KiB");
        assert_eq!(size(256 << 20), "256 MiB");
        assert_eq!(size(102400 - 0x950), "~98 KiB");
        assert_eq!(size(0x1ffffe0), "~32 MiB");
        assert_eq!(size(100), "100 B");
        let text = "MEMORY\n    {\n    RAM (wx) : ORIGIN = (536870912), LENGTH = (32768)\n    \
                    SRAM1 ( rw ) : ORIGIN = (536870912), LENGTH = (32768) SRAM2 ( rw ) : ORIGIN = (536903680), LENGTH = (8192)\n    }\n";
        let r = regions(text);
        let texts: Vec<_> = r.iter().map(|r| (r.line, r.text().unwrap())).collect();
        assert_eq!(
            texts,
            [
                (3, "RAM (wx) : ORIGIN = 0x20000000, LENGTH = 32 KiB".into()),
                (
                    4,
                    "SRAM1 (rw) : ORIGIN = 0x20000000, LENGTH = 32 KiB".into()
                ),
                (4, "SRAM2 (rw) : ORIGIN = 0x20008000, LENGTH = 8 KiB".into()),
            ]
        );
    }

    #[test]
    fn cmake_files_with_spaces() {
        let dir =
            std::env::temp_dir().join(format!("{}-ninja-{}", crate::NAME, std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("build.ninja"),
            "build build.ninja: RERUN_CMAKE C$:/My$ Projects/zp/CMakeLists.txt | \
             My$ Projects/zp/a.cmake p$$q/b.cmake /x/y.txt || cmake.verify_globs\n",
        )
        .unwrap();
        let files = cmake_files(&dir);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            files,
            [dir.join("My Projects/zp/a.cmake"), dir.join("p$q/b.cmake")]
        );
    }

    /// A CMake file read through its `if()` blocks: the call in `else()` of a held `if()` does not
    /// run, a call after a `return()` under a false `if()` does, a function body is undecided.
    #[test]
    fn cmake_calls_and_their_conditions() {
        let dir =
            std::env::temp_dir().join(format!("{}-tooling-{}", crate::NAME, std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("CMakeLists.txt");
        fs::write(
            &file,
            "function(dt_chosen var)\nendfunction()\nfunction(dt_reg_addr var)\nendfunction()\n\
             if(CONFIG_OFF) # not taken\n  return()\nendif()\n\
             if(NOT CONFIG_XIP)\n  dt_chosen(a PROPERTY \"zephyr,sram\")\nelse()\n  \
             dt_chosen(b PROPERTY \"zephyr,sram\")\n  dt_reg_addr(RAM_ADDR PATH \"${b}\")\n  \
             dt_reg_addr(\n    RAM_SIZE\n    PATH ${b}\n  )\nendif()\n\
             function(f)\n  dt_reg_addr(x PATH \"/soc/flash@0\")\nendfunction()\n\
             #[=[ An example, not a call:\n  dt_chosen(d PROPERTY \"zephyr,sram\")\n]=]\n",
        )
        .unwrap();
        let calls = cmake_calls(std::slice::from_ref(&file));
        fs::remove_dir_all(&dir).unwrap();
        let runs: Vec<(usize, Run)> = calls
            .iter()
            .map(|c| (c.line, run(&c.guards, &config)))
            .collect();
        assert_eq!(
            runs,
            [
                (9, Run::No("if(NOT CONFIG_XIP), XIP=y · .config:85".into())),
                (11, Run::Yes),
                (12, Run::Yes),
                (13, Run::Yes),
                (19, Run::Maybe("inside f()".into())),
            ]
        );
        assert_eq!(calls[2].path_var.as_deref(), Some("b"));
        assert_eq!(calls[3].out, "RAM_SIZE");
        assert_eq!(calls[4].names, Some((Kind::Path, "/soc/flash@0".into())));

        let doc = crate::source::parse(
            "/ {\n chosen { zephyr,sram = &sram0; };\n sram0: memory@20000000 { reg = <0x20000000 0x8000>; };\n};\n",
        );
        let tools = Tooling {
            calls,
            ..Tooling::default()
        };
        let uses = tools.uses(&doc, doc.find_label("sram0").unwrap(), &config);
        let found: Vec<_> = uses.iter().map(|u| (u.line, &u.how)).collect();
        let cmake = |call: &str, outputs: &[&str], run| How::Cmake {
            call: call.into(),
            outputs: outputs.iter().map(|s| s.to_string()).collect(),
            run,
        };
        assert_eq!(
            found,
            [
                (
                    Some(9),
                    &cmake(
                        "dt_chosen(… \"zephyr,sram\")",
                        &[],
                        Run::No("if(NOT CONFIG_XIP), XIP=y · .config:85".into())
                    )
                ),
                (
                    Some(11),
                    &cmake(
                        "dt_chosen(… \"zephyr,sram\")",
                        &["RAM_ADDR", "RAM_SIZE"],
                        Run::Yes
                    )
                ),
            ]
        );
    }
}
