//! Kconfig link for a node: the generated `DT_HAS_<COMPAT>_ENABLED` symbol, the Kconfig symbols that
//! name it, their values in the build's `.config`, and why a driver is not built.
//!
//! The Kconfig files are read line by line, no Kconfig parser. Handled: `config` and `menuconfig`
//! entries, `\` continuations, `help` text skipped, `if` blocks and the `depends on` of `menu` and
//! `choice` blocks, also around a `source`d file, and a file read once per `source` line with the
//! macro variables set before it. The boolean `$(dt_*)` tests are decided on the devicetree (see
//! [`Index::switches`]). Not handled: `$(dt_compat_enabled,...)` macros as driver symbols (they show
//! as [`Index::uses`] lines) and `visible if`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::ops::Bound;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::api::dt_has_name;
use crate::source::{Doc, Node, Origin};
use crate::usage::{self, How, Use};

/// A Kconfig symbol definition that names one or more `DT_HAS_..._ENABLED` symbols or `$(dt_*)`
/// functions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    /// Without `CONFIG_`, e.g. `UART_STM32`.
    pub name: String,
    pub file: PathBuf,
    /// 1-based line of the `config` keyword.
    pub line: usize,
    /// The prompt, e.g. `STM32 MCU serial driver`.
    pub prompt: Option<String>,
    /// Whether the entry is a `menuconfig`, the switch of the menu after it.
    pub menuconfig: bool,
    /// Whether it builds code: a `CMakeLists.txt` beside its file or a file that reads it, or one
    /// directory up, names `CONFIG_<name>`. Found for the symbols that name a `DT_HAS` symbol.
    pub builds: bool,
    /// The `depends on`, `default`, `def_*`, `select` and `imply` lines, continuations joined,
    /// plus an `if <cond>` line for every `if` block around the entry.
    pub attrs: Vec<Attr>,
}

impl Symbol {
    /// Whether one of its `depends on` or `if` lines names the symbol `name`.
    pub fn waits_for(&self, name: &str) -> bool {
        let names = |c: &str| {
            c.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|w| w == name)
        };
        (self.attrs.iter().filter_map(Attr::condition)).any(names)
    }
}

/// One logical line of a Kconfig entry, or of an `if`, `menu` or `choice` around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    /// 1-based, in `file`.
    pub line: usize,
    /// Whitespace collapsed, e.g. `depends on DT_HAS_ST_STM32_UART_ENABLED`.
    pub text: String,
    /// The file holding the line when it is not [`Symbol::file`]: an `if` around the `source`
    /// line that read the symbol's file.
    pub file: Option<PathBuf>,
}

impl Attr {
    /// The condition of a `depends on` or `if` line.
    fn condition(&self) -> Option<&str> {
        (self.text.strip_prefix("depends on ")).or_else(|| self.text.strip_prefix("if "))
    }

    /// Whether the condition is constant false, as the `if 0` around the stub in
    /// `zephyr/modules/Kconfig` that reads every module's Kconfig for reference only.
    fn dead(&self) -> bool {
        matches!(self.condition(), Some("0" | "n"))
    }
}

/// A symbol's value in the build's `zephyr/.config`, with its 1-based line.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Value {
    /// `CONFIG_X=<value>`; the value as written, e.g. `y` or `"text"`.
    Set { line: usize, value: String },
    /// `# CONFIG_X is not set`.
    NotSet { line: usize },
    /// Not in `.config`: the symbol is n and has no prompt, or its dependencies are unmet.
    Absent,
}

impl Value {
    pub fn is_y(&self) -> bool {
        matches!(self, Value::Set { value, .. } if value == "y")
    }
}

/// What makes a Kconfig condition fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cause {
    /// A symbol that is off, or on where the condition needs it off, with its `.config` value.
    Off(String, Value),
    /// A devicetree test, in words, e.g. `uart136 has endtx-stoptx-supported`.
    Tree(String),
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Cause::Off(n, Value::NotSet { line }) => write!(f, "{n} (not set, .config:{line})"),
            Cause::Off(n, Value::Set { line, value }) if truthy(value) => {
                write!(f, "{n} off (={value}, .config:{line})")
            }
            Cause::Off(n, Value::Set { line, value }) => {
                write!(f, "{n} (={value}, .config:{line})")
            }
            Cause::Off(n, Value::Absent) => write!(f, "{n}"),
            Cause::Tree(w) => write!(f, "{w}"),
        }
    }
}

/// A Kconfig symbol the devicetree turns on or off for a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switch {
    pub name: String,
    pub value: Value,
    /// Why, in words, e.g. `needs UART_ASYNC_API` or `uart136 has endtx-stoptx-supported`.
    pub why: String,
    /// The Kconfig line that does it.
    pub file: PathBuf,
    pub line: usize,
}

/// How a symbol gets a condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    /// Its own `depends on`.
    DependsOn,
    /// An `if` block around it.
    If,
    /// The `depends on` of a `menu` or `choice` around it.
    Menu,
    /// A `menuconfig` symbol whose `if` block or menu it sits in.
    Menuconfig,
    /// A symbol that is off in a condition of the step above.
    Needs,
    /// A kernel Makefile line that enters the directory only with the symbol on, as
    /// `obj-$(CONFIG_X) += dir/`.
    Makefile,
}

/// One link in the chain from a driver symbol to what keeps it off.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Step {
    /// 0 for the driver's own conditions, one more for each symbol on the way down.
    pub depth: usize,
    pub via: Via,
    /// The condition as written, or the symbol's name for [`Via::Menuconfig`] and [`Via::Needs`].
    pub cond: String,
    pub holds: bool,
    /// The symbol's `.config` value, for a condition on one symbol.
    pub value: Option<Value>,
    /// Where the symbol is defined, for a condition on one symbol; else where the condition is.
    pub file: PathBuf,
    pub line: usize,
    /// Why a failing step fails when no deeper step says: `nothing selects it`, `implied by X`,
    /// or a devicetree test in words.
    pub why: Option<String>,
}

/// The Kconfig link for one compatible of a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link<'a> {
    pub compat: String,
    /// `DT_HAS_<COMPAT>_ENABLED`.
    pub dt_has: String,
    /// Whether the build generated the symbol (the compatible has a binding).
    pub generated: bool,
    /// Whether some okay node has the compatible, i.e. the symbol is y.
    pub enabled: bool,
    pub value: Value,
    /// The symbols naming `dt_has`, with their values.
    pub symbols: Vec<(&'a Symbol, Value)>,
}

impl<'a> Link<'a> {
    /// The symbols that depend on `dt_has`: the drivers for the compatible.
    pub fn drivers(&self) -> impl Iterator<Item = &(&'a Symbol, Value)> {
        (self.symbols.iter()).filter(|(s, _)| driver(s, &self.dt_has))
    }
}

/// Why a node gets no driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// The node's status is not okay; `origin` is where it is set; `others` are the okay nodes
    /// (label or path) that share a compatible and keep its `DT_HAS` symbol y.
    Disabled {
        status: String,
        origin: Option<Origin>,
        others: Vec<String>,
    },
    /// No okay node has the compatible, so its `DT_HAS` symbol is n.
    NoOkayNode { compat: String, dt_has: String },
    /// The driver symbol is n, or absent; `unmet` is what it waits for.
    DriverOff {
        name: String,
        value: Value,
        unmet: Vec<Cause>,
    },
}

impl fmt::Display for Why {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Why::Disabled { status, others, .. } if others.is_empty() => write!(
                f,
                "status is \"{status}\", so Zephyr makes no device for this node"
            ),
            Why::Disabled { status, others, .. } => write!(
                f,
                "status is \"{status}\", so Zephyr makes no device for this node; the driver is \
                 still built for {}",
                others.join(", ")
            ),
            Why::NoOkayNode { compat, dt_has } => write!(
                f,
                "no okay node has {compat}, so {dt_has} is n and no driver for it is built"
            ),
            Why::DriverOff {
                name,
                value: Value::NotSet { line },
                ..
            } => write!(f, "{name} is not set (.config:{line})"),
            Why::DriverOff {
                name,
                value: Value::Set { line, value },
                ..
            } => write!(f, "{name}={value} (.config:{line})"),
            Why::DriverOff { name, unmet, .. } if unmet.is_empty() => {
                write!(f, "{name} is not in .config: a dependency is unmet")
            }
            Why::DriverOff { name, unmet, .. } => {
                let unmet: Vec<String> = unmet.iter().map(Cause::to_string).collect();
                write!(f, "{name} is not in .config: it needs {}", unmet.join(", "))
            }
        }
    }
}

/// The Kconfig link and why-not-built reasons for one node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report<'a> {
    pub links: Vec<Link<'a>>,
    pub why: Vec<Why>,
}

/// Kconfig data read once and reused for every node.
#[derive(Debug, Default)]
pub struct Index {
    /// `DT_HAS_..._ENABLED` to the symbols naming it.
    users: HashMap<String, Vec<Symbol>>,
    /// The symbols with a `$(dt_*)` call in a condition, default or select line.
    dt_syms: Vec<Symbol>,
    /// The symbols of a file read once per instance, such as `UART_136_INTERRUPT_DRIVEN`.
    instances: Vec<Symbol>,
    /// Every symbol by name, as its first definition with a prompt has it, else its first.
    defs: HashMap<String, Symbol>,
    /// The `select` and `imply` lines naming each symbol, with the symbol that has the line.
    pulls: HashMap<String, Vec<(String, Attr)>>,
    /// The macro variables, each with the last value set, e.g. `DT_COMPAT_ST_STM32_UART`.
    vars: Vars,
    /// `.config` values by name without `CONFIG_`.
    config: HashMap<String, Value>,
    /// The `DT_HAS` symbols the build generated (`zephyr/Kconfig/Kconfig.dts`).
    generated: HashSet<String>,
    /// [`How::Kconfig`] lines by key: `compat:`, `label:`, `path:`, `chosen:` or `alias:` and an
    /// argument a `dt_*` function got.
    lines: HashMap<String, Vec<Use>>,
    /// A kernel tree's `SRCARCH`, whose Kconfig files were read.
    arch: Option<String>,
}

impl Index {
    /// Scans the Kconfig files the build parsed (`zephyr/kconfig/sources.txt`; without it, those
    /// under `zephyr_base`'s `drivers` and `subsys` and `app`), then reads `build`'s `zephyr/.config`
    /// and `Kconfig/Kconfig.dts`. Files inside `build` only give macro variables and `source` lines.
    pub fn new(build: &Path, zephyr_base: &Path, app: Option<&Path>) -> Result<Index> {
        // `sources.txt` has real paths.
        let zephyr_base = &dunce::canonicalize(zephyr_base).unwrap_or(zephyr_base.to_path_buf());
        let build = &dunce::canonicalize(build).unwrap_or(build.to_path_buf());
        let app = app.map(|a| dunce::canonicalize(a).unwrap_or(a.to_path_buf()));
        let files: Vec<PathBuf> = match fs::read_to_string(build.join("zephyr/kconfig/sources.txt"))
        {
            Ok(list) => list.lines().map(PathBuf::from).collect(),
            Err(_) => ["drivers", "subsys"]
                .map(|d| zephyr_base.join(d))
                .iter()
                .map(PathBuf::as_path)
                .chain(app.as_deref())
                .flat_map(|dir| {
                    walkdir::WalkDir::new(dir)
                        .into_iter()
                        .filter_entry(|e| e.path() != build)
                        .flatten()
                        .filter(|e| e.file_name().to_string_lossy().starts_with("Kconfig"))
                        .map(|e| e.into_path())
                })
                .collect(),
        };
        let path = build.join("zephyr/.config");
        let text = fs::read_to_string(&path)
            .with_context(|| format!("reading {}", crate::slashed(&path)))?;

        let mut vars =
            HashMap::from([("ZEPHYR_BASE".to_string(), zephyr_base.display().to_string())]);
        // The module directories CMake passes to Kconfig in the environment.
        let env = fs::read_to_string(build.join("Kconfig/kconfig_module_dirs.env"));
        vars.extend(env.unwrap_or_default().lines().filter_map(var));
        let texts: HashMap<&Path, String> = (files.iter())
            .filter_map(|f| {
                Some((
                    f.as_path(),
                    String::from_utf8_lossy(&fs::read(f).ok()?).into(),
                ))
            })
            .collect();
        let (mut index, readers) =
            Index::read(&files, texts, zephyr_base, Some(build), &text, vars);
        // Which of them build code: the CMake file beside a symbol's file or a file reading it, or
        // one directory up, names it or a symbol inside it, as I2C_STM32_V2 in I2C_STM32. Each
        // file read once.
        let mut cmake: HashMap<PathBuf, String> = HashMap::new();
        let mut named = |s: &Symbol| {
            let word = format!("CONFIG_{}", s.name);
            let readers = readers.get(s.file.as_path()).into_iter().flatten().copied();
            let files = std::iter::once(s.file.as_path()).chain(readers);
            files.flat_map(|f| f.ancestors().skip(1).take(2)).any(|d| {
                let text = cmake.entry(d.join("CMakeLists.txt"));
                let text = text.or_insert_with_key(|f| fs::read_to_string(f).unwrap_or_default());
                (text.match_indices(&word)).any(|(i, _)| {
                    let next = text[i + word.len()..].chars().next();
                    !next.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                })
            })
        };
        let mut builds: HashSet<String> = HashSet::new();
        let mut users: HashSet<String> = HashSet::new();
        for s in index.users.values().flatten() {
            users.insert(s.name.clone());
            if !builds.contains(&s.name) && named(s) {
                builds.insert(s.name.clone());
            }
        }
        for sub in index.defs.values() {
            let outer: Vec<String> = (sub.attrs.iter().filter_map(Attr::condition))
                .flat_map(symbols)
                .filter(|n| users.contains(n) && !builds.contains(n))
                .collect();
            if !outer.is_empty() && named(sub) {
                builds.extend(outer);
            }
        }
        for s in index.users.values_mut().flatten() {
            s.builds = builds.contains(&s.name);
        }

        let path = build.join("Kconfig/Kconfig.dts");
        let text = fs::read_to_string(&path)
            .with_context(|| format!("reading {}", crate::slashed(&path)))?;
        index.generated = text
            .lines()
            .filter_map(|l| l.strip_prefix("config "))
            .map(|s| s.trim().to_string())
            .collect();
        Ok(index)
    }

