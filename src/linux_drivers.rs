//! Which kernel driver takes a node: the source file whose match table holds one of its
//! compatibles, the Makefile lines and Kconfig symbol that build it, the symbol's `.config` value,
//! and whether the build compiled it, into a module or into the kernel.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result};
use regex::Regex;
use serde::Serialize;

use crate::kconfig::Value;

/// An `of_device_id` table definition: its name, up to the `{` that opens it.
static TABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"of_device_id\s+(?:__\w+\s+)*(\w+)\s*\[[^\]]*\][^=;{]*=\s*\{").unwrap()
});

/// A table a driver registers: `.of_match_table = [of_match_ptr(]name`,
/// `MODULE_DEVICE_TABLE(of, name)`, or an argument of a `*_DRIVER(...)` macro such as
/// `DEFINE_SCMI_TRANSPORT_DRIVER`, which sets `.of_match_table` from it.
static BOUND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:of_match_table\s*=\s*(?:of_match_ptr\s*\(\s*)?|MODULE_DEVICE_TABLE\s*\(\s*of\s*,\s*)(\w+)|\b[A-Z][A-Z0-9_]*_DRIVER\s*\(([^;]*)\)",
    )
    .unwrap()
});

static COMPATIBLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\.compatible\s*=\s*"([^"]+)""#).unwrap());

/// A `*_DECLARE*(name, "compat", ...)` macro such as `IRQCHIP_DECLARE`, `CLK_OF_DECLARE_DRIVER` or
/// `OF_EARLYCON_DECLARE`, which core code matches before any driver probes, or an
/// `IRQCHIP_MATCH("compat", fn)` entry of an `IRQCHIP_PLATFORM_DRIVER` table.
static DECLARE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"\b([A-Z][A-Z0-9_]*_DECLARE[A-Z0-9_]*\s*\(\s*\w+\s*,|IRQCHIP_MATCH\s*\()\s*"([^"]+)""#,
    )
    .unwrap()
});

/// An `amba_id` table definition: its name, up to the `{` that opens it.
static AMBA_TABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"amba_id\s+(?:__\w+\s+)*(\w+)\s*\[[^\]]*\][^=;{]*=\s*\{").unwrap()
});

/// One `{ .id = 0x…, .mask = 0x…, … }` entry of an `amba_id` table, with literal numbers.
static AMBA_ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{[^{}]*?\.id\s*=\s*0x([0-9a-fA-F]+)[^{}]*?\.mask\s*=\s*0x([0-9a-fA-F]+)[^{}]*\}")
        .unwrap()
});

/// An entry of an `amba_id` table written through a macro that takes the id first, such as
/// CoreSight's `CS_AMBA_ID(0x000bb956)`. The macro's mask is not read, so the id must match whole.
static AMBA_MACRO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[A-Z_][A-Z0-9_]*\s*\(\s*0x([0-9a-fA-F]+)").unwrap());

/// The compiled sources of a kernel build, read once and reused for every node.
#[derive(Debug, Default)]
pub struct Index {
    build: PathBuf,
    source: PathBuf,
    /// The build's `ARCH`: the other architectures' code is not searched.
    arch: Option<String>,
    /// Compatible to the compiled match-table entries that hold it, by source and line.
    tables: HashMap<String, Vec<Entry>>,
    /// The `amba_id` entries, by source and line, with their id and mask.
    amba: Vec<(u32, u32, Entry)>,
    /// Object (relative to the build) to the module object it is linked into, from the `*.mod`
    /// lists.
    modules: HashMap<PathBuf, PathBuf>,
    /// `.config` values by name without `CONFIG_`.
    config: HashMap<String, Value>,
    /// The build compiled C sources: one that only ran `make dtbs` did not, so whether it would
    /// build a driver is not known.
    pub compiled: bool,
}

/// A match-table entry: the source, the compatible's 1-based line and the object built from it.
#[derive(Debug, Clone)]
struct Entry {
    source: PathBuf,
    line: usize,
    via: String,
    object: PathBuf,
    /// The id of an `amba_id` entry.
    amba: Option<u32>,
}

/// What a match-table entry matches: a compatible, or an AMBA peripheral id under a mask.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Compatible(String),
    Amba(u32, u32),
}

/// The drivers for one compatible of a node.
#[derive(Debug, Clone, Serialize)]
pub struct Match {
    pub compatible: String,
    pub drivers: Vec<Driver>,
}

/// One source file whose match table holds the compatible.
#[derive(Debug, Clone, Serialize)]
pub struct Driver {
    /// The source file, canonical, so `used_by` and `search` give one path for one file.
    pub source: PathBuf,
    /// The 1-based line of the compatible, or of the AMBA id, in the source.
    pub line: usize,
    /// The `of_device_id` table holding it, such as `stm32_match`, or the `*_DECLARE` macro.
    pub via: String,
    /// The object built from the source, relative to the build directory.
    pub object: PathBuf,
    /// The Makefile lines that build the object, nearest first: its own line, the composite
    /// object it is part of, then the lines adding its directory while those are unconditional.
    pub gates: Vec<Gate>,
    /// The Kconfig symbol that decides whether the object is built and how.
    pub symbol: Symbol,
    /// The symbol's `.config` value; `None` without a symbol.
    pub value: Option<Value>,
    /// The build compiled the object: its `.cmd` file exists and its symbol is not switched off.
    pub compiled: bool,
    /// The module (`.ko`, relative to the build) the object is linked into; `None` when it is
    /// built in or not compiled.
    pub module: Option<PathBuf>,
    /// The id of the `amba_id` entry that matches the device, for a driver of an AMBA device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amba_id: Option<u32>,
}