    /// The Kconfig files of the kernel source tree `source` that its root `Kconfig` reads for
    /// architecture `srcarch`, with the values of `config`, the text of a kernel `.config`. A
    /// macro call such as `$(cc-option,...)` counts as true, as `.config` holds what it gave.
    /// `None` without a root `Kconfig`.
    pub fn kernel(source: &Path, srcarch: &str, config: &str) -> Option<Index> {
        let vars = Vars::from([("SRCARCH".to_string(), srcarch.to_string())]);
        let root = Some(source.join("Kconfig")).filter(|r| r.is_file())?;
        let (mut files, mut texts) = (vec![root], Vec::new());
        let mut seen: HashSet<PathBuf> = files.iter().cloned().collect();
        while let Some(f) = files.get(texts.len()).cloned() {
            let text = String::from_utf8_lossy(&fs::read(&f).unwrap_or_default()).into_owned();
            for l in text.lines() {
                let Some((word, spec)) = l.trim().split_once(char::is_whitespace) else {
                    continue;
                };
                let (Some(dir), Some(spec)) = (
                    match word {
                        "source" | "osource" => Some(source),
                        "rsource" | "orsource" => f.parent(),
                        _ => None,
                    },
                    spec.trim()
                        .strip_prefix('"')
                        .and_then(|s| s.split('"').next()),
                ) else {
                    continue;
                };
                let next = crate::explain::normalize(&dir.join(expand(spec, &vars)));
                if next.is_file() && seen.insert(next.clone()) {
                    files.push(next);
                }
            }
            texts.push(text);
        }
        let texts = files.iter().map(PathBuf::as_path).zip(texts).collect();
        let mut index = Index::read(&files, texts, source, None, config, vars).0;
        index.arch = Some(srcarch.to_string());
        Some(index)
    }

    /// The Kconfig data of `files` as they read each other, from their `texts`: a `source` line
    /// names a file under `base` (`rsource` one beside it), and files inside `build` only give
    /// macro variables and `source` lines. `config` is the text of a `.config`. Also the files
    /// that read each file.
    fn read<'f>(
        files: &'f [PathBuf],
        texts: HashMap<&'f Path, String>,
        base: &Path,
        build: Option<&Path>,
        config_text: &str,
        mut vars: Vars,
    ) -> (Index, HashMap<&'f Path, Vec<&'f Path>>) {
        let mut index = Index {
            config: config(config_text),
            ..Index::default()
        };
        for f in files {
            vars.extend(
                texts
                    .get(f.as_path())
                    .into_iter()
                    .flat_map(|t| t.lines())
                    .filter_map(var),
            );
        }
        let known: BTreeSet<&Path> = texts.keys().copied().collect();
        // The files a `source` line of `file` reads, with the variables `set` before it.
        let targets = |file: &Path, spec: &str, relative: bool, set: &Vars| {
            let spec = expand(&expand(spec, set), &vars);
            let at = match relative {
                true => file.parent().unwrap_or(Path::new("")).join(&spec),
                false => base.join(&spec),
            };
            matching(&at, &known)
        };
        // The files that read each file, so that a file is read after them whatever the order of
        // `sources.txt`, which is sorted.
        let mut readers: HashMap<&Path, Vec<&Path>> = HashMap::new();
        // Each file as written, scanned once; a reader's variables seldom change the text.
        let mut scanned = HashMap::new();
        for (f, raw) in files
            .iter()
            .filter_map(|f| Some((f, texts.get(f.as_path())?)))
        {
            let found = scan(raw, f);
            for (spec, relative, _, local) in &found.1 {
                for t in targets(f, spec, *relative, local) {
                    readers.entry(t).or_default().push(f);
                }
            }
            scanned.insert(f.as_path(), found);
        }
        let (mut order, mut done) = (Vec::new(), HashSet::new());
        for f in files {
            after_readers(f, &readers, &mut done, &mut order);
        }
        let mut calls = Vec::new();
        // For each `source`d file, the `if`, `menu` and `choice` conditions around each `source`
        // line that reads it and the variables set before.
        let mut around: HashMap<PathBuf, Vec<(Vec<Attr>, Vars)>> = HashMap::new();
        for file in order {
            let Some(raw) = texts.get(file) else {
                continue;
            };
            // A file read with other variables is another text, such as one per UART instance in
            // `Kconfig.nrfx_uart_instance`; the same text counts once, read where the conditions
            // around it hold if it is.
            let mut seen = HashSet::new();
            let mut reads = (around.get(file).cloned()).unwrap_or_else(|| vec![Default::default()]);
            let value = |n: &str| config_value(&index.config, n);
            reads.sort_by_key(|(outer, _)| {
                !(outer.iter().filter_map(Attr::condition)).all(|c| holds(c, &value))
            });
            for (outer, set) in reads {
                let text = expand(raw, &set);
                if !seen.insert(text.clone()) {
                    continue;
                }
                let as_written = (text == *raw).then(|| scanned.remove(file)).flatten();
                let (syms, sourced) = as_written.unwrap_or_else(|| scan(&text, file));
                for (spec, relative, conds, local) in sourced {
                    if conds.iter().any(Attr::dead) {
                        continue;
                    }
                    let mut conds: Vec<Attr> = (conds.into_iter())
                        .map(|a| Attr {
                            file: a.file.or_else(|| Some(file.to_path_buf())),
                            ..a
                        })
                        .collect();
                    conds.splice(0..0, outer.iter().cloned());
                    let mut set = set.clone();
                    set.extend(local);
                    for f in targets(file, &spec, relative, &set) {
                        let reads = around.entry(f.to_path_buf()).or_default();
                        reads.push((conds.clone(), set.clone()));
                    }
                }
                // Files inside `build` only give variables and `source` lines.
                if build.is_some_and(|b| file.starts_with(b)) {
                    continue;
                }
                let live = counts(&text, &index.config);
                for (i, l) in text.lines().enumerate() {
                    let t = l.trim();
                    if t.starts_with('#') {
                        continue;
                    }
                    let at = |how| Use {
                        file: file.to_path_buf(),
                        line: Some(i + 1),
                        how,
                    };
                    if t.contains("$(dt_") {
                        calls.push((at(How::Kconfig(t.to_string())), live[i]));
                    }
                }
                for mut sym in syms {
                    sym.attrs.splice(0..0, outer.iter().cloned());
                    for a in &sym.attrs {
                        let pulled = (a.text.strip_prefix("select "))
                            .or_else(|| a.text.strip_prefix("imply "))
                            .and_then(|t| t.split_whitespace().next());
                        if let Some(p) = pulled {
                            let by = (sym.name.clone(), a.clone());
                            index.pulls.entry(p.to_string()).or_default().push(by);
                        }
                    }
                    // The definition in effect: the blocks around it hold, then it has a prompt.
                    let value = |n: &str| config_value(&index.config, n);
                    let rank = |s: &Symbol| {
                        let around = s
                            .attrs
                            .iter()
                            .filter(|a| a.file.is_some() || a.line < s.line);
                        let live = around.filter_map(Attr::condition).all(|c| holds(c, &value));
                        (live, s.prompt.is_some())
                    };
                    if index
                        .defs
                        .get(&sym.name)
                        .is_none_or(|d| rank(d) < rank(&sym))
                    {
                        index.defs.insert(sym.name.clone(), sym.clone());
                    }
                    let mut names: Vec<&str> =
                        sym.attrs.iter().flat_map(|a| dt_has(&a.text)).collect();
                    names.sort_unstable();
                    names.dedup();
                    for n in names {
                        let users = index.users.entry(n.to_string()).or_default();
                        users.push(sym.clone());
                    }
                    if sym.attrs.iter().any(|a| a.text.contains("$(dt_")) {
                        index.dt_syms.push(sym.clone());
                    }
                    if text != *raw {
                        index.instances.push(sym);
                    }
                }
            }
        }
        // A compatible names this hardware wherever it is read; a label, path, chosen name or alias
        // is shared across SoCs, so only lines that count for this build keep it.
        for (u, live) in calls {
            let How::Kconfig(t) = &u.how else { continue };
            for key in dt_keys(t, &vars) {
                if live || key.starts_with("compat:") {
                    index.lines.entry(key).or_default().push(u.clone());
                }
            }
        }
        index.vars = vars;
        (index, readers)
    }

    /// The Kconfig lines passing `node`'s compatible, label, path, chosen name or alias to a `dt_*`
    /// function, each line once; the last four only from lines that count for the build (see
    /// [`counts`]). The lines naming its `DT_HAS` symbols are in [`Index::report`]. `doc` is the
    /// merged `zephyr.dts`.
    pub fn uses(&self, doc: &Doc, node: &Node) -> Vec<Use> {
        let mut out: Vec<Use> = Vec::new();
        for u in keys(doc, node)
            .iter()
            .filter_map(|k| self.lines.get(k))
            .flatten()
        {
            if !out.iter().any(|o| o.file == u.file && o.line == u.line) {
                out.push(u.clone());
            }
        }
        out
    }

    /// The definition of symbol `name` in effect.
    pub fn symbol(&self, name: &str) -> Option<&Symbol> {
        self.defs.get(name)
    }

    /// The steps for symbol `name`, off in a condition that `via` gives at `at`: its own, then
    /// what keeps it off a level deeper, as [`Index::chain`] has them.
    pub fn off_steps(&self, doc: &Doc, via: Via, name: &str, at: (PathBuf, usize)) -> Vec<Step> {
        let mut out = Vec::new();
        self.off(doc, via, name, 0, at, &mut out);
        out
    }

    /// Whether symbol `by` has a `select` line for symbol `name`.
    pub fn selects(&self, by: &str, name: &str) -> bool {
        let mut lines = self.pulls.get(name).into_iter().flatten();
        lines.any(|(b, a)| b == by && a.text.starts_with("select "))
    }

    /// The `.config` value of `name` (without `CONFIG_`).
    pub fn value(&self, name: &str) -> Value {
        self.config.get(name).cloned().unwrap_or(Value::Absent)
    }

    /// The Kconfig link of every compatible of `node` and, when no driver gets built for it, why.
    /// `doc` is the merged `zephyr.dts`.
    pub fn report<'a>(&'a self, doc: &Doc, node: &Node) -> Report<'a> {
        let node = doc.resolve(node);
        let mut links = Vec::new();
        let mut why = Vec::new();
        let mut others = Vec::new();
        for compat in node.compatibles() {
            let dt_has = dt_has_name(compat);
            let okay: Vec<&Node> = doc
                .walk()
                .filter(|n| n.okay() && n.compatibles().any(|c| c == compat))
                .collect();
            others.extend(
                okay.iter()
                    .filter(|n| n.path != node.path)
                    .map(|n| n.labels.first().unwrap_or(&n.path).clone()),
            );
            // Only what this build can reach: a symbol in `.config`, or a driver absent from
            // it for a reason the build can change, not one for another SoC or architecture.
            let symbols = (self.users.get(&dt_has).into_iter().flatten())
                .map(|s| (s, self.value(&s.name)))
                .filter(|(s, v)| match v {
                    Value::Absent => driver(s, &dt_has) && self.unmet(doc, s, &dt_has).is_some(),
                    _ => true,
                })
                .collect();
            links.push(Link {
                compat: compat.to_string(),
                generated: self.generated.contains(&dt_has),
                enabled: !okay.is_empty(),
                value: self.value(&dt_has),
                dt_has,
                symbols,
            });
        }

        if !node.okay() {
            others.sort();
            others.dedup();
            why.push(Why::Disabled {
                status: node
                    .prop("status")
                    .and_then(|p| p.strs().next())
                    .unwrap_or("")
                    .to_string(),
                origin: node.prop("status").and_then(|p| p.origin.clone()),
                others,
            });
            // Only a compatible with a driver symbol has a driver that is not built.
            let drives = |l: &&Link| l.symbols.iter().any(|(s, _)| driver(s, &l.dt_has));
            for l in links
                .iter()
                .filter(|l| !l.enabled && l.generated)
                .filter(drives)
            {
                why.push(Why::NoOkayNode {
                    compat: l.compat.clone(),
                    dt_has: l.dt_has.clone(),
                });
            }
        }
        // The drivers of the compatibles an okay node keeps on, this one or another.
        let drivers = || {
            (links.iter().filter(|l| l.enabled)).flat_map(|l| {
                (l.symbols.iter())
                    .filter(|(s, _)| driver(s, &l.dt_has))
                    .map(|(s, v)| (*s, v, &l.dt_has))
            })
        };
        if !drivers().any(|(_, v, _)| v.is_y()) {
            for (s, v, dt_has) in drivers() {
                let unmet = match v {
                    Value::Absent => self.unmet(doc, s, dt_has).unwrap_or_default(),
                    _ => Vec::new(),
                };
                // One inside another driver that is off, as I2C_STM32_V2 in I2C_STM32, goes
                // with it.
                let listed = |n: &str| drivers().any(|(d, _, _)| d.name == n);
                if (unmet.iter()).any(|u| matches!(u, Cause::Off(n, _) if listed(n))) {
                    continue;
                }
                let off = Why::DriverOff {
                    name: s.name.clone(),
                    value: v.clone(),
                    unmet,
                };
                if !why.contains(&off) {
                    why.push(off);
                }
            }
        }
        Report { links, why }
    }

    /// The conditions of `s` that fail with `dt_has` taken as y, each as what makes it fail: the
    /// symbols of its smallest fixes, on or off, else the tests whose other result would make it
    /// hold; `None` when one fails on symbols this build does not have at all (another SoC, board
    /// or architecture), or on a test the devicetree does not decide. A symbol not in `.config`
    /// counts when each of its own failing conditions names a symbol that is off, as a menu inside
    /// a menu that is off; below the driver a devicetree test does not count, as it names another
    /// SoC's hardware.
    fn unmet(&self, doc: &Doc, s: &Symbol, dt_has: &str) -> Option<Vec<Cause>> {
        self.unmet_at(doc, s, dt_has, Some(0))
    }

    /// [`Index::unmet`] at `depth` below the driver; `None` leaves symbols not in `.config` out.
    fn unmet_at(
        &self,
        doc: &Doc,
        s: &Symbol,
        dt_has: &str,
        depth: Option<usize>,
    ) -> Option<Vec<Cause>> {
        let value = self.values(doc, dt_has);
        let mut out = Vec::new();
        for (a, c) in conditions(s, &value) {
            let c = c.as_str();
            if holds(c, &value) {
                continue;
            }
            // The symbols that can flip, on to n and off to y: the first 8 bound the search, and
            // one compared with `=` or `!=` keeps its value, as it is not a bool.
            let t = tokens(c);
            let cmp = |o: &str| matches!(o, "=" | "!=" | "<" | ">" | "<=" | ">=");
            let compared = |n: &str| {
                t.windows(2).any(|w| match w {
                    [Token::Word(a), Token::Op(o)] | [Token::Op(o), Token::Word(a)] => {
                        a == n && cmp(o)
                    }
                    _ => false,
                })
            };
            let mut names: Vec<String> = Vec::new();
            for n in symbols(c) {
                if names.len() < 8 && !compared(&n) && !names.contains(&n) {
                    names.push(n);
                }
            }
            // The symbols of `names` in the smallest sets whose flip makes `c` hold, with those
            // outside the bound taken as y when `rest`.
            let fewest = |c: &str, rest: bool| {
                let flips = |set: u32| {
                    holds(c, &|m: &str| match names.iter().position(|n| n == m) {
                        Some(i) if set >> i & 1 == 1 => bool_value(!truthy(&value(m))),
                        None if rest => "y".into(),
                        _ => value(m),
                    })
                };
                let sets: Vec<u32> = (0..1u32 << names.len()).filter(|&s| flips(s)).collect();
                let min = sets.iter().map(|s| s.count_ones()).min()?;
                Some((sets.iter().filter(|s| s.count_ones() == min)).fold(0, |a, s| a | s))
            };
            // With no such set, `c` is searched again with its comparisons taken as true, and its
            // symbols outside the search that are compared or off are named too.
            let (needed, rest) = fewest(c, false).map_or_else(
                || {
                    let mut loose = Vec::new();
                    let mut k = 0;
                    while k < t.len() {
                        if let Some(Token::Op(o)) = t.get(k + 1)
                            && cmp(o)
                        {
                            loose.push("y".to_string());
                            k += 3;
                            continue;
                        }
                        loose.push(match &t[k] {
                            Token::Word(w) | Token::Macro(w) => w.clone(),
                            Token::Str(s) => format!("\"{s}\""),
                            Token::Op(o) => o.to_string(),
                        });
                        k += 1;
                    }
                    (fewest(&loose.join(" "), true).unwrap_or(0), true)
                },
                |n| (n, false),
            );
            let mut off: Vec<Cause> =
                (names.iter().enumerate())
                    .filter(|(i, _)| needed >> i & 1 == 1)
                    .map(|(_, n)| n.clone())
                    .chain((symbols(c).into_iter()).filter(|n| {
                        rest && !names.contains(n) && (compared(n) || !truthy(&value(n)))
                    }))
                    .filter_map(|n| match self.value(&n) {
                        Value::Absent if !depth.is_some_and(|d| self.blocked(doc, &n, d)) => None,
                        v => Some(Cause::Off(n, v)),
                    })
                    .collect();
            if off.is_empty() && depth.is_none_or(|d| d == 0) {
                off = self.deciders(doc, c, &value);
            }
            if off.is_empty() {
                // What would turn on a symbol without a prompt names nothing this build has.
                if a.condition().is_none() {
                    continue;
                }
                return None;
            }
            for o in off {
                if !out.contains(&o) {
                    out.push(o);
                }
            }
        }
        Some(out)
    }

    /// Whether symbol `name`, not in `.config`, is defined in this build and kept off by a
    /// condition [`Index::unmet`] names; `depth` stops a dependency loop.
    fn blocked(&self, doc: &Doc, name: &str, depth: usize) -> bool {
        let def = self.defs.get(name).filter(|_| depth < 8);
        def.and_then(|d| self.unmet_at(doc, d, "", Some(depth + 1)))
            .is_some_and(|u| !u.is_empty())
    }

    /// For a holding condition with more than one symbol, the symbols that are on, with their
    /// values (`ARM y`, `MFD_STM32_LPTIMER m`), so a reader does not take an off alternative as
    /// the cause. `None` when none is set.
    pub fn holding(&self, cond: &str) -> Option<String> {
        let mut seen = HashSet::new();
        let on: Vec<String> = symbols(cond)
            .into_iter()
            .filter(|n| seen.insert(n.clone()))
            .filter_map(|n| match self.value(&n) {
                Value::Set { value, .. } if truthy(&value) => {
                    Some(format!("{n} {}", value.trim_matches('"')))
                }
                _ => None,
            })
            .collect();
        (!on.is_empty()).then(|| on.join(", "))
    }

    /// Why symbol `name` is off when all its conditions hold: `all conditions hold` when it has
    /// a prompt, else what selects it or that nothing does.
    pub fn why_unselected(&self, doc: &Doc, name: &str) -> String {
        if self.defs.get(name).is_some_and(|d| d.prompt.is_some()) {
            return "all conditions hold".into();
        }
        self.pulled(doc, name)
    }

    /// The conditions of driver `s` with `dt_has` taken as y: those that hold, then each that
    /// fails, followed a level deeper by what keeps it failing.
    pub fn chain(&self, doc: &Doc, s: &Symbol, dt_has: &str) -> Vec<Step> {
        let value = self.values(doc, dt_has);
        let mut out: Vec<Step> = Vec::new();
        for (a, c) in s.attrs.iter().filter_map(|a| Some((a, a.condition()?))) {
            if !holds(c, &value) || out.iter().any(|o| o.cond == c) {
                continue;
            }
            let one = one_symbol(c);
            let def = one.and_then(|n| self.defs.get(n));
            let at = (a.file.clone().unwrap_or(s.file.clone()), a.line);
            let (file, line) = def.map_or(at, |d| (d.file.clone(), d.line));
            out.push(Step {
                depth: 0,
                via: via(s, a, def),
                cond: c.to_string(),
                holds: true,
                value: one.map(|n| self.value(n)),
                file,
                line,
                why: None,
            });
        }
        self.failing(doc, s, dt_has, 0, &mut out);
        // A menu around the driver that also keeps an inner menu off shows under that one only.
        let deeper: HashSet<String> = (out.iter().filter(|s| s.depth > 0))
            .map(|s| s.cond.clone())
            .collect();
        let shown = |i: usize, s: &Step| {
            let leaf = out.get(i + 1).is_none_or(|n| n.depth == 0);
            s.holds || s.depth > 0 || !leaf || !deeper.contains(&s.cond)
        };
        (out.iter().enumerate())
            .filter(|(i, s)| shown(*i, s))
            .map(|(_, s)| s.clone())
            .collect()
    }

    /// The conditions of `s` that fail with `dt_has` taken as y, as steps at `depth`, each followed
    /// by what keeps it failing; below the driver only the first, one link per level.
    fn failing(&self, doc: &Doc, s: &Symbol, dt_has: &str, depth: usize, out: &mut Vec<Step>) {
        let value = self.values(doc, dt_has);
        let conds = conditions(s, &value);
        let conds = conds.iter().map(|(a, c)| (*a, c.as_str()));
        let failing = conds.filter(|(_, c)| !holds(c, &value));
        for (a, c) in failing.take(if depth == 0 { usize::MAX } else { 1 }) {
            if out.iter().any(|o| o.depth == depth && o.cond == c) {
                continue;
            }
            let at = (a.file.clone().unwrap_or(s.file.clone()), a.line);
            if let Some(n) = one_symbol(c) {
                self.off(doc, via(s, a, self.defs.get(n)), n, depth, at, out);
                continue;
            }
            out.push(Step {
                depth,
                via: via(s, a, None),
                cond: c.to_string(),
                holds: false,
                value: None,
                file: at.0.clone(),
                line: at.1,
                why: self.decided(doc, c, &value),
            });
            let (mut names, mut seen) = (symbols(c), HashSet::new());
            names.retain(|n| !truthy(&value(n)) && seen.insert(n.clone()));
            for n in &names {
                self.off(doc, Via::Needs, n, depth + 1, at.clone(), out);
            }
        }
    }

    /// The step for symbol `name`, off in a failing condition at `depth` that sits at `at`; then,
    /// for a symbol not in `.config`, what keeps it off a level deeper.
    fn off(
        &self,
        doc: &Doc,
        via: Via,
        name: &str,
        depth: usize,
        at: (PathBuf, usize),
        out: &mut Vec<Step>,
    ) {
        let (def, value) = (self.defs.get(name), self.value(name));
        let mut deeper = Vec::new();
        if let (Some(d), Value::Absent, true) = (def, &value, depth < 8) {
            self.failing(doc, d, "", depth + 1, &mut deeper);
        }
        let why = match def {
            _ if !deeper.is_empty() => None,
            None => (self.decided(doc, name, &self.values(doc, "")))
                .or_else(|| Some(format!("no {} Kconfig defines it", self.arch.as_ref()?))),
            Some(_) => Some(self.pulled(doc, name)),
        };
        let (file, line) = def.map_or(at, |d| (d.file.clone(), d.line));
        out.push(Step {
            depth,
            via,
            cond: name.to_string(),
            holds: false,
            value: Some(value),
            file,
            line,
            why,
        });
        out.extend(deeper);
    }

    /// The symbols to set to y for the driver whose [`Index::chain`] is `chain`, in the order to
    /// set them, outer menus first: each failing symbol with a prompt, and of a condition's
    /// alternatives only the first that makes it hold alone, one with something to set first.
    pub fn to_set(&self, doc: &Doc, chain: &[Step]) -> Vec<String> {
        let mut out: Vec<(usize, String)> = Vec::new();
        self.pick(chain, &self.values(doc, ""), &mut out);
        out.sort_by_key(|(depth, _)| std::cmp::Reverse(*depth));
        let mut names: Vec<String> = Vec::new();
        for (_, n) in out {
            if !names.contains(&n) {
                names.push(n);
            }
        }
        names
    }

    /// The symbols [`Index::to_set`] takes from `steps`, siblings each followed by their deeper
    /// steps, with their depths.
    fn pick(&self, steps: &[Step], value: &dyn Fn(&str) -> String, out: &mut Vec<(usize, String)>) {
        for group in groups(steps).filter(|g| !g[0].holds) {
            let (s, below) = (&group[0], &group[1..]);
            if s.value.is_some() {
                self.pick(below, value, out);
                if self.defs.get(&s.cond).is_some_and(|d| d.prompt.is_some()) {
                    out.push((s.depth, s.cond.clone()));
                }
                continue;
            }
            let alone: Vec<&[Step]> = (groups(below))
                .filter(|k| {
                    let on = |n: &str| if n == k[0].cond { "y".into() } else { value(n) };
                    holds(&s.cond, &on)
                })
                .collect();
            let sets = |k: &&&[Step]| {
                let mut o = Vec::new();
                self.pick(k, value, &mut o);
                !o.is_empty()
            };
            let alone = alone.iter().find(sets).or(alone.first());
            self.pick(alone.copied().unwrap_or(below), value, out);
        }
    }

    /// The devicetree tests that decide condition `c`, in words, `None` when none does.
    fn decided(&self, doc: &Doc, c: &str, value: &dyn Fn(&str) -> String) -> Option<String> {
        let words: Vec<String> = (self.deciders(doc, c, value).into_iter())
            .filter_map(|d| match d {
                Cause::Tree(w) => Some(w),
                Cause::Off(..) => None,
            })
            .collect();
        (!words.is_empty()).then(|| words.join("; "))
    }

    /// Whether a symbol that is on selects or implies `name`, in words: `implied by X`, else
    /// `nothing selects it`.
    fn pulled(&self, doc: &Doc, name: &str) -> String {
        let value = self.values(doc, "");
        let by: Vec<&str> = (self.pulls.get(name).into_iter().flatten())
            .filter(|(by, a)| {
                let cond = a.text.split_once(" if ").map(|(_, c)| c);
                self.value(by).is_y() && cond.is_none_or(|c| holds(c, &value))
            })
            .map(|(by, _)| by.as_str())
            .collect();
        match by.as_slice() {
            [] => (self.selectors(name)).unwrap_or_else(|| "nothing selects it".into()),
            _ => format!("implied by {}", by.join(", ")),
        }
    }

    /// On a kernel tree, the symbols that select `name`, which has no prompt and which nothing on
    /// selects: `only A, B select it`, at most three named. `None` on Zephyr or without them.
    fn selectors(&self, name: &str) -> Option<String> {
        self.arch.as_ref()?;
        self.defs.get(name).filter(|d| d.prompt.is_none())?;
        let mut seen = HashSet::new();
        let by: Vec<&str> = (self.pulls.get(name).into_iter().flatten())
            .filter(|(by, a)| a.text.starts_with("select ") && seen.insert(by))
            .map(|(by, _)| by.as_str())
            .collect();
        let more = match by.len() {
            0 => return None,
            1 => return Some(format!("only {} selects it", by[0])),
            n @ 4.. => format!(" and {} more", n - 3),
            _ => String::new(),
        };
        let named = by[..by.len().min(3)].join(", ");
        Some(format!("only {named}{more} select it"))
    }

    /// Symbol values for conditions: those of `.config`, `dt_has` as y, and a `$(dt_*)` test as
    /// the devicetree `doc` decides it (true when it does not).
    fn values<'a>(&'a self, doc: &'a Doc, dt_has: &'a str) -> impl Fn(&str) -> String + 'a {
        move |name| match self.value(name) {
            _ if name == dt_has => "y".into(),
            _ if name.starts_with('$') => {
                bool_value(test(doc, name, &self.vars).is_none_or(|(on, _)| on))
            }
            Value::Set { value, .. } => value.trim_matches('"').to_string(),
            _ => "n".into(),
        }
    }

    /// The `DT_HAS` symbols and `$(dt_*)` tests in `c` whose other result would change whether it
    /// holds, in words: `no okay st,stm32-dma-v1 or st,stm32-dma-v2 node`, `uart136 has timer`.
    fn deciders(&self, doc: &Doc, c: &str, value: &dyn Fn(&str) -> String) -> Vec<Cause> {
        let now = holds(c, value);
        let flips = |name: &str, on: bool| {
            let flip = |n: &str| if n == name { bool_value(!on) } else { value(n) };
            holds(c, &flip) != now
        };
        let (mut on, mut compats) = (false, Vec::new());
        for n in dt_has(c).filter(|n| flips(n, truthy(&value(n)))) {
            on = truthy(&value(n));
            let key = format!(
                "DT_COMPAT_{}",
                &n["DT_HAS_".len()..n.len() - "_ENABLED".len()]
            );
            compats.push(self.vars.get(&key).cloned().unwrap_or(n.to_string()));
        }
        let mut out: Vec<Cause> = Vec::new();
        if let Some((last, rest)) = compats.split_last() {
            let list = match rest {
                [] => last.clone(),
                _ => format!("{} or {last}", rest.join(", ")),
            };
            let words = if on { "an okay" } else { "no okay" };
            out.push(Cause::Tree(format!("{words} {list} node")));
        }
        for t in tokens(c) {
            let Token::Macro(m) = t else { continue };
            if let Some((_, words)) = test(doc, &m, &self.vars).filter(|(on, _)| flips(&m, *on)) {
                out.push(Cause::Tree(words));
            }
        }
        out
    }

    /// The symbols the devicetree switches for `node`: those whose Kconfig lines pass its
    /// compatible, label, path, chosen name or alias to a `$(dt_*)` test, and those a built driver
    /// of it selects on a `DT_HAS` condition that is false. Each symbol once, the drivers left out,
    /// and only what `.config` and the tree decide. `r` is the node's [`Index::report`].
    pub fn switches(&self, doc: &Doc, node: &Node, r: &Report) -> Vec<Switch> {
        let keys = keys(doc, node);
        let value = self.values(doc, "");
        let drivers: Vec<&(&Symbol, Value)> = r.links.iter().flat_map(Link::drivers).collect();
        let mine = (self.dt_syms.iter())
            .flat_map(|s| s.attrs.iter().map(move |a| (s, a)))
            .filter(|(_, a)| {
                // A compatible names the node in the `dt_compat_*` functions only, not as the
                // compatible a labeled node must have.
                let compat = a.text.contains("$(dt_compat") || a.text.contains("$(dt_has_compat");
                (dt_keys(&a.text, &self.vars).iter())
                    .any(|k| keys.contains(k) && (compat || !k.starts_with("compat:")))
            });
        let selects = (drivers.iter())
            .filter(|(_, v)| v.is_y())
            .flat_map(|(s, _)| s.attrs.iter().map(move |a| (*s, a)))
            .filter(|(_, a)| a.text.starts_with("select ") && dt_has(&a.text).next().is_some())
            .filter(|(_, a)| (a.text.split_once(" if ")).is_some_and(|(_, c)| !holds(c, &value)));
        // The first cause, in words.
        let words = |c: Vec<Cause>| match c.into_iter().next() {
            Some(Cause::Off(n, Value::Set { value, .. })) if truthy(&value) => {
                format!("needs {n} off")
            }
            Some(Cause::Off(n, _)) => format!("needs {n}"),
            Some(Cause::Tree(w)) => w,
            None => String::new(),
        };
        let mut out: Vec<Switch> = Vec::new();
        for (s, a) in mine.chain(selects) {
            let select = (a.text.strip_prefix("select ")).and_then(|t| t.split_once(" if "));
            let (name, why) = match select {
                Some((x, c)) => {
                    let (x, why) = (x.trim(), words(self.deciders(doc, c, &value)));
                    match holds(c, &value) {
                        // Something else turned it on.
                        false if self.value(x).is_y() => continue,
                        false => (x, why),
                        true if self.value(&s.name).is_y() => {
                            (x, format!("selected by {} since {why}", s.name))
                        }
                        true => (x, format!("selected by {} once built, since {why}", s.name)),
                    }
                }
                None => {
                    let rest = ["depends on ", "if ", "def_bool ", "default "]
                        .into_iter()
                        .find_map(|p| a.text.strip_prefix(p));
                    let Some(rest) = rest else { continue };
                    let c = rest.split_once(" if ").map_or(rest, |(_, c)| c);
                    let why = match self.value(&s.name) {
                        Value::Set { value, .. } if value != "y" => continue,
                        v if v.is_y() => words(self.deciders(doc, c, &value)),
                        _ => match self.unmet_at(doc, s, "", None) {
                            None => continue,
                            Some(u) if u.is_empty() => words(self.deciders(doc, c, &value)),
                            Some(u) => words(u),
                        },
                    };
                    (s.name.as_str(), why)
                }
            };
            let driver = drivers.iter().any(|(d, _)| d.name == name);
            if why.is_empty() || driver || out.iter().any(|o| o.name == name) {
                continue;
            }
            let (file, line) = (a.file.clone().unwrap_or(s.file.clone()), a.line);
            let (name, value) = (name.to_string(), self.value(name));
            out.push(Switch {
                name,
                value,
                why,
                file,
                line,
            });
        }
        // The options of each instance a switch turns on, as `.config` has them.
        let node = doc.resolve(node);
        let who = node.labels.first().unwrap_or(&node.name);
        let on: Vec<String> = (out.iter().filter(|s| s.value.is_y()))
            .map(|s| s.name.clone())
            .collect();
        for s in &self.instances {
            let conds = s.attrs.iter().filter_map(Attr::condition);
            if conds.flat_map(symbols).any(|n| on.contains(&n))
                && self.value(&s.name) != Value::Absent
            {
                out.push(Switch {
                    name: s.name.clone(),
                    value: self.value(&s.name),
                    why: format!("per-instance options for {who}"),
                    file: s.file.clone(),
                    line: s.line,
                });
            }
        }
        out
    }
}