/// What [`Index::search`] finds in the whole source tree.
#[derive(Debug, Clone, Default)]
pub struct Searched {
    /// The drivers of each compatible, compiled or not, in the order asked.
    pub matches: Vec<Match>,
    /// The drivers of each AMBA peripheral id asked, compiled or not.
    pub amba: Vec<(u32, Vec<Driver>)>,
    /// The lines that name a compatible in quotes outside a match table, by source and line.
    pub named: Vec<Named>,
}

/// A line of C that names a compatible in quotes, outside any match table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Named {
    pub source: PathBuf,
    pub line: usize,
    pub compatible: String,
}

/// One Makefile line naming the object, its composite or its directory.
#[derive(Debug, Clone, Serialize)]
pub struct Gate {
    pub file: PathBuf,
    /// 1-based; the first line of a line continued with `\`.
    pub line: usize,
    /// The variable assigned, such as `obj-$(CONFIG_SERIAL_STM32)` or `caam_jr-y`.
    pub var: String,
    pub cond: Cond,
    /// The line as written, continuations joined and whitespace squashed.
    pub text: String,
}

/// The condition in a Makefile variable name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "symbol", rename_all = "snake_case")]
pub enum Cond {
    /// `-y`, `-m` or `-objs` outside any `ifdef`/`ifeq` block.
    Always,
    /// `-$(CONFIG_X)`: the symbol without `CONFIG_`.
    Config(String),
    /// Anything else: a `-y` line inside a conditional block, or a computed name.
    Other,
}

/// What decides whether a driver is built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum Symbol {
    /// The symbol without `CONFIG_`.
    Config(String),
    /// Every line up to a top-level directory is unconditional: built whenever the kernel is.
    Always,
    /// No Makefile line names the object, or one does with a condition dtective does not read.
    Unknown,
}

impl Index {
    /// Reads the `.cmd` files and `*.mod` lists of the kernel build in `build`, the match tables
    /// of the sources they name and `build`'s `.config`; `source` is the kernel source tree.
    pub fn new(build: &Path, source: &Path) -> Result<Index> {
        let path = build.join(".config");
        let text = fs::read_to_string(&path)
            .with_context(|| format!("reading {}", crate::slashed(&path)))?;
        let mut index = Index {
            build: build.to_owned(),
            source: dunce::canonicalize(source).unwrap_or_else(|_| source.to_owned()),
            arch: crate::kernel::at(build).map(|k| k.arch),
            config: crate::kconfig::config(&text),
            ..Index::default()
        };
        let mut objects = Vec::new();
        for entry in walkdir::WalkDir::new(build).into_iter().flatten() {
            let name = entry.file_name().to_string_lossy();
            if name.ends_with(".mod") {
                let module = entry.path().with_extension("ko");
                let module = module.strip_prefix(build).unwrap_or(&module).to_owned();
                for member in fs::read_to_string(entry.path()).unwrap_or_default().lines() {
                    index.modules.insert(member.into(), module.clone());
                }
            } else if name.starts_with('.')
                && name.ends_with(".o.cmd")
                && !name.ends_with(".mod.o.cmd")
                && let Some(pair) = cmd_source(entry.path(), build)
            {
                objects.push(pair);
            }
        }
        // `make dtbs` compiles only the host tools under `scripts/`.
        index.compiled = (objects.iter()).any(|(o, _): &(PathBuf, _)| !o.starts_with("scripts"));
        // Reading the sources takes most of the time, so it is spread over the cores.
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        let found: Vec<Vec<(Key, Entry)>> = std::thread::scope(|s| {
            let chunks = objects.chunks(objects.len().div_ceil(threads).max(1));
            let work = chunks.map(|chunk| {
                s.spawn(|| chunk.iter().flat_map(|(o, src)| entries(src, o)).collect())
            });
            work.collect::<Vec<_>>()
                .into_iter()
                .map(|t| t.join().unwrap())
                .collect()
        });
        for (key, entry) in found.into_iter().flatten() {
            match key {
                Key::Compatible(c) => index.tables.entry(c).or_default().push(entry),
                Key::Amba(id, mask) => index.amba.push((id, mask, entry)),
            }
        }
        for entries in index.tables.values_mut() {
            entries.sort_by(|a, b| (&a.source, a.line).cmp(&(&b.source, b.line)));
        }
        index
            .amba
            .sort_by(|a, b| (&a.2.source, a.2.line).cmp(&(&b.2.source, b.2.line)));
        Ok(index)
    }

    /// The compiled drivers of each compatible, in the node's order. The first [`Match`] with a
    /// driver is the one the kernel binds (see [`winner`]); the others are fallbacks.
    pub fn used_by(&self, compatibles: &[&str]) -> Vec<Match> {
        let entries = |c: &str| self.tables.get(c).cloned().unwrap_or_default();
        self.matches(compatibles, entries)
    }

    /// The index with the values of `config`, the text of another `.config` such as a live
    /// tree's /proc/config.gz, in place of the build's.
    pub fn with_config(self, config: &str) -> Index {
        let config = crate::kconfig::config(config);
        Index { config, ..self }
    }

    /// The lines of the Makefiles above `makefile` that enter its directory and those above it,
    /// nearest first, as `obj-$(CONFIG_X) += dir/`, each with whether it holds. Where several
    /// lines enter a directory, the first that holds counts.
    pub fn entered(&self, makefile: &Path) -> Vec<(Gate, bool)> {
        let rel = makefile.strip_prefix(&self.source).unwrap_or(makefile);
        let (mut dir, mut token) = (rel.parent().unwrap_or(Path::new("")), String::new());
        let mut out = Vec::new();
        while let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            let last = dir.file_name().unwrap_or_default().to_string_lossy();
            // Entered from a Makefile higher up, as `sub/dir/`.
            token = format!("{last}/{token}");
            let mut found = find(&self.source, parent, &token);
            dir = parent;
            if found.is_empty() {
                continue;
            }
            token.clear();
            let i = found.iter().position(|g| holds(g, &self.config));
            let g = found.swap_remove(i.unwrap_or(0));
            out.push((g, i.is_some()));
        }
        out
    }

    /// The compiled drivers whose `amba_id` table matches the peripheral id `periphid`, the first
    /// matching entry of each table, as the AMBA bus matches a device.
    pub fn amba(&self, periphid: u32) -> Vec<Driver> {
        self.amba_drivers(&self.amba, periphid)
    }

    fn amba_drivers(&self, all: &[(u32, u32, Entry)], periphid: u32) -> Vec<Driver> {
        let mut out: Vec<Driver> = Vec::new();
        for (_, _, e) in all.iter().filter(|(id, mask, _)| periphid & mask == *id) {
            if !out.iter().any(|d| d.via == e.via && d.object == e.object) {
                out.push(self.driver(e.clone()));
            }
        }
        out
    }

    /// Like [`Index::used_by`] and [`Index::amba`], but from every `.c` file of the source tree,
    /// compiled or not: to tell "a driver exists but is not built" from "no driver". Also the
    /// lines that name a compatible in quotes outside a match table. Slow, for one node at a time
    /// or for a whole tree at once.
    pub fn search(&self, compatibles: &[&str], periphids: &[u32]) -> Searched {
        let quoted = compatibles
            .iter()
            .map(|c| regex::escape(&format!("\"{c}\"")));
        let quoted = Regex::new(&quoted.collect::<Vec<_>>().join("|"))
            .ok()
            .filter(|_| !compatibles.is_empty());
        let mut sources = std::collections::BTreeSet::new();
        let mut named = Vec::new();
        for entry in self.walk() {
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str());
            if !matches!(ext, Some("c" | "h")) {
                continue;
            }
            let Ok(text) = fs::read_to_string(path) else {
                continue;
            };
            let amba = !periphids.is_empty() && text.contains("amba_id");
            let hit = quoted.as_ref().filter(|q| q.is_match(&text));
            if let Some(q) = hit {
                for (i, l) in text.lines().enumerate() {
                    named.extend(q.find_iter(l).map(|m| Named {
                        source: path.to_owned(),
                        line: i + 1,
                        compatible: m.as_str().trim_matches('"').to_owned(),
                    }));
                }
            }
            if hit.is_none() && !amba {
                continue;
            }
            if ext == Some("c") {
                sources.insert(path.to_owned());
                continue;
            }
            // A table in a header: the sources beside it that include it.
            let include = format!("#include \"{}\"", entry.file_name().to_string_lossy());
            let dir = path.parent().unwrap_or(Path::new(""));
            for c in fs::read_dir(dir).into_iter().flatten().flatten() {
                let c = c.path();
                if c.extension().is_some_and(|e| e == "c")
                    && fs::read_to_string(&c).is_ok_and(|t| t.contains(&include))
                {
                    sources.insert(c);
                }
            }
        }
        let mut found: HashMap<String, Vec<Entry>> = HashMap::new();
        let mut amba = Vec::new();
        for source in sources {
            let rel = source.strip_prefix(&self.source).unwrap_or(&source);
            for (key, entry) in entries(&source, &rel.with_extension("o")) {
                match key {
                    Key::Compatible(c) if compatibles.contains(&c.as_str()) => {
                        found.entry(c).or_default().push(entry)
                    }
                    Key::Amba(id, mask) => amba.push((id, mask, entry)),
                    _ => {}
                }
            }
        }
        for entries in found.values_mut() {
            entries.sort_by(|a, b| (&a.source, a.line).cmp(&(&b.source, b.line)));
            entries.dedup_by(|a, b| (&a.source, a.line) == (&b.source, b.line));
        }
        amba.sort_by(|a, b| (&a.2.source, a.2.line).cmp(&(&b.2.source, b.2.line)));
        amba.dedup_by(|a, b| (&a.2.source, a.2.line) == (&b.2.source, b.2.line));
        // A line of a match table is the driver's, not a mention.
        let real = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_owned());
        let tables: std::collections::HashSet<(PathBuf, usize)> = (found.values().flatten())
            .map(|e| (real(&e.source), e.line))
            .collect();
        named.retain(|n| !tables.contains(&(real(&n.source), n.line)));
        for n in &mut named {
            n.source = real(&n.source);
        }
        Searched {
            amba: (periphids.iter())
                .map(|&p| (p, self.amba_drivers(&amba, p)))
                .collect(),
            matches: self.matches(compatibles, |c| found.remove(c).unwrap_or_default()),
            named,
        }
    }

    /// The files of the source tree, without `.git`, the host tools of `scripts/` and `tools/`
    /// and the other architectures' `arch/` trees.
    pub(crate) fn walk(&self) -> impl Iterator<Item = walkdir::DirEntry> {
        let arch = self.source.join("arch");
        let host = [self.source.join("scripts"), self.source.join("tools")];
        let other = move |p: &Path| {
            let a = self.arch.as_deref();
            let arch = p.parent() == Some(&arch);
            host.iter().any(|h| p == h)
                || arch && a.is_some_and(|a| p.file_name() != Some(a.as_ref()))
        };
        walkdir::WalkDir::new(&self.source)
            .into_iter()
            .filter_entry(move |e| e.file_name() != ".git" && !other(e.path()))
            .flatten()
    }

    fn matches(
        &self,
        compatibles: &[&str],
        mut entries: impl FnMut(&str) -> Vec<Entry>,
    ) -> Vec<Match> {
        compatibles
            .iter()
            .map(|&c| Match {
                compatible: c.to_owned(),
                drivers: entries(c).into_iter().map(|e| self.driver(e)).collect(),
            })
            .collect()
    }

    fn driver(&self, e: Entry) -> Driver {
        let cmd = e.object.with_file_name(format!(
            ".{}.cmd",
            e.object.file_name().unwrap_or_default().to_string_lossy()
        ));
        let cmd = self.build.join(cmd).is_file();
        let (gates, symbol) = gates(&self.source, &e.object, &self.config, cmd);
        let value = match &symbol {
            Symbol::Config(name) => Some(self.config.get(name).cloned().unwrap_or(Value::Absent)),
            _ => None,
        };
        // The kernel leaves `.cmd` and `.mod` files behind when a symbol is switched off, so the
        // value has the last word.
        let set = |v: &str| matches!(&value, Some(Value::Set { value, .. }) if value == v);
        let compiled = cmd && !matches!(value, Some(Value::NotSet { .. } | Value::Absent));
        let module = (compiled && !set("y"))
            .then(|| self.modules.get(&e.object).cloned())
            .flatten();
        Driver {
            source: dunce::canonicalize(&e.source).unwrap_or(e.source),
            line: e.line,
            via: e.via,
            object: e.object,
            gates,
            symbol,
            value,
            compiled,
            module,
            amba_id: e.amba,
        }
    }
}