/// A `$(dt_*)` test that the devicetree `doc` decides: its result, and the result in words. `None`
/// for a call that returns a value, compares with a value other than `True`, or that dtective
/// does not know.
fn test(doc: &Doc, call: &str, vars: &Vars) -> Option<(bool, String)> {
    let a = args(call, vars);
    if a.iter().skip(1).any(|a| a.contains("$(")) || a.get(3).is_some_and(|v| v != "True") {
        return None;
    }
    let arg = |i: usize| a.get(i).map_or("", String::as_str);
    let (x, p) = (arg(1), arg(2));
    let okay: Vec<&Node> = (doc.walk())
        .filter(|n| n.okay() && n.compatibles().any(|c| c == x))
        .collect();
    let has = |n: &Node| n.prop(p).is_some();
    // A path, or an alias for one.
    let by_path = |p: &str| match p.starts_with('/') {
        true => doc.find_path(p),
        false => doc.find_path(doc.find_path("/aliases")?.prop(p)?.strs().next()?),
    };
    let (on, yes, no) = match a[0].as_str() {
        "dt_compat_enabled" => (
            !okay.is_empty(),
            format!("an okay {x} node"),
            format!("no okay {x} node"),
        ),
        "dt_compat_any_has_prop" => (
            okay.iter().any(|n| has(n)),
            format!("an okay {x} node has {p}"),
            format!("no okay {x} node has {p}"),
        ),
        "dt_compat_all_has_prop" => (
            !okay.is_empty() && okay.iter().all(|n| has(n)),
            format!("every okay {x} node has {p}"),
            format!("not every okay {x} node has {p}"),
        ),
        "dt_nodelabel_enabled" => {
            let on = doc.find_label(x).is_some_and(Node::okay);
            (on, format!("{x} is okay"), format!("{x} is not okay"))
        }
        "dt_nodelabel_enabled_with_compat" => (
            (doc.find_label(x)).is_some_and(|n| n.okay() && n.compatibles().any(|c| c == p)),
            format!("{x} is an okay {p}"),
            format!("{x} is not an okay {p}"),
        ),
        "dt_nodelabel_has_prop" | "dt_nodelabel_bool_prop" => (
            doc.find_label(x).is_some_and(has),
            format!("{x} has {p}"),
            format!("{x} has no {p}"),
        ),
        "dt_node_has_prop" | "dt_node_bool_prop" => (
            by_path(x).is_some_and(has),
            format!("{x} has {p}"),
            format!("{x} has no {p}"),
        ),
        "dt_path_enabled" | "dt_alias_enabled" => (
            by_path(x).is_some_and(Node::okay),
            format!("{x} is okay"),
            format!("{x} is not okay"),
        ),
        _ => return None,
    };
    Some((on, if on { yes } else { no }))
}

/// The keys `node` goes by in `dt_*` calls (see [`dt_keys`]): its path, compatibles and labels,
/// and the chosen names and aliases that point to it.
fn keys(doc: &Doc, node: &Node) -> Vec<String> {
    let node = doc.resolve(node);
    let mut keys = vec![format!("path:{}", node.path)];
    keys.extend(node.compatibles().map(|c| format!("compat:{c}")));
    keys.extend(node.labels.iter().map(|l| format!("label:{l}")));
    for u in usage::node_uses(doc, Path::new(""), node) {
        match u.how {
            How::Node { node, prop } if node == "/chosen" => keys.push(format!("chosen:{prop}")),
            // `dt_node_*` functions take an alias for a path too.
            How::Node { node, prop } if node == "/aliases" => {
                keys.extend([format!("alias:{prop}"), format!("path:{prop}")])
            }
            _ => {}
        }
    }
    keys
}

/// Whether `s` depends on `dt_has` (`depends on` or an `if` block), as opposed to naming it only
/// in a `default` or `select ... if`, and builds code: a driver for the compatible, not one of
/// its options.
fn driver(s: &Symbol, dt_has: &str) -> bool {
    s.builds
        && (s.attrs.iter())
            .filter_map(Attr::condition)
            .any(|c| self::dt_has(c).any(|n| n == dt_has))
}

/// The `depends on` and `if` conditions of `s`; for a symbol without a prompt whose conditions
/// all hold, then what would turn it on when that fails: its `default` lines as one condition,
/// at the first of them.
fn conditions<'s>(s: &'s Symbol, value: &dyn Fn(&str) -> String) -> Vec<(&'s Attr, String)> {
    let mut out: Vec<(&Attr, String)> = (s.attrs.iter())
        .filter_map(|a| Some((a, a.condition()?.to_string())))
        .collect();
    if s.prompt.is_some() || out.iter().any(|(_, c)| !holds(c, value)) {
        return out;
    }
    let defaults: Vec<(&Attr, String)> = (s.attrs.iter())
        .filter_map(|a| {
            let rest = ["default ", "def_bool ", "def_tristate "]
                .into_iter()
                .find_map(|p| a.text.strip_prefix(p))?;
            let (v, c) = rest.split_once(" if ").unwrap_or((rest, "y"));
            (v != "n").then(|| match (v, c) {
                ("y", c) => (a, c.to_string()),
                (v, "y") => (a, v.to_string()),
                (v, c) => (a, format!("({v}) && ({c})")),
            })
        })
        .collect();
    let any: Vec<&str> = defaults.iter().map(|(_, c)| c.as_str()).collect();
    let any = any.join(" || ");
    if let Some((a, _)) = defaults.first().filter(|_| !holds(&any, value)) {
        out.push((a, any));
    }
    out
}

/// `steps` cut where each step of the first depth starts, each with the deeper steps after it.
fn groups(steps: &[Step]) -> impl Iterator<Item = &[Step]> {
    let top = steps.first().map_or(0, |s| s.depth);
    let mut rest = steps;
    std::iter::from_fn(move || {
        let end = 1 + rest.get(1..)?.iter().take_while(|s| s.depth > top).count();
        let (group, tail) = rest.split_at(end);
        rest = tail;
        Some(group)
    })
}

/// The symbol a condition is, when it is just one.
fn one_symbol(cond: &str) -> Option<&str> {
    let one = matches!(tokens(cond).as_slice(), [Token::Word(_)]);
    one.then_some(cond.trim())
        .filter(|c| !matches!(*c, "y" | "n" | "m"))
}

/// How `s` gets the condition of `a`, `def` the symbol the condition is when it is one.
fn via(s: &Symbol, a: &Attr, def: Option<&Symbol>) -> Via {
    match a.file.is_some() || a.line < s.line {
        _ if a.condition().is_none() => Via::Needs,
        false => Via::DependsOn,
        true if def.is_some_and(|d| d.menuconfig) => Via::Menuconfig,
        true if a.text.starts_with("if ") => Via::If,
        true => Via::Menu,
    }
}