/// The index of the [`Match`] the kernel binds: the first compatible with a driver.
pub fn winner(matches: &[Match]) -> Option<usize> {
    matches.iter().position(|m| !m.drivers.is_empty())
}

/// The object and the source named by a `.<object>.cmd` file: its `source_<object> := <path>`
/// line, read without the long dependency list after it.
fn cmd_source(cmd: &Path, build: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut reader = BufReader::new(fs::File::open(cmd).ok()?);
    let mut line = String::new();
    while reader.read_line(&mut line).ok()? > 0 {
        if let Some((object, source)) = line
            .strip_prefix("source_")
            .and_then(|l| l.split_once(" := "))
        {
            let source = build.join(source.trim());
            return source
                .extension()
                .is_some_and(|e| e == "c")
                .then(|| (object.into(), source));
        }
        if line.starts_with("deps_") {
            return None;
        }
        line.clear();
    }
    None
}

/// The match-table entries of the C source `source`, built into `object`, by compatible or AMBA
/// id: from the source and from the headers it includes with `#include "…"` for tables it
/// registers but does not define.
fn entries(source: &Path, object: &Path) -> Vec<(Key, Entry)> {
    let Ok(text) = fs::read_to_string(source) else {
        return Vec::new();
    };
    let mut files = vec![(source.to_owned(), text)];
    let bound = |text: &str| -> Vec<String> {
        let mut names = Vec::new();
        for c in BOUND.captures_iter(text) {
            match (c.get(1), c.get(2)) {
                (Some(name), _) => names.push(name.as_str().to_owned()),
                (_, Some(args)) => {
                    names.extend(args.as_str().split(',').map(|a| a.trim().to_owned()))
                }
                _ => {}
            }
        }
        names
    };
    let defined: Vec<String> = TABLE
        .captures_iter(&files[0].1)
        .map(|c| c[1].to_owned())
        .collect();
    if bound(&files[0].1).iter().any(|n| !defined.contains(n)) {
        let dir = source.parent().unwrap_or(Path::new(""));
        let headers: Vec<PathBuf> = (files[0].1.lines())
            .filter_map(|l| l.trim().strip_prefix("#include \"")?.strip_suffix('"'))
            .map(|h| dir.join(h))
            .collect();
        files.extend(
            headers
                .into_iter()
                .filter_map(|h| Some((h.clone(), fs::read_to_string(h).ok()?))),
        );
    }
    let names: Vec<String> = files.iter().flat_map(|(_, t)| bound(t)).collect();
    let mut out = Vec::new();
    for (file, text) in &files {
        for (key, line, via) in tables(text, &names) {
            let entry = Entry {
                source: file.clone(),
                line,
                via,
                object: object.to_owned(),
                amba: match key {
                    Key::Amba(id, _) => Some(id),
                    Key::Compatible(_) => None,
                },
            };
            out.push((key, entry));
        }
    }
    out
}

/// The compatibles of the match tables in C text, each with its 1-based line and the table or macro
/// holding it: `of_device_id` tables named in `bound` (registered by a driver) and `*_DECLARE`
/// macros. Tables only code uses, such as lists of nodes to treat specially, are left out. Also
/// the entries of `amba_id` tables, at their `.id` line, written with literal numbers or through a
/// macro that takes a literal id.
fn tables(text: &str, bound: &[String]) -> Vec<(Key, usize, String)> {
    let mut out = Vec::new();
    for c in TABLE.captures_iter(text) {
        let (_, [name]) = c.extract();
        if !bound.iter().any(|b| b == name) {
            continue;
        }
        let start = c.get(0).unwrap().end();
        let body = &text[start..text[start..].find("};").map_or(text.len(), |e| start + e)];
        for m in COMPATIBLE.captures_iter(body) {
            let at = start + m.get(1).unwrap().start();
            out.push((at, Key::Compatible(m[1].to_owned()), name.to_owned()));
        }
    }
    for c in AMBA_TABLE.captures_iter(text) {
        let start = c.get(0).unwrap().end();
        let body = &text[start..text[start..].find("};").map_or(text.len(), |e| start + e)];
        for m in AMBA_ENTRY.captures_iter(body) {
            let hex = |i| u32::from_str_radix(&m[i], 16).ok();
            if let (Some(id), Some(mask)) = (hex(1), hex(2)) {
                let at = start + m.get(1).unwrap().start();
                out.push((at, Key::Amba(id, mask), c[1].to_owned()));
            }
        }
        for m in AMBA_MACRO.captures_iter(body) {
            if let Ok(id) = u32::from_str_radix(&m[1], 16) {
                let at = start + m.get(1).unwrap().start();
                out.push((at, Key::Amba(id, u32::MAX), c[1].to_owned()));
            }
        }
    }
    for c in DECLARE.captures_iter(text) {
        let via = c[1].split('(').next().unwrap_or_default().trim_end();
        // `CPU_METHOD_OF_DECLARE` and the like match `enable-method`, not a compatible.
        if via.contains("_METHOD_") {
            continue;
        }
        let at = c.get(2).unwrap().start();
        out.push((at, Key::Compatible(c[2].to_owned()), via.to_owned()));
    }
    out.sort();
    let (mut line, mut seen) = (1, 0);
    out.into_iter()
        .map(|(at, key, via)| {
            line += text[seen..at].matches('\n').count();
            seen = at;
            (key, line, via)
        })
        .collect()
}

/// The Makefile lines that build `object` (relative to the source tree) and the symbol they come
/// to: from the object's own line through its composite, then up the directories while the lines
/// are unconditional. Where several lines name an object, the first whose condition holds in
/// `config` counts; when none holds and they differ, the symbol is unknown and all are listed. A
/// composite part whose own condition does not hold stops there with that condition's symbol.
fn gates(
    source: &Path,
    object: &Path,
    config: &HashMap<String, Value>,
    compiled: bool,
) -> (Vec<Gate>, Symbol) {
    let holds = |g: &Gate| holds(g, config);
    let mut gates = Vec::new();
    let mut dir = object.parent().unwrap_or(Path::new("")).to_owned();
    let mut token = object
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    // A bound, not a limit any real tree reaches: composites and directories nest a few deep.
    for _ in 0..16 {
        let mut found = find(source, &dir, &token);
        let last = dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let parent = dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_owned);
        if found.is_empty() {
            // Named from a Makefile higher up, as `sub/foo.o`.
            let Some(parent) = parent else {
                return (gates, Symbol::Unknown);
            };
            (token, dir) = (format!("{last}/{token}"), parent);
            continue;
        }
        let gate = match found.iter().position(holds) {
            Some(i) => found.swap_remove(i),
            None if found.iter().all(|g| g.var == found[0].var) => found.swap_remove(0),
            None => {
                gates.extend(found);
                return (gates, Symbol::Unknown);
            }
        };
        let name = gate.var.rsplit_once('-').unwrap_or_default().0.to_owned();
        let (cond, held) = (gate.cond.clone(), holds(&gate));
        gates.push(gate);
        if name != "obj" {
            // A part of composite object `name`: its own condition first, then what builds the
            // composite. A part in a conditional block is known to be in only once it was compiled.
            match cond {
                Cond::Config(s) if !held => return (gates, Symbol::Config(s)),
                Cond::Other if !compiled => return (gates, Symbol::Unknown),
                _ => {}
            }
            token = format!("{name}.o");
            continue;
        }
        match cond {
            Cond::Config(s) => return (gates, Symbol::Config(s)),
            Cond::Other => return (gates, Symbol::Unknown),
            Cond::Always => {}
        }
        let Some(parent) = parent else {
            // A top-level directory such as `drivers` or `kernel`: always descended into.
            return (gates, Symbol::Always);
        };
        (token, dir) = (format!("{last}/"), parent);
    }
    (gates, Symbol::Unknown)
}

/// Whether `g` builds what it names with the values of `config`.
fn holds(g: &Gate, config: &HashMap<String, Value>) -> bool {
    match &g.cond {
        Cond::Always => true,
        Cond::Config(s) => {
            matches!(config.get(s), Some(Value::Set { value, .. }) if value == "y" || value == "m")
        }
        Cond::Other => false,
    }
}

/// The `obj-…` and composite (`foo-y`, `foo-objs`, `foo-$(CONFIG_X)`) assignments in `dir`'s
/// `Kbuild` or `Makefile` whose value lists `token`.
fn find(source: &Path, dir: &Path, token: &str) -> Vec<Gate> {
    let Some(file) = ["Kbuild", "Makefile"]
        .iter()
        .map(|f| source.join(dir).join(f))
        .find(|f| f.is_file())
    else {
        return Vec::new();
    };
    let text = fs::read_to_string(&file).unwrap_or_default();
    let (mut depth, mut out) = (0usize, Vec::new());
    let mut lines = text.lines().enumerate();
    while let Some((i, first)) = lines.next() {
        let mut logical = first.to_owned();
        while logical.ends_with('\\') {
            logical.pop();
            logical.push(' ');
            let Some((_, next)) = lines.next() else { break };
            logical.push_str(next);
        }
        let code = logical.split('#').next().unwrap_or("").trim();
        match code.split_whitespace().next().unwrap_or("") {
            "ifdef" | "ifndef" | "ifeq" | "ifneq" => depth += 1,
            "endif" => depth = depth.saturating_sub(1),
            _ => {}
        }
        let Some((var, value)) = assignment(code) else {
            continue;
        };
        let Some((name, suffix)) = var.rsplit_once('-') else {
            continue;
        };
        let composite = !NOT_OBJECTS.contains(&name) && !name.contains('$');
        if (name != "obj" && !composite) || !value.split_whitespace().any(|t| t == token) {
            continue;
        }
        let symbol = (suffix
            .strip_prefix("$(CONFIG_")
            .and_then(|s| s.strip_suffix(')')))
        .or_else(|| suffix.strip_prefix("${CONFIG_")?.strip_suffix('}'));
        let cond = match (suffix, symbol) {
            ("y" | "m" | "objs", _) if depth == 0 => Cond::Always,
            (_, Some(s)) if !s.contains(['$', '(', ')', '{', '}']) => Cond::Config(s.to_owned()),
            _ => Cond::Other,
        };
        out.push(Gate {
            file: file.clone(),
            line: i + 1,
            var: var.to_owned(),
            cond,
            text: crate::source::squash(code),
        });
    }
    out
}