/// The compiled sources CMake adds under a symbol that depends on a `DT_HAS` symbol, by
/// compatible in identifier form: `nordic_nrf_pinctrl` to `pinctrl_nrf.c` through
/// `zephyr_library_sources_ifdef(CONFIG_PINCTRL_NRF pinctrl_nrf.c)` and `PINCTRL_NRF` depending on
/// `DT_HAS_NORDIC_NRF_PINCTRL_ENABLED`. These are the drivers without `DT_DRV_COMPAT`, such as pin
/// controllers. Reads the `CMakeLists.txt` and `Kconfig*` files of each compiled source's directory.
pub(crate) fn gated_sources<'a>(
    compiled: impl IntoIterator<Item = &'a Path>,
) -> HashMap<String, Vec<PathBuf>> {
    let compiled: HashSet<&Path> = compiled.into_iter().collect();
    let dirs: HashSet<&Path> = compiled.iter().filter_map(|f| f.parent()).collect();
    let mut out: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for dir in dirs {
        let Ok(cmake) = fs::read_to_string(dir.join("CMakeLists.txt")) else {
            continue;
        };
        let calls = cmake.split("_ifdef(").skip(1);
        let gated: Vec<(&str, PathBuf)> = calls
            .flat_map(|call| {
                let mut words = call.split(')').next().unwrap_or("").split_whitespace();
                let sym = words.next().and_then(|w| w.strip_prefix("CONFIG_"));
                words.filter_map(move |w| {
                    let w = w.trim_matches('"');
                    let w = w.strip_prefix("${CMAKE_CURRENT_SOURCE_DIR}/").unwrap_or(w);
                    Some((sym?, dir.join(w)))
                })
            })
            .filter(|(_, f)| compiled.contains(f.as_path()))
            .collect();
        if gated.is_empty() {
            continue;
        }
        let kconfigs = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path());
        let syms: Vec<Symbol> = kconfigs
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("Kconfig"))
            })
            .filter_map(|p| Some(scan(&fs::read_to_string(&p).ok()?, &p).0))
            .flatten()
            .collect();
        for (name, file) in gated {
            let conds = syms
                .iter()
                .filter(|s| s.name == name)
                .flat_map(|s| &s.attrs);
            for c in conds.filter_map(Attr::condition).flat_map(dt_has) {
                let compat = &c["DT_HAS_".len()..c.len() - "_ENABLED".len()];
                let files = out.entry(compat.to_ascii_lowercase()).or_default();
                if !files.contains(&file) {
                    files.push(file.clone());
                }
            }
        }
    }
    out
}

/// The `DT_HAS_..._ENABLED` words in `text`.
fn dt_has(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| {
            let compat = w
                .strip_prefix("DT_HAS_")
                .and_then(|w| w.strip_suffix("_ENABLED"));
            compat.is_some_and(|c| !c.is_empty())
        })
}

/// Whether each line of a Kconfig file counts for the build, which parses every arch's and SoC's
/// files: a line of a `config X` entry when X is in `config`, a line outside entries when the file
/// has no entry or one in `config`. Entries end at the next unindented line.
fn counts(text: &str, config: &HashMap<String, Value>) -> Vec<bool> {
    let value = |n: &str| config_value(config, n);
    // Whether every `if` block around the line holds, e.g. `if SOC_SERIES_STM32C0X`.
    let mut ifs: Vec<bool> = Vec::new();
    let (mut cur, mut any, mut none) = (None, false, true);
    let entries: Vec<(Option<&str>, bool)> = (text.lines())
        .map(|l| {
            let t = uncomment(l).trim();
            match t.split_once(' ').unwrap_or((t, "")) {
                ("config" | "menuconfig" | "configdefault", name) => {
                    cur = Some(name.trim());
                    none = false;
                    any |= ifs.iter().all(|i| *i) && config.contains_key(name.trim());
                }
                ("if", cond) => {
                    cur = None;
                    ifs.push(holds(cond, &value));
                }
                ("endif", _) => {
                    cur = None;
                    ifs.pop();
                }
                _ if !(t.is_empty()
                    || t.starts_with('#')
                    || l.starts_with(char::is_whitespace)) =>
                {
                    cur = None
                }
                _ => {}
            }
            (cur, ifs.iter().all(|i| *i))
        })
        .collect();
    (entries.into_iter())
        .map(|(e, live)| live && e.map_or(none || any, |n| config.contains_key(n)))
        .collect()
}

/// The value of symbol `n` for a condition, from `config` alone: `y` for a `$(...)` call.
fn config_value(config: &HashMap<String, Value>, n: &str) -> String {
    match config.get(n) {
        _ if n.starts_with('$') => "y".into(),
        Some(Value::Set { value, .. }) => value.trim_matches('"').to_string(),
        _ => "n".into(),
    }
}

/// A Kconfig macro variable line, `NAME := value` or `NAME = value`.
fn var(line: &str) -> Option<(String, String)> {
    let end = line.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
    let rest = line[end..].trim_start();
    let value = rest.strip_prefix(":=").or_else(|| rest.strip_prefix('='))?;
    (end > 0).then(|| (line[..end].to_string(), value.trim().to_string()))
}

/// `text` with every `$(NAME)` of a known variable replaced by its value, nested ones too.
fn expand(text: &str, vars: &Vars) -> String {
    let mut s = text.to_string();
    for _ in 0..4 {
        let (mut out, mut rest, mut changed) = (String::new(), s.as_str(), false);
        while let Some(i) = rest.find("$(") {
            out.push_str(&rest[..i]);
            let after = &rest[i + 2..];
            let end = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            match vars.get(&after[..end]) {
                Some(v) if after[end..].starts_with(')') => {
                    out.push_str(v);
                    rest = &after[end + 1..];
                    changed = true;
                }
                _ => {
                    out.push_str("$(");
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        s = out;
        if !changed {
            break;
        }
    }
    s
}

/// The node keys of every `$(dt_<fn>,<args>)` call in `text`, arguments expanded through `vars`: the
/// first argument as `compat:`, `chosen:`, `label:`, `alias:` or `path:` by the function's name, and
/// the second as `compat:` for the `*_has_compat` and `*_with_compat` functions. A variable holding
/// a call, as in `DT_ICLK_PATH := $(dt_nodelabel_path,iclk)`, gives that call's keys.
fn dt_keys(text: &str, vars: &Vars) -> Vec<String> {
    let mut out = Vec::new();
    for (i, _) in text.match_indices("$(dt_") {
        let args = args(&text[i..], vars);
        for a in args.iter().skip(1) {
            if a.contains("$(dt_") && !text.contains(a.as_str()) {
                out.extend(dt_keys(a, vars));
            }
        }
        let name = args[0].as_str();
        let first = if name.starts_with("dt_compat") || name == "dt_has_compat" {
            "compat"
        } else if name.starts_with("dt_chosen") {
            "chosen"
        } else if name.starts_with("dt_nodelabel") {
            "label"
        } else if name.starts_with("dt_alias") {
            "alias"
        } else if name.starts_with("dt_node") || name.starts_with("dt_path") {
            "path"
        } else {
            continue;
        };
        out.extend(args.get(1).map(|a| format!("{first}:{a}")));
        if first != "compat" && (name.ends_with("has_compat") || name.ends_with("with_compat")) {
            out.extend(args.get(2).map(|a| format!("compat:{a}")));
        }
    }
    out
}

/// The function name and arguments of the `$(name,args...)` call `text` starts with, each argument
/// expanded through `vars` and trimmed.
fn args(text: &str, vars: &Vars) -> Vec<String> {
    let (mut args, mut cur, mut depth) = (Vec::new(), String::new(), 0);
    for c in text[2..].chars() {
        match c {
            ')' if depth == 0 => break,
            ',' if depth == 0 => args.push(std::mem::take(&mut cur)),
            '(' | ')' => {
                depth += if c == '(' { 1 } else { -1 };
                cur.push(c);
            }
            _ => cur.push(c),
        }
    }
    args.push(cur);
    for a in &mut args[1..] {
        *a = expand(a, vars).trim().to_string();
    }
    args
}

/// `CONFIG_X=v` and `# CONFIG_X is not set` lines of a `.config`.
pub(crate) fn config(text: &str) -> HashMap<String, Value> {
    let mut out = HashMap::new();
    for (i, l) in text.lines().enumerate() {
        let line = i + 1;
        if let Some((name, value)) = l.strip_prefix("CONFIG_").and_then(|l| l.split_once('=')) {
            let value = value.to_string();
            out.insert(name.to_string(), Value::Set { line, value });
        } else if let Some(name) = l
            .strip_prefix("# CONFIG_")
            .and_then(|l| l.strip_suffix(" is not set"))
        {
            out.insert(name.to_string(), Value::NotSet { line });
        }
    }
    out
}

/// Kconfig macro variables by name.
type Vars = HashMap<String, String>;

/// A `source` line: the path as written, whether it is relative to the file (`rsource`), the
/// conditions around it and the variables the file set before it.
type Sourced = (String, bool, Vec<Attr>, Vars);

/// The `config` and `menuconfig` entries of one Kconfig file, with their prompts, the attribute lines worth showing and the conditions of
/// the blocks around them; and the file's `source` lines.
pub(crate) fn scan(text: &str, file: &Path) -> (Vec<Symbol>, Vec<Sourced>) {
    // Logical lines: (1-based first line, indent width, text with continuations joined).
    let mut logical: Vec<(usize, usize, String)> = Vec::new();
    let mut open = false;
    for (i, raw) in text.lines().enumerate() {
        let (body, more) = match raw.strip_suffix('\\') {
            Some(b) => (b, true),
            None => (raw, false),
        };
        match logical.last_mut() {
            Some((_, _, t)) if open => {
                t.push(' ');
                t.push_str(body);
            }
            _ => logical.push((i + 1, indent(raw), body.to_string())),
        }
        open = more;
    }

    let mut out = Vec::new();
    let mut sourced = Vec::new();
    // The `if`, `menu` and `choice` blocks around the current line, with their conditions; the
    // innermost takes `depends on` lines until its first entry.
    let mut blocks: Vec<Vec<Attr>> = Vec::new();
    let mut open = false;
    let around = |blocks: &Vec<Vec<Attr>>| blocks.concat();
    let mut cur: Option<Symbol> = None;
    let mut help: Option<usize> = None;
    let mut vars = Vars::new();
    for (line, ind, text) in logical {
        let text = crate::source::squash(uncomment(&text));
        if let Some(h) = help {
            if text.is_empty() || ind > h {
                continue;
            }
            help = None;
        }
        if let Some((k, v)) = var(&text) {
            vars.insert(k, v);
            continue;
        }
        let (word, rest) = text.split_once(' ').unwrap_or((&text, ""));
        let attr = || Attr {
            line,
            text: text.clone(),
            file: None,
        };
        match word {
            "config" | "menuconfig" => {
                out.extend(cur.take());
                open = false;
                cur = Some(Symbol {
                    name: rest.to_string(),
                    file: file.to_path_buf(),
                    line,
                    prompt: None,
                    menuconfig: word == "menuconfig",
                    builds: false,
                    attrs: around(&blocks),
                });
            }
            "if" => {
                out.extend(cur.take());
                blocks.push(vec![attr()]);
                open = false;
            }
            "menu" | "choice" => {
                out.extend(cur.take());
                blocks.push(Vec::new());
                open = true;
            }
            "endif" | "endmenu" | "endchoice" => {
                out.extend(cur.take());
                blocks.pop();
                open = false;
            }
            "source" | "rsource" | "osource" | "orsource" => {
                out.extend(cur.take());
                open = false;
                let path = rest.trim_matches('"').to_string();
                sourced.push((
                    path,
                    word.starts_with('r') || word == "orsource",
                    around(&blocks),
                    vars.clone(),
                ));
            }
            "comment" | "mainmenu" => {
                out.extend(cur.take());
                open = false;
            }
            "depends" if open && cur.is_none() => {
                blocks.last_mut().expect("open").push(attr());
            }
            "help" | "---help---" => help = Some(ind),
            _ => {
                let Some(sym) = cur.as_mut() else { continue };
                if matches!(
                    word,
                    "bool" | "tristate" | "string" | "int" | "hex" | "prompt"
                ) && let Some(p) = rest.split('"').nth(1)
                {
                    sym.prompt = Some(p.to_string());
                }
                if matches!(word, "depends" | "default" | "select" | "imply")
                    || word.starts_with("def_")
                {
                    sym.attrs.push(attr());
                }
            }
        }
    }
    out.extend(cur);
    out.retain(|s| !s.attrs.iter().any(Attr::dead));
    (out, sourced)
}

/// Puts `file` in `order` after the files that read it, each file once.
fn after_readers<'a>(
    file: &'a Path,
    readers: &HashMap<&Path, Vec<&'a Path>>,
    done: &mut HashSet<&'a Path>,
    order: &mut Vec<&'a Path>,
) {
    if done.insert(file) {
        for r in readers.get(file).into_iter().flatten() {
            after_readers(r, readers, done, order);
        }
        order.push(file);
    }
}

/// The files of `known` that `at` names; `*` in it matches within one directory. Only the files
/// under the directories before the first `*` are tried. `at` is normalized, so its separators
/// are the system's, as those of `sources.txt` are.
fn matching<'a>(at: &Path, known: &BTreeSet<&'a Path>) -> Vec<&'a Path> {
    let at = crate::explain::normalize(at);
    let text = at.to_string_lossy();
    if !text.contains('*') {
        return known.get(at.as_path()).copied().into_iter().collect();
    }
    let sep = std::path::MAIN_SEPARATOR;
    let not_sep = format!("[^{}]*", regex::escape(&sep.to_string()));
    let glob = format!("^{}$", regex::escape(&text).replace(r"\*", &not_sep));
    let Ok(re) = regex::Regex::new(&glob) else {
        return Vec::new();
    };
    let fixed = text.split('*').next().unwrap_or_default();
    let dir = Path::new(&fixed[..fixed.rfind(sep).map_or(0, |i| i + 1)]);
    (known.range::<Path, _>((Bound::Included(dir), Bound::Unbounded)))
        .copied()
        .take_while(|f| f.starts_with(dir))
        .filter(|f| re.is_match(&f.to_string_lossy()))
        .collect()
}

/// Whether a Kconfig condition holds: `&&`, `||`, `!`, parentheses, `=` and `!=` over symbols
/// and constants, a symbol's value from `value` (`n` when it has none), and a `$(...)` call's
/// from `value` too, given the call as written. A `<`/`>` comparison counts as true.
fn holds(cond: &str, value: &dyn Fn(&str) -> String) -> bool {
    let mut t = tokens(cond).into_iter().peekable();
    truthy(&or(&mut t, value))
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Word(String),
    Str(String),
    /// A `$(...)` call, as written.
    Macro(String),
    Op(&'static str),
}

/// The tokens of a condition.
fn tokens(cond: &str) -> Vec<Token> {
    let (mut out, b) = (Vec::new(), cond.as_bytes());
    let mut i = 0;
    while i < b.len() {
        let rest = &cond[i..];
        let op = ["&&", "||", "!=", "<=", ">=", "=", "!", "(", ")", "<", ">"]
            .into_iter()
            .find(|o| rest.starts_with(o));
        if rest.starts_with("$(") {
            let mut depth = 0;
            let end = rest.char_indices().find(|&(_, c)| {
                depth += match c {
                    '(' => 1,
                    ')' => -1,
                    _ => 0,
                };
                c == ')' && depth == 0
            });
            let n = end.map_or(rest.len(), |(e, _)| e + 1);
            out.push(Token::Macro(rest[..n].to_string()));
            i += n;
        } else if let Some(s) = rest.strip_prefix('"') {
            let end = s.find('"').unwrap_or(s.len());
            out.push(Token::Str(s[..end].to_string()));
            i += end + 2;
        } else if let Some(o) = op {
            out.push(Token::Op(o));
            i += o.len();
        } else if b[i].is_ascii_alphanumeric() || b[i] == b'_' {
            let n = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            out.push(Token::Word(rest[..n].to_string()));
            i += n;
        } else {
            i += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    out
}

type Tokens = std::iter::Peekable<std::vec::IntoIter<Token>>;

fn truthy(v: &str) -> bool {
    v == "y" || v == "m"
}

fn bool_value(b: bool) -> String {
    if b { "y" } else { "n" }.into()
}

fn or(t: &mut Tokens, value: &dyn Fn(&str) -> String) -> String {
    let mut v = and(t, value);
    while t.next_if_eq(&Token::Op("||")).is_some() {
        let r = and(t, value);
        v = bool_value(truthy(&v) || truthy(&r));
    }
    v
}

fn and(t: &mut Tokens, value: &dyn Fn(&str) -> String) -> String {
    let mut v = not(t, value);
    while t.next_if_eq(&Token::Op("&&")).is_some() {
        let r = not(t, value);
        v = bool_value(truthy(&v) && truthy(&r));
    }
    v
}

fn not(t: &mut Tokens, value: &dyn Fn(&str) -> String) -> String {
    if t.next_if_eq(&Token::Op("!")).is_some() {
        return bool_value(!truthy(&not(t, value)));
    }
    let a = atom(t, value);
    match t.next_if(|x| matches!(x, Token::Op("=" | "!=" | "<" | ">" | "<=" | ">="))) {
        Some(Token::Op(op)) => {
            let b = atom(t, value);
            bool_value(match op {
                "=" => a == b,
                "!=" => a != b,
                _ => true,
            })
        }
        _ => a,
    }
}

fn atom(t: &mut Tokens, value: &dyn Fn(&str) -> String) -> String {
    match t.next() {
        Some(Token::Op("(")) => {
            let v = or(t, value);
            t.next_if_eq(&Token::Op(")"));
            v
        }
        Some(Token::Word(w)) if matches!(w.as_str(), "y" | "n" | "m") => w,
        Some(Token::Word(w)) => value(&w),
        Some(Token::Str(s)) => s,
        Some(Token::Macro(m)) => value(&m),
        _ => "y".into(),
    }
}

/// The symbols a condition names, constants and macros left out.
fn symbols(cond: &str) -> Vec<String> {
    let words = tokens(cond).into_iter().filter_map(|t| match t {
        Token::Word(w) if !matches!(w.as_str(), "y" | "n" | "m") => Some(w),
        _ => None,
    });
    words
        .filter(|w| !w.starts_with(|c: char| c.is_ascii_digit()))
        .collect()
}

/// `line` without its `#` comment, a `#` inside double quotes left alone.
fn uncomment(line: &str) -> &str {
    let mut quoted = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '#' if !quoted => return &line[..i],
            _ => {}
        }
    }
    line
}

/// Leading whitespace width, a tab counting to the next multiple of 8.
fn indent(line: &str) -> usize {
    line.chars()
        .take_while(|c| c.is_whitespace())
        .fold(0, |w, c| if c == '\t' { (w / 8 + 1) * 8 } else { w + 1 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source;
    use std::process;
    use std::time::Instant;

    /// A driver without `DT_DRV_COMPAT` is found through CMake and Kconfig, the uncompiled one and
    /// the one under a plain symbol are not.
    #[test]
    fn gated_sources_follow_cmake_and_kconfig() {
        let dir =
            std::env::temp_dir().join(format!("{}-gated-{}", crate::NAME, std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, text: &str| fs::write(dir.join(name), text).unwrap();
        write(
            "CMakeLists.txt",
            "zephyr_library_sources_ifdef(CONFIG_PINCTRL_NRF pinctrl_nrf.c)\n\
             zephyr_library_sources_ifdef(CONFIG_PINCTRL_X x.c)\n\
             zephyr_library_sources_ifdef(CONFIG_PINCTRL_Y\n  y.c\n)\n",
        );
        write(
            "Kconfig.nrf",
            "config PINCTRL_NRF\n\tbool \"nRF\"\n\tdepends on DT_HAS_NORDIC_NRF_PINCTRL_ENABLED\n\n\
             config PINCTRL_X\n\tbool \"X\"\n\tdepends on DT_HAS_VND_X_ENABLED\n\n\
             config PINCTRL_Y\n\tbool \"Y\"\n\tdefault y if DT_HAS_VND_Y_ENABLED\n",
        );
        let (nrf, y) = (dir.join("pinctrl_nrf.c"), dir.join("y.c"));
        let got = gated_sources([nrf.as_path(), y.as_path()]);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            got,
            HashMap::from([("nordic_nrf_pinctrl".into(), vec![nrf])])
        );
    }

    const FIXTURE: &str = "\
config FOO_DRV
\tbool \"Foo driver\"
\tdefault y
\tdepends on DT_HAS_VND_FOO_ENABLED && \\
\t\t   SERIAL
\tselect BAR if DT_HAS_VND_DMA_ENABLED
\thelp
\t  depends on DT_HAS_VND_HELP_ENABLED is help text.

\t  More help.

if FOO_DRV
config FOO_OPT
\tint \"Option\"
\tdefault 4
endif

if DT_HAS_VND_BAZ_ENABLED
menuconfig BAZ
\tdef_bool y
endif

config QUX
\tbool
\tdefault y if DT_HAS_VND_QUX_ENABLED

menu \"Bus\"
\tdepends on BUS
if BUS_X
n = 3
rsource \"Kconfig.x\"
endif
config IN_MENU
\tbool \"x\"
\tdepends on DT_HAS_VND_X_ENABLED
endmenu
";

    const NESTED: &str = "\
menuconfig BUS
\tbool \"Bus\"

if BUS
menuconfig SUB
\tbool \"Sub\"
\tdefault y

if SUB
config VND_DRV
\tbool \"Vnd driver\"
\tdefault y
\tdepends on DT_HAS_VND_X_ENABLED
\tdepends on ALT_A || ALT_B

config VND_DRV_OPT
\tbool \"Option\"
\tdepends on DT_HAS_VND_X_ENABLED
endif
endif

config OTHER
\tbool \"Other\"
\timply BUS

config ALT_A
\tbool

config ALT_B
\tbool \"B\"
";

    /// A driver in a menu inside a menu: one step per level, the outer menu under the inner one
    /// only; an option no CMake file names is no driver.
    #[test]
    fn chain_through_nested_menus() {
        let dir =
            std::env::temp_dir().join(format!("{}-chain-{}", crate::NAME, std::process::id()));
        let (src, build) = (dir.join("src/Kconfig"), dir.join("build"));
        for d in ["src", "build/zephyr/kconfig", "build/Kconfig"] {
            fs::create_dir_all(dir.join(d)).unwrap();
        }
        let write = |f: &Path, text: &str| fs::write(f, text).unwrap();
        write(&src, NESTED);
        let cmake = "zephyr_library_sources_ifdef(CONFIG_VND_DRV vnd.c)\n";
        write(&dir.join("src/CMakeLists.txt"), cmake);
        write(
            &build.join("zephyr/kconfig/sources.txt"),
            &src.display().to_string(),
        );
        let config = "CONFIG_DT_HAS_VND_X_ENABLED=y\n# CONFIG_BUS is not set\nCONFIG_OTHER=y\n\
                      # CONFIG_ALT_A is not set\n# CONFIG_ALT_B is not set\n";
        write(&build.join("zephyr/.config"), config);
        write(
            &build.join("Kconfig/Kconfig.dts"),
            "config DT_HAS_VND_X_ENABLED\n",
        );
        let index = Index::new(&build, &dir, None).unwrap();
        fs::remove_dir_all(&dir).unwrap();

        let doc = source::parse("/ { x: x { compatible = \"vnd,x\"; }; };\n");
        let r = index.report(&doc, doc.find_label("x").unwrap());
        let off = |n: &str, v| Cause::Off(n.into(), v);
        let unmet = vec![
            off("BUS", Value::NotSet { line: 2 }),
            off("SUB", Value::Absent),
            off("ALT_A", Value::NotSet { line: 4 }),
            off("ALT_B", Value::NotSet { line: 5 }),
        ];
        let (name, value) = ("VND_DRV".into(), Value::Absent);
        assert_eq!(r.why, [Why::DriverOff { name, value, unmet }]);

        let (s, _) = r.links[0].drivers().next().unwrap();
        let chain = index.chain(&doc, s, "DT_HAS_VND_X_ENABLED");
        let got: Vec<_> = (chain.iter())
            .map(|s| {
                (
                    s.depth,
                    s.via,
                    s.cond.as_str(),
                    s.holds,
                    s.line,
                    s.why.as_deref(),
                )
            })
            .collect();
        let dt = "DT_HAS_VND_X_ENABLED";
        assert_eq!(
            got,
            [
                (0, Via::DependsOn, dt, true, 13, None),
                (0, Via::Menuconfig, "SUB", false, 5, None),
                (
                    1,
                    Via::Menuconfig,
                    "BUS",
                    false,
                    1,
                    Some("implied by OTHER")
                ),
                (0, Via::DependsOn, "ALT_A || ALT_B", false, 14, None),
                (
                    1,
                    Via::Needs,
                    "ALT_A",
                    false,
                    26,
                    Some("nothing selects it")
                ),
                (
                    1,
                    Via::Needs,
                    "ALT_B",
                    false,
                    29,
                    Some("nothing selects it")
                ),
            ]
        );
        assert_eq!(chain[2].value, Some(Value::NotSet { line: 2 }));
        // Outer menus first; of the alternatives only the first that can be set.
        assert_eq!(index.to_set(&doc, &chain), ["BUS", "ALT_B", "SUB"]);
    }

    /// The index of a build whose `sources.txt` lists the Kconfig files of `files` (path, text with
    /// `@` for the directory holding them), sorted as Zephyr writes it, and whose `.config` is
    /// `config`. The Zephyr base is given through a symbolic link to that directory, on Unix.
    fn index_of(name: &str, files: &[(&str, &str)], config: &str) -> Index {
        let dir = std::env::temp_dir().join(format!("{}-{name}-{}", crate::NAME, process::id()));
        let real = dir.join("real");
        fs::create_dir_all(real.join("build/Kconfig")).unwrap();
        let real = dunce::canonicalize(real).unwrap();
        let mut list = Vec::new();
        for (f, text) in files {
            let path = real.join(f);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text.replace('@', &real.display().to_string())).unwrap();
            if path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("Kconfig")
            {
                list.push(path.display().to_string());
            }
        }
        list.sort();
        let build = real.join("build");
        fs::create_dir_all(build.join("zephyr/kconfig")).unwrap();
        fs::write(build.join("zephyr/kconfig/sources.txt"), list.join("\n")).unwrap();
        fs::write(build.join("zephyr/.config"), config).unwrap();
        fs::write(build.join("Kconfig/Kconfig.dts"), "").unwrap();
        #[cfg(unix)]
        let base = dir.join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &base).unwrap();
        #[cfg(not(unix))]
        let base = real.clone();
        let index = Index::new(&build, &base, None).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        index
    }

    /// A sourced file gets the conditions and variables of the files reading it, whatever the
    /// order of `sources.txt`: through a module directory, a file of the build and a symbolic
    /// link to the Zephyr base. A shared file takes the reader this build has, and its driver is
    /// built where a reader's CMake file says.
    #[test]
    fn sourced_files_get_their_readers() {
        let index = index_of(
            "sourced",
            &[
                ("a/Kconfig.sub", "config SUB_$(N)\n\tbool \"x\"\n"),
                (
                    "z/Kconfig",
                    "N = 3\nif OUTER\nsource \"a/Kconfig.sub\"\nendif\n\
                     if M_ON\nosource \"$(ZEPHYR_M_MODULE_DIR)/Kconfig\"\nendif\n",
                ),
                ("mod/Kconfig", "config MOD_DRV\n\tbool \"m\"\n"),
                ("mod2/Kconfig", "config MOD2\n\tbool \"m2\"\n"),
                (
                    "build/Kconfig/kconfig_module_dirs.env",
                    "ZEPHYR_M_MODULE_DIR=@/mod\n",
                ),
                (
                    "build/Kconfig/Kconfig.modules",
                    "if MODS\nosource \"@/mod2/Kconfig\"\nendif\n",
                ),
                (
                    "common/Kconfig.nbu",
                    "config NBU\n\tbool\n\tdepends on DT_HAS_VND_NBU_ENABLED\n",
                ),
                (
                    "soc/a/Kconfig",
                    "if SOC_A\nrsource \"../../common/Kconfig.nbu\"\nendif\n",
                ),
                (
                    "soc/x/y/Kconfig",
                    "if SOC_Y\nrsource \"../../../common/Kconfig.nbu\"\nendif\n",
                ),
                (
                    "soc/x/CMakeLists.txt",
                    "zephyr_sources_ifdef(CONFIG_NBU nbu.c)\n",
                ),
            ],
            "CONFIG_SOC_Y=y\n",
        );
        let attrs = |n: &str| {
            let d = index
                .defs
                .get(n)
                .unwrap_or_else(|| panic!("{n}: {:?}", index.defs.keys()));
            d.attrs.iter().map(|a| a.text.clone()).collect::<Vec<_>>()
        };
        assert_eq!(attrs("SUB_3"), ["if OUTER"]);
        assert_eq!(attrs("MOD_DRV"), ["if M_ON"]);
        assert_eq!(attrs("MOD2"), ["if MODS"]);
        assert_eq!(
            attrs("NBU"),
            ["if SOC_Y", "depends on DT_HAS_VND_NBU_ENABLED"]
        );
        assert!(index.users["DT_HAS_VND_NBU_ENABLED"][0].builds);
    }

    /// A driver without a prompt waits for a symbol of its `default`, and a driver waits for a
    /// symbol its condition needs off.
    #[test]
    fn driver_off_by_default_or_by_a_symbol_on() {
        let index = index_of(
            "default",
            &[
                (
                    "drivers/Kconfig",
                    "config BT\n\tbool \"Bluetooth\"\n\n\
                     config NBU\n\tbool\n\tdefault y if BT || RADIO\n\
                     \tdepends on DT_HAS_VND_NBU_ENABLED\n\n\
                     config LOCK\n\tbool \"Lock\"\n\n\
                     config AES\n\tbool \"AES\"\n\tdepends on DT_HAS_VND_AES_ENABLED && !LOCK\n",
                ),
                (
                    "drivers/CMakeLists.txt",
                    "zephyr_sources_ifdef(CONFIG_NBU nbu.c)\nzephyr_sources_ifdef(CONFIG_AES aes.c)\n",
                ),
            ],
            "CONFIG_DT_HAS_VND_NBU_ENABLED=y\nCONFIG_DT_HAS_VND_AES_ENABLED=y\n\
             # CONFIG_BT is not set\nCONFIG_LOCK=y\n",
        );
        let doc = source::parse(
            "/ { n: n { compatible = \"vnd,nbu\"; }; a: a { compatible = \"vnd,aes\"; }; };\n",
        );
        let why = |label: &str| {
            let r = index.report(&doc, doc.find_label(label).unwrap());
            r.why.iter().map(Why::to_string).collect::<Vec<_>>()
        };
        assert_eq!(
            why("n"),
            ["NBU is not in .config: it needs BT (not set, .config:3)"]
        );
        let r = index.report(&doc, doc.find_label("n").unwrap());
        let (s, _) = r.links[0].drivers().next().unwrap();
        let chain = index.chain(&doc, s, "DT_HAS_VND_NBU_ENABLED");
        assert_eq!(index.to_set(&doc, &chain), ["BT"]);
        assert_eq!(
            why("a"),
            ["AES is not in .config: it needs LOCK off (=y, .config:4)"]
        );
    }

    /// Without `sources.txt`, the Kconfig files of a build inside an app reached through a
    /// symbolic link are not indexed.
    #[test]
    #[cfg(unix)]
    fn linked_app_skips_its_build() {
        let dir = std::env::temp_dir().join(format!("{}-app-{}", crate::NAME, process::id()));
        let real = dir.join("real");
        fs::create_dir_all(real.join("build/zephyr")).unwrap();
        fs::create_dir_all(real.join("build/Kconfig")).unwrap();
        fs::write(real.join("Kconfig"), "config APP\n\tbool \"App\"\n").unwrap();
        fs::write(
            real.join("build/Kconfig/Kconfig.dts"),
            "config GEN\n\tbool\n",
        )
        .unwrap();
        fs::write(real.join("build/zephyr/.config"), "").unwrap();
        let app = dir.join("link");
        std::os::unix::fs::symlink(&real, &app).unwrap();
        let index = Index::new(&app.join("build"), &dir.join("none"), Some(&app)).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert!(index.defs.contains_key("APP"));
        assert!(!index.defs.contains_key("GEN"));
    }

    /// A condition that only fails while two symbols are on names both.
    #[test]
    fn driver_off_by_two_symbols_on() {
        let index = index_of(
            "locks",
            &[
                (
                    "drivers/Kconfig",
                    "config LOCK\n\tbool \"Lock\"\n\n\
                     config LOCK2\n\tbool \"Lock 2\"\n\n\
                     config AES\n\tbool \"AES\"\n\
                     \tdepends on DT_HAS_VND_AES_ENABLED && !LOCK && !LOCK2\n\n\
                     config SHA\n\tbool \"SHA\"\n\tdepends on DT_HAS_VND_SHA_ENABLED && !(LOCK || LOCK2)\n",
                ),
                (
                    "drivers/CMakeLists.txt",
                    "zephyr_sources_ifdef(CONFIG_AES aes.c)\nzephyr_sources_ifdef(CONFIG_SHA sha.c)\n",
                ),
            ],
            "CONFIG_DT_HAS_VND_AES_ENABLED=y\nCONFIG_DT_HAS_VND_SHA_ENABLED=y\n\
             CONFIG_LOCK=y\nCONFIG_LOCK2=y\n",
        );
        let doc = source::parse(
            "/ { a: a { compatible = \"vnd,aes\"; }; s: s { compatible = \"vnd,sha\"; }; };\n",
        );
        let why = |label: &str| {
            let r = index.report(&doc, doc.find_label(label).unwrap());
            r.why.iter().map(Why::to_string).collect::<Vec<_>>()
        };
        assert_eq!(
            why("a"),
            ["AES is not in .config: it needs LOCK off (=y, .config:3), LOCK2 off (=y, .config:4)"]
        );
        assert_eq!(
            why("s"),
            ["SHA is not in .config: it needs LOCK off (=y, .config:3), LOCK2 off (=y, .config:4)"]
        );
    }

    /// A condition that needs a symbol that is off and one that is on turned off names both.
    #[test]
    fn driver_off_by_symbol_on_and_symbol_off() {
        let index = index_of(
            "lock-and-b",
            &[
                (
                    "drivers/Kconfig",
                    "config LOCK\n\tbool \"Lock\"\n\n\
                     config B\n\tbool \"B\"\n\n\
                     config AES\n\tbool \"AES\"\n\
                     \tdepends on DT_HAS_VND_AES_ENABLED && !LOCK && B\n",
                ),
                (
                    "drivers/CMakeLists.txt",
                    "zephyr_sources_ifdef(CONFIG_AES aes.c)\n",
                ),
            ],
            "CONFIG_DT_HAS_VND_AES_ENABLED=y\nCONFIG_LOCK=y\n# CONFIG_B is not set\n",
        );
        let doc = source::parse("/ { a: a { compatible = \"vnd,aes\"; }; };\n");
        let r = index.report(&doc, doc.find_label("a").unwrap());
        let why: Vec<String> = r.why.iter().map(Why::to_string).collect();
        assert_eq!(
            why,
            ["AES is not in .config: it needs LOCK off (=y, .config:2), B (not set, .config:3)"]
        );
    }

    /// A failing condition names only the symbols of its smallest fixes, on and off alike.
    #[test]
    fn driver_off_names_the_fewest_flips() {
        let index = index_of(
            "fewest-flips",
            &[
                (
                    "drivers/Kconfig",
                    "config LOCK\n\tbool \"Lock\"\n\n\
                     config LOCK2\n\tbool \"Lock 2\"\n\n\
                     config LOCK3\n\tbool \"Lock 3\"\n\n\
                     config P\n\tbool \"P\"\n\nconfig Q\n\tbool \"Q\"\n\nconfig R\n\tbool \"R\"\n\n\
                     config AES\n\tbool \"AES\"\n\
                     \tdepends on DT_HAS_VND_AES_ENABLED && !LOCK && !LOCK2\n\n\
                     config SHA\n\tbool \"SHA\"\n\
                     \tdepends on DT_HAS_VND_SHA_ENABLED && !LOCK && !LOCK3\n\n\
                     config RNG\n\tbool \"RNG\"\n\
                     \tdepends on DT_HAS_VND_RNG_ENABLED && (P || (Q && R))\n\n\
                     config MODE\n\tstring \"Mode\"\n\n\
                     config CMP\n\tbool \"CMP\"\n\
                     \tdepends on DT_HAS_VND_CMP_ENABLED && MODE = \"fast\"\n\n\
                     config BAR\n\tbool \"BAR\"\n\nconfig FOO\n\tbool \"FOO\"\n\n\
                     config BIG\n\tbool \"BIG\"\n\tdepends on DT_HAS_VND_BIG_ENABLED && \
                     !A1 && !A2 && !A3 && !A4 && !A5 && !A6 && !A7 && BAR\n\n\
                     config MIX\n\tbool \"MIX\"\n\
                     \tdepends on DT_HAS_VND_MIX_ENABLED && BAR && FOO = n\n",
                ),
                (
                    "drivers/CMakeLists.txt",
                    "zephyr_sources_ifdef(CONFIG_AES aes.c)\nzephyr_sources_ifdef(CONFIG_SHA sha.c)\n\
                     zephyr_sources_ifdef(CONFIG_RNG rng.c)\nzephyr_sources_ifdef(CONFIG_CMP cmp.c)\n\
                     zephyr_sources_ifdef(CONFIG_BIG big.c)\nzephyr_sources_ifdef(CONFIG_MIX mix.c)\n",
                ),
            ],
            "CONFIG_DT_HAS_VND_AES_ENABLED=y\nCONFIG_DT_HAS_VND_SHA_ENABLED=y\n\
             CONFIG_DT_HAS_VND_RNG_ENABLED=y\nCONFIG_LOCK=y\n# CONFIG_LOCK2 is not set\n\
             # CONFIG_P is not set\nCONFIG_Q=y\n# CONFIG_R is not set\n\
             CONFIG_DT_HAS_VND_CMP_ENABLED=y\nCONFIG_MODE=\"slow\"\n\
             CONFIG_DT_HAS_VND_BIG_ENABLED=y\nCONFIG_DT_HAS_VND_MIX_ENABLED=y\n\
             # CONFIG_BAR is not set\nCONFIG_FOO=y\n",
        );
        let doc = source::parse(
            "/ { a: a { compatible = \"vnd,aes\"; }; s: s { compatible = \"vnd,sha\"; };\n\
             r: r { compatible = \"vnd,rng\"; }; m: m { compatible = \"vnd,cmp\"; };\n\
             b: b { compatible = \"vnd,big\"; }; x: x { compatible = \"vnd,mix\"; }; };\n",
        );
        let why = |label: &str| {
            let r = index.report(&doc, doc.find_label(label).unwrap());
            r.why.iter().map(Why::to_string).collect::<Vec<_>>()
        };
        assert_eq!(
            why("a"),
            ["AES is not in .config: it needs LOCK off (=y, .config:4)"]
        );
        assert_eq!(
            why("s"),
            ["SHA is not in .config: it needs LOCK off (=y, .config:4)"]
        );
        assert_eq!(
            why("r"),
            ["RNG is not in .config: it needs P (not set, .config:6), R (not set, .config:8)"]
        );
        assert_eq!(
            why("m"),
            ["CMP is not in .config: it needs MODE (=\"slow\", .config:10)"]
        );
        // BAR, past the bound of 8, is still named.
        assert_eq!(
            why("b"),
            ["BIG is not in .config: it needs BAR (not set, .config:13)"]
        );
        // BAR is named next to FOO, whose comparison no flip makes true.
        assert_eq!(
            why("x"),
            ["MIX is not in .config: it needs BAR (not set, .config:13), FOO off (=y, .config:14)"]
        );
    }

    /// spi1 is disabled and spi3 okay on the TSC build, and SPI is not set: both get the chain of
    /// SPI_STM32 down to the SPI menu. I2C_STM32_V2, inside I2C_STM32, goes with it.
    #[test]
    fn chain_on_the_tsc_build() {
        let Some((ws, build)) = crate::build_in("tsc") else {
            return;
        };
        let index = Index::new(&build, &ws.join("zephyr"), None).unwrap();
        let doc = source::parse(&fs::read_to_string(build.join("zephyr/zephyr.dts")).unwrap());
        let off = |label: &str| {
            let r = index.report(&doc, doc.find_label(label).unwrap());
            (r.why.into_iter())
                .filter_map(|w| match w {
                    Why::DriverOff { name, .. } => Some(name),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(off("i2c1"), ["I2C_STM32"]);
        for label in ["spi1", "spi3"] {
            assert_eq!(off(label), ["SPI_STM32"], "{label}");
            let r = index.report(&doc, doc.find_label(label).unwrap());
            let l = (r.links.iter())
                .find(|l| l.dt_has == "DT_HAS_ST_STM32_SPI_ENABLED")
                .unwrap();
            let (s, _) = l.drivers().next().unwrap();
            let chain = index.chain(&doc, s, &l.dt_has);
            let got: Vec<_> = (chain.iter())
                .map(|s| (s.via, s.cond.as_str(), s.holds, s.why.as_deref()))
                .collect();
            assert_eq!(
                got,
                [
                    (Via::DependsOn, l.dt_has.as_str(), true, None),
                    (Via::Menuconfig, "SPI", false, Some("nothing selects it")),
                ]
            );
            let spi = &chain[1];
            assert!(
                spi.file.ends_with("drivers/spi/Kconfig") && spi.line == 9,
                "{spi:?}"
            );
            assert!(matches!(spi.value, Some(Value::NotSet { .. })), "{spi:?}");
            assert_eq!(index.to_set(&doc, &chain), ["SPI"]);
        }
    }

    /// `zephyr/modules/Kconfig` reads every module glue file inside `if 0` for reference; the live
    /// route to hal_nordic's Kconfig passes no condition.
    #[test]
    fn no_dead_if_0_condition() {
        let Some((ws, build)) = crate::big_build("nrf54h20dk-all") else {
            return;
        };
        let index = Index::new(&build, &ws.join("zephyr"), None).unwrap();
        let doc = source::parse(&fs::read_to_string(build.join("zephyr/zephyr.dts")).unwrap());
        let report = index.report(&doc, doc.find_label("cpusec_cpuapp_ipc").unwrap());
        let (sym, value) = (report.links.iter().flat_map(|l| &l.symbols))
            .find(|(s, _)| s.name == "IRONSIDE_SE_CALL_ZEPHYR")
            .unwrap();
        assert!(value.is_y());
        let texts: Vec<&str> = sym.attrs.iter().map(|a| a.text.as_str()).collect();
        assert!(!texts.contains(&"if 0"), "{texts:?}");
        assert!(texts.contains(&"if IRONSIDE_SE_CALL"), "{texts:?}");
    }

    #[test]
    fn line_scanner() {
        let dead = "if 0\nconfig DEAD\n\tdepends on DT_HAS_VND_X_ENABLED\nendif\n";
        let commented = "config A\n\tbool \"A # 1\"\n\tdepends on B # for k_sem\n";
        let a = &scan(commented, Path::new("Kconfig")).0[0];
        assert_eq!(
            (a.prompt.as_deref(), a.attrs[0].text.as_str()),
            (Some("A # 1"), "depends on B")
        );
        let a = config("CONFIG_A=y\n");
        assert_eq!(counts("config A # one\n\tdefault y\n", &a), [true; 2]);
        assert!(scan(dead, Path::new("Kconfig")).0.is_empty());
        let (syms, sourced) = scan(FIXTURE, Path::new("Kconfig.foo"));
        let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["FOO_DRV", "FOO_OPT", "BAZ", "QUX", "IN_MENU"]);
        let texts = |a: &[Attr]| a.iter().map(|a| a.text.clone()).collect::<Vec<_>>();
        // The menu's `depends on` holds for the file sourced inside it and the entry after it.
        let (path, relative, conds, vars) = &sourced[0];
        assert_eq!(vars, &Vars::from([("n".into(), "3".into())]));
        assert_eq!((path.as_str(), *relative), ("Kconfig.x", true));
        assert_eq!(texts(conds), ["depends on BUS", "if BUS_X"]);
        assert_eq!(
            texts(&syms[4].attrs),
            ["depends on BUS", "depends on DT_HAS_VND_X_ENABLED"]
        );
        let foo = &syms[0];
        assert_eq!((foo.line, foo.prompt.as_deref()), (1, Some("Foo driver")));
        let attrs: Vec<(usize, &str)> = foo
            .attrs
            .iter()
            .map(|a| (a.line, a.text.as_str()))
            .collect();
        assert_eq!(
            attrs,
            [
                (3, "default y"),
                (4, "depends on DT_HAS_VND_FOO_ENABLED && SERIAL"),
                (6, "select BAR if DT_HAS_VND_DMA_ENABLED"),
            ]
        );
        let baz: Vec<&str> = syms[2].attrs.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(baz, ["if DT_HAS_VND_BAZ_ENABLED", "def_bool y"]);
        assert_eq!(syms[3].attrs[0].text, "default y if DT_HAS_VND_QUX_ENABLED");
    }

    #[test]
    fn conditions() {
        let on = |n: &str| match n {
            "A" | "B" => "y".to_string(),
            "ARCH" => "arm".into(),
            _ if n.starts_with('$') => "y".into(),
            _ => "n".into(),
        };
        for (cond, holds_) in [
            ("A && B", true),
            ("A && C", false),
            ("C || (A && !C)", true),
            ("ARCH = \"arm\" && $(dt_compat_enabled,x)", true),
            ("ARCH != \"arm\"", false),
            ("!(A || C)", false),
        ] {
            assert_eq!(holds(cond, &on), holds_, "{cond}");
        }
        assert_eq!(symbols("A && (B || !y) && $(f,C)"), ["A", "B"]);
        let words: Vec<&str> = dt_has("DT_HAS_ENABLED || DT_HAS_X_ENABLED").collect();
        assert_eq!(words, ["DT_HAS_X_ENABLED"]);
    }

    #[test]
    fn dt_function_lines() {
        let vars: HashMap<String, String> = [
            "DT_CHOSEN_Z_CONSOLE := zephyr,console",
            "DT_ICLK_PATH := $(dt_nodelabel_path,iclk)",
        ]
        .into_iter()
        .filter_map(var)
        .collect();
        assert_eq!(
            dt_keys(
                "depends on $(dt_chosen_has_compat,$(DT_CHOSEN_Z_CONSOLE),ns16550)",
                &vars
            ),
            ["chosen:zephyr,console", "compat:ns16550"]
        );
        let keys = dt_keys(
            "default $(dt_node_int_prop_int,$(DT_ICLK_PATH),clock-frequency)",
            &vars,
        );
        assert!(keys.contains(&"label:iclk".to_string()), "{keys:?}");
        assert_eq!(
            dt_keys(
                "if $(dt_alias_enabled,led0) && $(dt_compat_enabled,vnd,x)",
                &vars
            ),
            ["alias:led0", "compat:vnd"]
        );

        let config = config("CONFIG_ARCH=\"arm\"\nCONFIG_UART=y\n");
        let text = "X := $(dt_nodelabel_path,a)\nconfig ARCH\n\tdefault \"x86\"\nconfig X86_ONLY\n\tdepends on $(dt_nodelabel_enabled,a)\nconfig UART\n\tdefault y\n";
        assert_eq!(
            counts(text, &config),
            [true, true, true, false, false, true, true]
        );
        assert_eq!(
            counts("config X86_ONLY\n\tbool\nif $(dt_x)\nendif\n", &config),
            [false; 4]
        );
        // Another SoC's defconfig sets a symbol this build has, inside its own `if`.
        let text =
            "if SOC_OTHER\nconfigdefault UART\n\tdefault y if $(dt_nodelabel_enabled,a)\nendif\n";
        assert_eq!(counts(text, &config), [false; 4]);
    }

    #[test]
    fn config_lines() {
        let c = config("# comment\nCONFIG_A=y\n# CONFIG_B is not set\nCONFIG_C=\"x\"\n");
        assert!(c["A"].is_y());
        assert_eq!(c["B"], Value::NotSet { line: 3 });
        assert_eq!(
            c["C"],
            Value::Set {
                line: 4,
                value: "\"x\"".into()
            }
        );
    }

    #[test]
    fn mp135_build() {
        let Some((ws, build)) = crate::build_in("zephyr/build") else {
            return;
        };
        let (build, base) = (build.as_path(), &ws.join("zephyr"));
        if !build.join("zephyr/.config").exists() {
            eprintln!("skipped: no build at {}", build.display());
            return;
        }
        let start = Instant::now();
        let index = Index::new(build, base, None).unwrap();
        eprintln!("kconfig index: {:?}", start.elapsed());
        let doc = source::parse(&fs::read_to_string(build.join("zephyr/zephyr.dts")).unwrap());

        let r = index.report(&doc, doc.find_label("uart4").unwrap());
        let l = &r.links[0];
        assert_eq!(l.dt_has, "DT_HAS_ST_STM32_UART_ENABLED");
        assert!(l.enabled && l.generated && l.value.is_y(), "{l:#?}");
        let (s, v) = l
            .symbols
            .iter()
            .find(|(s, _)| s.name == "UART_STM32")
            .unwrap();
        assert!(s.file.ends_with("drivers/serial/Kconfig.stm32"), "{s:?}");
        assert_eq!(s.line, 6);
        assert!(v.is_y());
        assert!(matches!(v, Value::Set { line, .. } if *line > 0));
        assert!(r.why.is_empty(), "{:?}", r.why);

        let r = index.report(&doc, doc.find_label("uart7").unwrap());
        assert!(r.links[0].enabled);
        let Why::Disabled {
            status,
            origin,
            others,
        } = &r.why[0]
        else {
            panic!("{:?}", r.why)
        };
        assert_eq!(status, "disabled");
        assert!(
            origin.as_ref().unwrap().file.ends_with("stm32mp13.dtsi"),
            "{origin:?}"
        );
        assert!(others.contains(&"uart4".to_string()), "{others:?}");
        assert_eq!(r.why.len(), 1, "{:?}", r.why);

        // fdcan1 and fdcan2 are both disabled: no okay node has st,stm32h7-fdcan.
        let r = index.report(&doc, doc.find_label("fdcan1").unwrap());
        let l = &r.links[0];
        assert_eq!(l.dt_has, "DT_HAS_ST_STM32H7_FDCAN_ENABLED");
        assert!(
            l.generated && !l.enabled && l.value == Value::Absent,
            "{l:#?}"
        );
        assert!(
            l.symbols
                .iter()
                .any(|(s, v)| s.name == "CAN_STM32H7_FDCAN" && *v == Value::Absent)
        );
        assert_eq!(
            r.why[1],
            Why::NoOkayNode {
                compat: "st,stm32h7-fdcan".into(),
                dt_has: l.dt_has.clone()
            }
        );

        // spi5 is okay, but its driver sits in `if SPI` and the sample leaves SPI off.
        let r = index.report(&doc, doc.find_label("spi5").unwrap());
        let off = r.why.iter().find_map(|w| match w {
            Why::DriverOff { name, unmet, .. } if name == "SPI_STM32" => Some(unmet),
            _ => None,
        });
        let off = off.unwrap_or_else(|| panic!("{:#?}", r.why));
        assert!(
            off.iter()
                .any(|u| u.to_string().starts_with("SPI (not set")),
            "{off:?}"
        );

        // fixed-clock is read by many SoCs' Kconfig; none of theirs is shown, nor a reason.
        let r = index.report(&doc, doc.find_path("/clocks/clk-hse").unwrap());
        let names: Vec<&str> = r.links[0]
            .symbols
            .iter()
            .map(|(s, _)| s.name.as_str())
            .collect();
        assert!(
            !names
                .iter()
                .any(|n| n.contains("INFINEON") || n.starts_with("SOC_")),
            "{names:?}"
        );
        assert!(r.why.is_empty(), "{:?}", r.why);
    }

    /// The `$(dt_*)` tests decided on a tree, in words; a value or a nested call is not decided.
    #[test]
    fn devicetree_tests() {
        let doc = source::parse(
            "/ { aliases { led0 = \"/l\"; };\n\
             l: l { compatible = \"vnd,x\"; timer; };\n\
             m: m { compatible = \"vnd,x\"; status = \"disabled\"; }; };\n",
        );
        let vars = Vars::from([("DT_COMPAT_VND_X".into(), "vnd,x".into())]);
        for (call, want) in [
            (
                "$(dt_compat_enabled,$(DT_COMPAT_VND_X))",
                Some((true, "an okay vnd,x node")),
            ),
            (
                "$(dt_compat_any_has_prop,$(DT_COMPAT_VND_X),reg)",
                Some((false, "no okay vnd,x node has reg")),
            ),
            (
                "$(dt_nodelabel_bool_prop,l,timer,True)",
                Some((true, "l has timer")),
            ),
            ("$(dt_nodelabel_enabled,m)", Some((false, "m is not okay"))),
            ("$(dt_alias_enabled,led0)", Some((true, "led0 is okay"))),
            ("$(dt_node_int_prop_int,/l,reg)", None),
            ("$(dt_node_has_prop,$(dt_nodelabel_path,l),timer)", None),
        ] {
            let got = test(&doc, call, &vars);
            let got = got.as_ref().map(|(b, w)| (*b, w.as_str()));
            assert_eq!(got, want, "{call}");
        }
    }

    /// The symbols the devicetree switches for a node: per instance on the nRF54H20, a property
    /// no node sets on the MP135; not a select that holds, nor another UART's instance.
    #[test]
    fn switches_on_real_builds() {
        let switches = |build: &Path, base: &Path, label: &str| {
            let index = Index::new(build, base, None).unwrap();
            let dts = fs::read_to_string(build.join("zephyr/zephyr.dts")).unwrap();
            let doc = source::parse(&dts);
            let n = doc.find_label(label).unwrap();
            let r = index.report(&doc, n);
            let s = index.switches(&doc, n, &r);
            s.into_iter()
                .map(|s| (s.name, s.why))
                .collect::<HashMap<_, _>>()
        };
        if let Some((ws, build)) = crate::big_build("nrf54h20dk-all") {
            let s = switches(&build, &ws.join("zephyr"), "uart136");
            let okay = "uart136 is an okay nordic,nrf-uarte";
            assert_eq!(s["HAS_HW_NRF_UARTE136"], okay);
            let each = "per-instance options for uart136";
            assert_eq!(s["UART_136_INTERRUPT_DRIVEN"], each);
            assert_eq!(s["UARTE_NRFX_UARTE_HAS_DMAEND"], "needs UART_ASYNC_API");
            assert!(!s.contains_key("HAS_HW_NRF_UARTE135"), "{s:?}");
        }
        if let Some((ws, build)) = crate::build_in("zephyr/build") {
            let s = switches(&build, &ws.join("zephyr"), "uart4");
            let why = "no okay st,stm32-uart node has st,sw-rts-gpios";
            assert_eq!(s["UART_STM32_ABNORMAL_RTS_ERRATUM_WORKAROUND"], why);
            // A DMA node is okay, so SERIAL_SUPPORT_ASYNC is selected as it should be.
            assert!(!s.contains_key("SERIAL_SUPPORT_ASYNC"), "{s:?}");
        }
    }
}