/// Make variables with a `-` that name no composite object.
const NOT_OBJECTS: &[&str] = &[
    "lib",
    "subdir",
    "always",
    "extra",
    "targets",
    "hostprogs",
    "userprogs",
    "ccflags",
    "asflags",
    "ldflags",
    "cflags",
    "header-test",
    "no-header-test",
];

/// `var op value` for a `+=`, `:=`, `?=` or `=` line.
fn assignment(code: &str) -> Option<(&str, &str)> {
    let eq = code.find('=')?;
    let var = code[..eq].trim_end_matches([':', '+', '?']).trim();
    (!var.is_empty() && !var.contains(char::is_whitespace)).then(|| (var, &code[eq + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Index {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux/used-by");
        Index::new(&root.join("build"), &root.join("src")).unwrap()
    }

    fn one(m: &[Match]) -> &Driver {
        &m[winner(m).unwrap()].drivers[0]
    }

    #[test]
    fn module_driver() {
        let ix = fixture();
        let m = ix.used_by(&["acme,uart-v2", "acme,uart"]);
        assert_eq!(winner(&m), Some(1));
        let d = one(&m);
        assert!(d.source.ends_with("drivers/tty/acme-uart.c"));
        assert_eq!(d.line, 6);
        assert_eq!(d.symbol, Symbol::Config("ACME_UART".into()));
        assert_eq!(d.value.as_ref().map(Value::is_y), Some(false));
        assert!(matches!(&d.value, Some(Value::Set { value, .. }) if value == "m"));
        assert!(d.compiled);
        assert_eq!(
            d.module.as_deref(),
            Some(Path::new("drivers/tty/acme-uart.ko"))
        );
    }

    /// A live tree's /proc/config.gz gives the values in place of the build's `.config`.
    #[test]
    fn values_from_another_config() {
        let ix = fixture().with_config("CONFIG_ACME_UART=y\n");
        let d = one(&ix.used_by(&["acme,uart"])).clone();
        assert!(d.value.as_ref().is_some_and(Value::is_y));
    }

    #[test]
    fn composite_built_in() {
        let ix = fixture();
        let m = ix.used_by(&["acme,dma"]);
        // Not the `acme_quirks` table of acme-uart.c, which no driver registers.
        assert_eq!(m[0].drivers.len(), 1);
        let d = m[0].drivers[0].clone();
        assert_eq!(d.via, "acme_dma_match");
        assert_eq!(d.object, Path::new("drivers/dma/dma-core.o"));
        let vars: Vec<&str> = d.gates.iter().map(|g| g.var.as_str()).collect();
        assert_eq!(vars, ["acmedma-y", "obj-$(CONFIG_ACME_DMA)"]);
        assert_eq!(d.symbol, Symbol::Config("ACME_DMA".into()));
        assert!(d.value.as_ref().unwrap().is_y());
        assert!(d.compiled && d.module.is_none());
    }

    #[test]
    fn unconditional_directory() {
        let ix = fixture();
        // `obj-y` in drivers/bus, added by `obj-y` in drivers: built with the kernel. Also a
        // `*_DECLARE` macro entry.
        let d = one(&ix.used_by(&["simple-bus"])).clone();
        assert_eq!(d.symbol, Symbol::Always);
        assert_eq!(d.gates.len(), 2);
        let d = one(&ix.used_by(&["acme,irq"])).clone();
        assert_eq!(
            (d.symbol, d.via.as_str()),
            (Symbol::Always, "IRQCHIP_DECLARE")
        );
    }

    #[test]
    fn not_built_found_by_search() {
        let ix = fixture();
        let m = ix.used_by(&["acme,spi"]);
        assert_eq!(winner(&m), None);
        let m = ix.search(&["acme,spi"], &[]).matches;
        let d = one(&m);
        assert!(!d.compiled && d.module.is_none());
        assert_eq!(d.symbol, Symbol::Config("ACME_SPI".into()));
        assert!(matches!(d.value, Some(Value::NotSet { .. })));
    }

    #[test]
    fn table_in_a_header() {
        let ix = fixture();
        for m in [
            ix.used_by(&["acme,hub"]),
            ix.search(&["acme,hub"], &[]).matches,
        ] {
            let d = one(&m);
            assert!(d.source.ends_with("drivers/tty/acme-hub.h"), "{d:?}");
            assert_eq!((d.line, d.via.as_str()), (3, "acme_hub_match"));
            assert_eq!(d.object, Path::new("drivers/tty/acme-hub.o"));
            assert_eq!(d.symbol, Symbol::Config("ACME_HUB".into()));
            assert!(d.compiled);
        }
    }

    #[test]
    fn conditional_obj_y_is_unknown() {
        let d = one(&fixture().search(&["acme,odd"], &[]).matches).clone();
        assert_eq!(d.symbol, Symbol::Unknown);
        assert_eq!(d.value, None);
    }

    #[test]
    fn macro_registered_tables() {
        let ix = fixture();
        for (compatible, via) in [
            ("acme,clk", "CLK_OF_DECLARE_DRIVER"),
            ("acme,l2-intc", "IRQCHIP_MATCH"),
            ("acme,transport", "acme_transport_match"),
        ] {
            let d = one(&ix.used_by(&[compatible])).clone();
            assert_eq!(d.via, via);
            assert!(d.compiled);
        }
        // An `enable-method` value, not a compatible.
        assert_eq!(winner(&ix.used_by(&["acme,smp"])), None);
    }

    #[test]
    fn first_line_that_holds_wins() {
        // Kbuild, not the Makefile beside it; `${CONFIG_X}`; `-objs`; a composite module.
        let d = one(&fixture().used_by(&["acme,eth"])).clone();
        let vars: Vec<&str> = d.gates.iter().map(|g| g.var.as_str()).collect();
        assert_eq!(vars, ["acme-eth-objs", "obj-${CONFIG_ACME_ETH}"]);
        assert!(d.gates[1].file.ends_with("drivers/net/Kbuild"));
        assert_eq!(d.symbol, Symbol::Config("ACME_ETH".into()));
        assert_eq!(
            d.module.as_deref(),
            Some(Path::new("drivers/net/acme-eth.ko"))
        );
    }

    #[test]
    fn differing_lines_none_holding_are_unknown() {
        // Named as `phy/acme-phy.o` from the parent directory, by two lines, neither set.
        let d = one(&fixture().search(&["acme,phy"], &[]).matches).clone();
        assert_eq!(d.symbol, Symbol::Unknown);
        let lines: Vec<usize> = d.gates.iter().map(|g| g.line).collect();
        assert_eq!(lines, [5, 6]);
        assert!(!d.compiled);
    }

    #[test]
    fn composite_part_gate() {
        let ix = fixture();
        let d = one(&ix.search(&["acme,wifi-qca"], &[]).matches).clone();
        assert_eq!(d.symbol, Symbol::Config("ACME_WIFI_QCA".into()));
        assert!(matches!(d.value, Some(Value::NotSet { .. })));
        assert!(!d.compiled);
        // The part that is always in takes the composite's symbol.
        let d = one(&ix.used_by(&["acme,wifi"])).clone();
        assert_eq!(d.symbol, Symbol::Config("ACME_WIFI".into()));
        assert!(d.module.is_some());
    }

    #[test]
    fn stale_cmd_is_not_compiled() {
        let d = one(&fixture().used_by(&["acme,stale"])).clone();
        assert!(matches!(d.value, Some(Value::NotSet { .. })));
        assert!(!d.compiled && d.module.is_none());
    }

    #[test]
    fn one_path_for_one_file() {
        let ix = fixture();
        let a = one(&ix.used_by(&["acme,uart"])).source.clone();
        let b = one(&ix.search(&["acme,uart"], &[]).matches).source.clone();
        assert_eq!(a, b);
        assert!(a.is_absolute() && !a.components().any(|c| c.as_os_str() == ".."));
    }

    /// An AMBA driver by its peripheral id under the table's mask, the first entry that matches
    /// winning, compiled and searched; an entry written through a macro, whose id must match whole;
    /// and a compatible named in code outside a match table.
    #[test]
    fn amba_and_named() {
        let ix = fixture();
        let all = ix.amba(0x01341181);
        assert_eq!(all.len(), 1);
        let d = &all[0];
        assert!(d.source.ends_with("drivers/mmc/mmc-core.c"));
        assert_eq!((d.line, d.amba_id), (12, Some(0x00341181)));
        assert_eq!(d.symbol, Symbol::Config("ACME_MMC".into()));
        assert_eq!(d.gates[1].text, "obj-$(CONFIG_ACME_MMC) += acmemmc.o");
        assert!(d.compiled && d.module.is_none());
        assert!(ix.amba(0x00341182).is_empty());
        let d = ix.amba(0x000bb956).remove(0);
        assert_eq!((d.line, d.amba_id), (16, Some(0x000bb956)));
        assert!(ix.amba(0x001bb956).is_empty());
        let s = ix.search(&["acme,mmc-legacy", "acme,uart"], &[0x01341181]);
        assert_eq!(s.amba[0].1[0].line, 12);
        let named: Vec<_> = (s.named.iter())
            .map(|n| (n.source.file_name().unwrap().to_str().unwrap(), n.line))
            .collect();
        // Not the match-table lines of acme,uart.
        assert_eq!(named, [("mmc-core.c", 23)]);
    }

    /// The kernel build tests read: `DTECTIVE_LINUX_BUILD`, else `~/Work/linux-build/arm-multi_v7`;
    /// `None`, with a note, without one.
    fn linux_build() -> Option<PathBuf> {
        let build = std::env::var_os("DTECTIVE_LINUX_BUILD")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                Some(PathBuf::from(std::env::var_os("HOME")?).join("Work/linux-build/arm-multi_v7"))
            })?;
        if !build.join(".config").is_file() {
            eprintln!("skipped: no kernel build at {}", build.display());
            return None;
        }
        Some(build)
    }

    /// Every node of the STM32MP135F-DK tree with its driver, symbol, value and build state; run
    /// with `--nocapture` to read the table. The rows checked by hand against the multi_v7 build
    /// are asserted, so this needs that build's `.config`.
    #[test]
    fn mp135_table() {
        let Some(build) = linux_build() else { return };
        let dtb = build.join("arch/arm/boot/dts/st/stm32mp135f-dk.dtb");
        if !dtb.is_file() {
            eprintln!("skipped: no {}", dtb.display());
            return;
        }
        let source = dunce::canonicalize(build.join("source")).unwrap();
        let out = std::process::Command::new(build.join("scripts/dtc/dtc"))
            .args(["-q", "-I", "dtb", "-O", "dts"])
            .arg(&dtb)
            .output()
            .unwrap();
        let doc = crate::source::parse(&String::from_utf8_lossy(&out.stdout));

        let start = std::time::Instant::now();
        let ix = Index::new(&build, &source).unwrap();
        eprintln!(
            "index: {:?}, {} compatibles",
            start.elapsed(),
            ix.tables.len()
        );
        let start = std::time::Instant::now();
        let nodes: Vec<_> = doc
            .walk()
            .filter(|n| n.compatibles().next().is_some())
            .collect();
        let mut rows: Vec<_> = nodes
            .iter()
            .map(|n| ix.used_by(&n.compatibles().collect::<Vec<_>>()))
            .collect();
        eprintln!("lookups: {:?} for {} nodes", start.elapsed(), nodes.len());
        // One search for every node without a compiled driver.
        let missing: Vec<&str> = (nodes.iter().zip(&rows))
            .filter(|(_, m)| winner(m).is_none())
            .flat_map(|(n, _)| n.compatibles())
            .collect();
        let start = std::time::Instant::now();
        let searched = ix.search(&missing, &[]).matches;
        eprintln!(
            "search: {:?} for {} compatibles",
            start.elapsed(),
            missing.len()
        );
        let mut table = HashMap::new();
        for (node, m) in nodes.iter().zip(&mut rows) {
            let mine: Vec<&str> = node.compatibles().collect();
            if winner(m).is_none() {
                *m = (searched.iter())
                    .filter(|s| mine.contains(&s.compatible.as_str()))
                    .cloned()
                    .collect();
            }
            let row = match winner(m) {
                None => format!("no driver for {}", mine.join(" ")),
                Some(w) => {
                    let d = &m[w].drivers[0];
                    let value = match &d.value {
                        Some(Value::Set { value, .. }) => format!("={value}"),
                        Some(Value::NotSet { .. }) => " not set".into(),
                        Some(Value::Absent) => " absent".into(),
                        None => String::new(),
                    };
                    let symbol = match &d.symbol {
                        Symbol::Config(s) => s.as_str(),
                        Symbol::Always => "always",
                        Symbol::Unknown => "unknown",
                    };
                    let state = match (&d.module, d.compiled) {
                        (Some(_), _) => "module",
                        (None, true) => "built in",
                        (None, false) => "not compiled",
                    };
                    let rel = d.source.strip_prefix(&source).unwrap_or(&d.source);
                    let more = m[w].drivers.len() - 1;
                    format!(
                        "{} {}:{} ({}) {symbol}{value} {state}{}",
                        m[w].compatible,
                        rel.display(),
                        d.line,
                        d.via,
                        [String::new(), format!(" (+{more} more)")][usize::from(more > 0)]
                    )
                }
            };
            eprintln!("{} | {row}", node.path);
            table.insert(node.path.clone(), row);
        }
        // The rows checked by hand, and the ones an earlier version got wrong.
        for (node, file, rest) in [
            (
                "/soc/serial@4000f000",
                "drivers/tty/serial/stm32-usart.c:",
                "(stm32_match) SERIAL_STM32=y built in",
            ),
            (
                "/soc/spi@4000b000",
                "drivers/spi/spi-stm32.c:",
                "SPI_STM32=m module",
            ),
            (
                "/soc/rcc@50000000",
                "drivers/clk/stm32/clk-stm32mp13.c:",
                "COMMON_CLK_STM32MP135=y built in",
            ),
            (
                "/soc/bus@5c007000/usb@49000000",
                "drivers/usb/dwc2/params.c:",
                "USB_DWC2=y built in",
            ),
            (
                "/soc/usb@5800d000",
                "drivers/usb/host/ehci-platform.c:",
                "USB_EHCI_HCD_PLATFORM=y built in",
            ),
            (
                "/soc/usb@5800d000/hub@1",
                "drivers/usb/misc/onboard_usb_dev.h:",
                "USB_ONBOARD_DEV=m module",
            ),
            (
                "/soc/sai@4400a000/audio-controller@4400a004",
                "sound/soc/stm/stm32_sai_sub.c:",
                "SND_SOC_STM32_SAI=m module",
            ),
            (
                "/soc/can@4400e000",
                "drivers/net/can/m_can/m_can_platform.c:",
                "not compiled",
            ),
            (
                "/psci",
                "drivers/cpuidle/cpuidle-psci-domain.c:",
                "ARM_PSCI_CPUIDLE_DOMAIN=y built in",
            ),
            (
                "/clocks/clk-mco1",
                "drivers/clk/clk-fixed-rate.c:",
                "(CLK_OF_DECLARE) COMMON_CLK=y built in",
            ),
            (
                "/soc/dma-controller@48000000",
                "drivers/dma/stm32/stm32-dma.c:",
                "STM32_DMA=y built in",
            ),
            (
                "/soc/pwr@50001000",
                "drivers/regulator/stm32-pwr.c:",
                "REGULATOR_STM32_PWR=y built in",
            ),
            (
                "/soc/i2c@40012000/typec@53",
                "drivers/usb/typec/ucsi/ucsi_stm32g0.c:",
                "UCSI_STM32G0=m module",
            ),
            (
                "/firmware/scmi",
                "drivers/firmware/arm_scmi/transports/optee.c:",
                "ARM_SCMI_TRANSPORT_OPTEE=y built in",
            ),
            (
                "/soc/bus@5c007000/i2c@4c006000/goodix-ts@5d",
                "drivers/input/touchscreen/goodix.c:",
                "TOUCHSCREEN_GOODIX not set not compiled",
            ),
            (
                "/soc/bus@50080000/etm@500dc000",
                "no driver for",
                "arm,primecell",
            ),
        ] {
            let row = &table[node];
            assert!(row.contains(file) && row.contains(rest), "{node}: {row}");
        }
        // A composite part whose own symbol is off: that symbol, not the composite's.
        let d = one(&ix.search(&["qcom,qca6174-bt"], &[]).matches).clone();
        assert_eq!(d.symbol, Symbol::Config("BT_HCIUART_QCA".into()));
        assert!(!d.compiled);
    }
}
