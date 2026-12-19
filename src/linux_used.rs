//! "Used by" on a kernel tree: the driver of each node, its Kconfig symbol and the Makefile line
//! that builds it, as the Kconfig and Context blocks show them. The compiled sources are read when
//! the tree opens ([`Scan`]); the whole source tree is searched for a node's compatibles when the
//! node is first shown, on another thread in the explorer.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;

use crate::kconfig::{self, Value, Via};
use crate::kernel::Kernel;
use crate::linux_drivers::{Cond, Driver, Gate, Index, Match, Named, Symbol as Gated, winner};
use crate::project::{Context as Tree, Done, Note, Project};
use crate::report::{self, Attr, FullEntry, Group, Item, Mark, Section};
use crate::source::{Doc, Node};
use crate::usage::{How, Use};

/// A kernel build's compiled drivers, and what the whole-tree search found so far.
pub struct Drivers {
    index: Index,
    /// The source tree's Kconfig files, for why a driver is not built.
    kconfig: Option<kconfig::Index>,
    /// The `Kconfig*` files that define each symbol.
    defs: HashMap<String, Vec<PathBuf>>,
    /// Search on another thread, as the explorer does, else at once.
    background: bool,
    /// Every compatible and AMBA id of the tree, searched together by the first search made at
    /// once, so that a report of every node walks the tree once.
    all: (Vec<String>, Vec<u32>),
    found: Mutex<Found>,
    running: AtomicBool,
    landed: AtomicBool,
}

/// What the whole-tree search found, by what was searched.
#[derive(Default)]
struct Found {
    drivers: HashMap<String, Vec<Driver>>,
    named: HashMap<String, Vec<Named>>,
    amba: HashMap<u32, Vec<Driver>>,
}

/// What the scan of a kernel build needs, owned, so that it can run on another thread.
pub struct Scan {
    build: PathBuf,
    source: PathBuf,
    arch: String,
    all: (Vec<String>, Vec<u32>),
    /// A live tree's /proc/config.gz, whose values stand in for the build's.
    config: Option<String>,
}

/// The scan of `p`'s kernel build, when it is one's.
pub fn scan(p: &Project) -> Option<Scan> {
    let Tree::Kernel(k) = &p.context else {
        return None;
    };
    let mut all: (Vec<String>, Vec<u32>) = Default::default();
    for n in p.merged.walk() {
        all.0.extend(n.compatibles().map(String::from));
        all.1.extend(periphid(n));
    }
    all.0.sort();
    all.0.dedup();
    let (build, source, arch) = (k.dir.clone(), k.source.clone(), k.arch.clone());
    let config = p.live.as_ref().and_then(|l| l.snap.config.clone());
    Some(Scan {
        build,
        source,
        arch,
        all,
        config,
    })
}

impl Scan {
    /// Read the compiled sources; `background` searches the tree on another thread later.
    pub fn run(self, background: bool) -> Done {
        let config = (self.config.clone())
            .unwrap_or_else(|| fs::read_to_string(self.build.join(".config")).unwrap_or_default());
        // The Kconfig files are read beside the compiled sources.
        let (index, kconfig) = std::thread::scope(|s| {
            let k = s.spawn(|| kconfig::Index::kernel(&self.source, &self.arch, &config));
            let index = Index::new(&self.build, &self.source).map_err(|e| format!("{e:#}"));
            (index, k.join().unwrap())
        });
        let index = index.map(|i| match &self.config {
            Some(c) => i.with_config(c),
            None => i,
        });
        Done::Drivers(index.map(|index| {
            Arc::new(Drivers {
                defs: defined(&index),
                index,
                kconfig,
                background,
                all: self.all,
                found: Mutex::default(),
                running: AtomicBool::new(false),
                landed: AtomicBool::new(false),
            })
        }))
    }
}

/// Read the compiled sources of `p`'s kernel build here and now, for the command line.
pub fn load(p: &mut Project) {
    if let Some(s) = scan(p) {
        p.take(s.run(false));
    }
}

/// Whether a search finished since the last call: the reports shown are out of date.
pub fn landed(p: &Project) -> bool {
    let d = p.drivers.as_ref().and_then(|d| d.as_ref().ok());
    d.is_some_and(|d| d.landed.swap(false, Ordering::Relaxed))
}

impl Drivers {
    /// The nodes of `doc` that the build's code sets up at boot, by path, each with what sets it
    /// up: a compiled `*_OF_DECLARE` table, as for a timer, when no other compiled driver matches
    /// the node (earlycon and `CLK_OF_DECLARE_DRIVER` expect one), or syscon, through which
    /// other drivers reach a `syscon` node no driver matches.
    pub fn set_up_at_boot(&self, doc: &Doc) -> HashMap<String, String> {
        let boot = |d: &Driver| d.via.ends_with("_DECLARE") && d.via != "OF_EARLYCON_DECLARE";
        (doc.walk())
            .filter_map(|n| {
                let c: Vec<_> = n.compatibles().collect();
                let m = self.index.used_by(&c);
                let via = match winner(&m) {
                    Some(w) => {
                        let mut d = m[w].drivers.iter().filter(|d| d.compiled);
                        let first = d.next().filter(|d| boot(d))?;
                        d.all(boot).then(|| first.via.clone())?
                    }
                    None => c.contains(&"syscon").then(|| "syscon".to_owned())?,
                };
                Some((n.path.clone(), via))
            })
            .collect()
    }

    /// The whole tree's drivers and mentions of `compatibles`, and its drivers of AMBA `ids`;
    /// `None` while the search runs on another thread.
    fn searched(
        self: &Arc<Self>,
        compatibles: &[&str],
        ids: &[u32],
    ) -> Option<(Vec<Match>, Vec<Driver>, Vec<Named>)> {
        let got = |f: &Found| {
            let have = compatibles.iter().all(|c| f.drivers.contains_key(*c));
            (have && ids.iter().all(|i| f.amba.contains_key(i))).then(|| {
                let matches = (compatibles.iter())
                    .map(|c| Match {
                        compatible: c.to_string(),
                        drivers: f.drivers[*c].clone(),
                    })
                    .collect();
                let amba = ids.iter().flat_map(|i| f.amba[i].clone()).collect();
                let mut named: Vec<Named> = (compatibles.iter())
                    .flat_map(|c| f.named[*c].clone())
                    .collect();
                named.sort_by(|a, b| (&a.source, a.line).cmp(&(&b.source, b.line)));
                named.dedup();
                (matches, amba, named)
            })
        };
        if let Some(r) = got(&self.found.lock().unwrap()) {
            return Some(r);
        }
        let mine = || {
            let c: Vec<String> = compatibles.iter().map(|c| c.to_string()).collect();
            (c, ids.to_vec())
        };
        if !self.background {
            let first = self.found.lock().unwrap().drivers.is_empty();
            let (c, i) = if first { self.all.clone() } else { mine() };
            self.search(&c, &i);
            let (c, i) = mine();
            self.search(&c, &i);
            return got(&self.found.lock().unwrap());
        }
        if !self.running.swap(true, Ordering::Relaxed) {
            let (me, (c, i)) = (self.clone(), mine());
            std::thread::spawn(move || {
                me.search(&c, &i);
                me.running.store(false, Ordering::Relaxed);
                me.landed.store(true, Ordering::Relaxed);
            });
        }
        None
    }

    /// Search the tree for what of `compatibles` and `ids` is not searched yet.
    fn search(&self, compatibles: &[String], ids: &[u32]) {
        let f = self.found.lock().unwrap();
        let c: Vec<&str> = (compatibles.iter())
            .filter(|c| !f.drivers.contains_key(*c))
            .map(String::as_str)
            .collect();
        let i: Vec<u32> = ids
            .iter()
            .copied()
            .filter(|i| !f.amba.contains_key(i))
            .collect();
        drop(f);
        if c.is_empty() && i.is_empty() {
            return;
        }
        let s = self.index.search(&c, &i);
        let mut f = self.found.lock().unwrap();
        for m in s.matches {
            let named = s.named.iter().filter(|n| n.compatible == m.compatible);
            f.named
                .insert(m.compatible.clone(), named.cloned().collect());
            f.drivers.insert(m.compatible, m.drivers);
        }
        f.amba.extend(s.amba);
    }
}

/// The AMBA peripheral id of a node bound as an AMBA device (`arm,primecell`), when it has one.
fn periphid(n: &Node) -> Option<u32> {
    let id = n.prop("arm,primecell-periphid")?;
    let id = crate::binding::cells(id)
        .next()
        .and_then(crate::pin::number);
    id.and_then(|i| u32::try_from(i).ok())
}

/// What binds a node: its drivers by compatible, compiled ones and, once the tree is searched,
/// the others; for an AMBA device, the drivers of its peripheral id instead.
struct Used {
    matches: Vec<Match>,
    /// For an `arm,primecell` node: its peripheral id, and the drivers matching it.
    amba: Option<(Option<u32>, Vec<Driver>)>,
    named: Vec<Named>,
    searched: bool,
}

impl Used {
    /// The drivers that take the node: the AMBA ones, else those of the winning compatible.
    fn drivers(&self) -> &[Driver] {
        match (&self.amba, winner(&self.matches)) {
            (Some((_, d)), _) => d,
            (None, Some(w)) => &self.matches[w].drivers,
            (None, None) => &[],
        }
    }
}

/// What binds `n`, or why that is not known yet; `None` off a kernel tree.
fn used(p: &Project, n: &Node) -> Option<Result<Used, Note>> {
    if !matches!(p.context, Tree::Kernel(_)) {
        return None;
    }
    let d = match &p.drivers {
        None => return Some(Err(Note::new("scanning the build…"))),
        Some(Err(e)) => {
            let text = e.clone();
            return Some(Err(Note { text, error: true }));
        }
        Some(Ok(d)) => d,
    };
    let compatibles: Vec<&str> = n.compatibles().collect();
    let primecell = compatibles.contains(&"arm,primecell");
    let id = periphid(n).filter(|_| primecell);
    let ids: Vec<u32> = id.into_iter().collect();
    let mut matches = d.index.used_by(&compatibles);
    let mut amba = primecell.then(|| (id, id.map(|i| d.index.amba(i)).unwrap_or_default()));
    let searched = match compatibles.is_empty() {
        true => None,
        false => d.searched(&compatibles, &ids),
    };
    let mut named = Vec::new();
    // The whole tree's drivers after the compiled ones, each file and line once.
    let add = |to: &mut Vec<Driver>, more: Vec<Driver>| {
        for x in more {
            if !to
                .iter()
                .any(|y| (&y.source, y.line) == (&x.source, x.line))
            {
                to.push(x);
            }
        }
    };
    let done = searched.is_some() || compatibles.is_empty();
    if let Some((all, found, mentions)) = searched {
        for (m, s) in matches.iter_mut().zip(all) {
            add(&mut m.drivers, s.drivers);
        }
        if let Some((_, drivers)) = &mut amba {
            add(drivers, found);
        }
        // `arm,primecell` makes a node an AMBA device and names no driver.
        named = mentions;
        named.retain(|m| m.compatible != "arm,primecell");
    }
    // An earlycon entry sets a console up before drivers probe; it counts only without a driver.
    let earlycon = |d: &Driver| d.via == "OF_EARLYCON_DECLARE";
    for m in &mut matches {
        if !m.drivers.iter().all(earlycon) {
            m.drivers.retain(|d| !earlycon(d));
        }
    }
    Some(Ok(Used {
        matches,
        amba,
        named,
        searched: done,
    }))
}

/// The Kconfig block of a kernel tree: the symbol of each driver that takes the node, its value
/// and where Kconfig defines it, and the Makefile line that ties it to the object.
#[derive(Serialize)]
pub struct Kconfig {
    pub symbols: Vec<KSymbol>,
    /// Where the values come from when not the build's `.config`: a live tree's
    /// /proc/config.gz.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub values: Option<&'static str>,
}

/// A driver's Kconfig symbol.
#[derive(Serialize)]
pub struct KSymbol {
    pub name: String,
    pub value: Value,
    /// Its entry, from the `Kconfig*` file nearest to the Makefile of those that define it.
    pub entry: Option<FullEntry>,
    /// The Makefile line that names the symbol and builds the object.
    pub from: Option<From>,
    /// Why the driver is not built: its conditions down to what keeps it off, and the Makefile
    /// lines that do not enter its directory. Empty when it is built.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub chain: Vec<report::Step>,
    /// Why the symbol is off when every step in `chain` holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// A Makefile line, as written.
#[derive(Serialize)]
pub struct From {
    pub file: PathBuf,
    pub line: usize,
    /// The file relative to the source tree, and the line.
    pub place: String,
    pub text: String,
}

/// The Kconfig report of `n` on a kernel tree; `None` off one.
pub fn kconfig(p: &Project, n: &Node) -> Option<report::Kconfig> {
    let u = match used(p, n)? {
        Ok(u) => u,
        Err(note) => {
            let note = Some(note);
            return Some(report::Kconfig {
                note,
                ..Default::default()
            });
        }
    };
    let Some(Ok(drivers)) = &p.drivers else {
        return None;
    };
    if u.drivers().is_empty() && !u.searched {
        let note = Some(Note::new("searching the kernel tree…"));
        return Some(report::Kconfig {
            note,
            ..Default::default()
        });
    }
    let mut symbols: Vec<KSymbol> = Vec::new();
    for d in u.drivers() {
        let Gated::Config(name) = &d.symbol else {
            continue;
        };
        if symbols.iter().any(|s| s.name == *name) {
            continue;
        }
        let gate = (d.gates.iter()).rfind(|g| g.cond == Cond::Config(name.clone()));
        let entry = gate
            .and_then(|g| definition(drivers, g.file.parent()?, name))
            .map(|s| entry(p, &s, d.value.clone().unwrap_or(Value::Absent)));
        let chain = gate
            .map(|g| chain(p, drivers, d, name, g))
            .unwrap_or_default();
        let on = matches!(&d.value, Some(Value::Set { value, .. }) if value == "y" || value == "m");
        let why = (!on && chain.iter().all(|s| s.step.holds))
            .then(|| {
                drivers
                    .kconfig
                    .as_ref()
                    .map(|k| k.why_unselected(&p.merged, name))
            })
            .flatten();
        symbols.push(KSymbol {
            name: name.clone(),
            value: d.value.clone().unwrap_or(Value::Absent),
            chain,
            why,
            entry,
            from: gate.map(|g| From {
                file: g.file.clone(),
                line: g.line,
                place: format!("{}:{}", p.rel(&g.file), g.line),
                text: g.text.clone(),
            }),
        });
    }
    Some(report::Kconfig {
        kernel: Some(Kconfig {
            symbols,
            values: p.live.as_ref().map(|_| "/proc/config.gz"),
        }),
        ..Default::default()
    })
}

/// Why driver `d` of symbol `name`, which Makefile line `from` builds, is not built: the symbol's
/// conditions as [`kconfig::Index::chain`] traces them, then each line on the way to `from` that
/// does not enter its directory, with what keeps that line's symbol off. Empty when it is built.
fn chain(p: &Project, ds: &Drivers, d: &Driver, name: &str, from: &Gate) -> Vec<report::Step> {
    let on = matches!(&d.value, Some(Value::Set { value, .. }) if value == "y" || value == "m");
    let (Some(k), false) = (&ds.kconfig, on && d.compiled) else {
        return Vec::new();
    };
    let doc = &p.merged;
    let mut steps = match (on, k.symbol(name)) {
        (true, _) => Vec::new(),
        (false, Some(s)) => k.chain(doc, s, ""),
        (false, None) => k.off_steps(doc, Via::Needs, name, (from.file.clone(), from.line)),
    };
    for (g, held) in ds.index.entered(&from.file) {
        let Cond::Config(x) = &g.cond else { continue };
        // The driver's own symbol, or one it selects, is off with it.
        let said = steps.iter().any(|s| !s.holds && s.cond == *x);
        if held || said || x == name || k.selects(name, x) {
            continue;
        }
        let mut more = k.off_steps(doc, Via::Makefile, x, (g.file.clone(), g.line));
        let first = &mut more[0];
        (first.file, first.line) = (g.file.clone(), g.line);
        first.why = Some(match first.why.take() {
            Some(w) => format!("{} · {w}", g.text),
            None => g.text.clone(),
        });
        steps.extend(more);
    }
    (steps.into_iter())
        .map(|mut step| {
            if step.holds && step.value.is_none() {
                step.why = k.holding(&step.cond);
            }
            report::Step {
                place: format!("{}:{}", p.rel(&step.file), step.line),
                step,
            }
        })
        .collect()
}

/// `s` as the Kconfig entries show it: the lines of the blocks around it with their place.
fn entry(p: &Project, s: &kconfig::Symbol, value: Value) -> FullEntry {
    let place = |f: &Path, l: usize| format!("{}:{l}", p.rel(f));
    FullEntry {
        symbol: report::Symbol {
            name: s.name.clone(),
            file: s.file.clone(),
            line: s.line,
            place: place(&s.file, s.line),
            prompt: s.prompt.clone(),
            value,
        },
        attrs: (s.attrs.iter())
            .map(|a| Attr {
                text: a.text.clone(),
                place: (a.file.is_some() || a.line < s.line)
                    .then(|| place(a.file.as_deref().unwrap_or(&s.file), a.line)),
            })
            .collect(),
    }
}

/// Every `Kconfig*` file of the tree that defines each symbol.
fn defined(index: &Index) -> HashMap<String, Vec<PathBuf>> {
    let mut out: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let kconfig = |e: &walkdir::DirEntry| e.file_name().to_string_lossy().starts_with("Kconfig");
    for e in index
        .walk()
        .filter(|e| e.file_type().is_file() && kconfig(e))
    {
        for l in fs::read_to_string(e.path()).unwrap_or_default().lines() {
            let mut w = l.split_whitespace();
            if let (Some("config" | "menuconfig"), Some(name)) = (w.next(), w.next()) {
                let files = out.entry(name.into()).or_default();
                if files.last().map(PathBuf::as_path) != Some(e.path()) {
                    files.push(e.path().into());
                }
            }
        }
    }
    out
}

/// Where symbol `name` is defined: in the file nearest to `dir` of those that define it, its
/// definition with a prompt first.
fn definition(d: &Drivers, dir: &Path, name: &str) -> Option<kconfig::Symbol> {
    let mut files = d.defs.get(name)?.clone();
    let near = |f: &PathBuf| dir.ancestors().position(|a| f.starts_with(a));
    files.sort_by_key(|f| near(f).unwrap_or(usize::MAX));
    let mut all = files.iter().map(|f| {
        let mut s = kconfig::scan(&fs::read_to_string(f).unwrap_or_default(), f).0;
        s.retain(|s| s.name == name);
        s.sort_by_key(|s| s.prompt.is_none());
        s
    });
    all.find_map(|s| s.into_iter().next())
}

/// Add `n`'s drivers, fallbacks and mentions to Context `c` on a kernel tree; false off one.
pub fn context(p: &Project, n: &Node, uses: &[Use], c: &mut report::Context) -> bool {
    let compatibles: Vec<&str> = n.compatibles().collect();
    let u = match used(p, n) {
        None => return false,
        Some(Err(note)) => {
            c.notes.push(note);
            c.kernel = !compatibles.is_empty();
            return true;
        }
        Some(Ok(u)) => u,
    };
    c.kernel = !compatibles.is_empty();
    // A live tree's kernel need not be the build's, so what the build compiled says nothing.
    let compiled = matches!(&p.drivers, Some(Ok(d)) if d.index.compiled) && p.live.is_none();
    if !u.searched {
        c.notes.push(Note::new("searching the kernel tree…"));
    }
    let dir = |d: &Driver| p.rel(d.source.parent().unwrap_or(Path::new("")));
    let file = |d: &Driver| {
        d.source
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into()
    };
    let item = |d: &Driver, what: String| {
        let (mut note, mut parts) = (String::new(), Vec::new());
        match (&d.module, d.compiled) {
            // A live tree's module state is the Kconfig `m` of its /proc/config.gz.
            (Some(m), _) if p.live.is_none() => {
                let ko = m.file_name().unwrap_or_default().to_string_lossy();
                parts.push(format!("module {ko}"));
            }
            // A build that compiled nothing does not tell.
            (None, true) if compiled => note.push_str("built"),
            (None, false) if compiled => note.push_str("not built"),
            _ => {}
        }
        if let Some(id) = d.amba_id {
            let sep = if note.is_empty() && parts.is_empty() {
                ""
            } else {
                " · "
            };
            note += &format!("{sep}AMBA id {id:#010x} (arm,primecell-periphid)");
        }
        Item {
            mark: Mark::Exact,
            what: format!("{what}:{}", d.line),
            parts,
            note,
            file: d.source.clone(),
            line: Some(d.line),
        }
    };
    let drivers = u.drivers();
    if !drivers.is_empty() {
        let mut s = section("implemented by");
        for d in drivers {
            report::add(&mut s.groups, Some(dir(d)), item(d, file(d)));
        }
        c.sections.push(s);
    }
    // The other compatibles, when one of them wins.
    let won = winner(&u.matches).filter(|_| u.amba.is_none() && !drivers.is_empty());
    if let Some(w) = won {
        let mut s = section("fallbacks");
        for (i, m) in u.matches.iter().enumerate().filter(|(i, _)| *i != w) {
            let items: Vec<Item> = (m.drivers.iter())
                .map(|d| item(d, p.rel(&d.source)))
                .collect();
            if items.is_empty() && !u.searched {
                continue;
            }
            let none = Item {
                mark: Mark::None,
                what: compatibles[i].into(),
                parts: Vec::new(),
                note: "no driver matches it".into(),
                file: PathBuf::new(),
                line: None,
            };
            s.groups.push(match items.is_empty() {
                true => Group {
                    dir: None,
                    items: vec![none],
                },
                false => Group {
                    dir: Some(m.compatible.clone()),
                    items,
                },
            });
        }
        if !s.groups.is_empty() {
            c.sections.push(s);
        }
    }
    if !u.named.is_empty() {
        let mut s = section("named in code");
        for m in &u.named {
            let what = m.source.file_name().unwrap_or_default().to_string_lossy();
            let dir = p.rel(m.source.parent().unwrap_or(Path::new("")));
            let item = Item {
                mark: Mark::Text,
                what: format!("{what}:{}", m.line),
                parts: Vec::new(),
                note: format!("\"{}\"", m.compatible),
                file: m.source.clone(),
                line: Some(m.line),
            };
            report::add(&mut s.groups, Some(dir), item);
        }
        c.sections.push(s);
    }
    let graph = |u: &Use| matches!(u.how, How::Requires(_) | How::RequiredBy(_));
    // A node the live kernel made no device for, such as one its parent's driver reads, has
    // only its driver section, as has one that code set up at boot: its driver line says by what.
    let no_device = (c.driver.iter()).any(|s| {
        matches!(
            s.state,
            crate::live::Mark::NoDevice | crate::live::Mark::SetUpAtBoot
        )
    });
    c.summary = match (&u.amba, drivers.is_empty() && u.searched) {
        _ if compatibles.is_empty() => uses
            .iter()
            .all(graph)
            .then(|| "No other node refers to this one.".into()),
        _ if no_device => None,
        (Some((None, _)), true) => Some(
            "An AMBA device: the kernel matches it by the peripheral id it reads from the \
             device at boot."
                .into(),
        ),
        // Some `amba_id` tables are written in ways not read here.
        (Some((Some(id), _)), true) => Some(format!(
            "An AMBA device: no amba_id table that dtective reads matches its peripheral id \
             {id:#010x}."
        )),
        (_, true) => Some(format!(
            "No driver in the kernel tree matches {}.",
            either(&compatibles)
        )),
        (_, false) => None,
    };
    true
}

fn section(title: &'static str) -> Section {
    Section {
        title,
        tooling: false,
        groups: Vec::new(),
    }
}

/// `a`, `a or b`, `a, b or c`.
fn either(words: &[&str]) -> String {
    match words.split_last() {
        Some((last, [])) => last.to_string(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// The kernel release of `k`, from the build's `include/config/kernel.release`, else the
/// version its `.config` header names.
pub fn release(k: &Kernel) -> String {
    let file = fs::read_to_string(k.dir.join("include/config/kernel.release"));
    let file = file
        .ok()
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty());
    file.unwrap_or_else(|| {
        let config = fs::read_to_string(k.dir.join(".config")).unwrap_or_default();
        let header = config
            .lines()
            .take(8)
            .find_map(|l| l.strip_prefix("# Linux/"));
        let version = header.and_then(|h| h.split_whitespace().nth(1));
        version.unwrap_or_default().to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::Problems;

    /// A live tree with the fixture build beside it: the driver the kernel bound first, then the
    /// build's driver without what the build compiled or its module, and the symbols' values
    /// from the live tree's /proc/config.gz in place of the build's .config. A node that code
    /// sets up at boot is not one without a driver, in its driver line or in a sentence. A node
    /// with no device has only its driver section.
    #[test]
    fn live_tree_with_its_build() {
        let dtb = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/linux/used-by/build/arch/arm/boot/dts/acme.dtb"
        );
        let serial = crate::live::Device {
            node: "/serial@1000".into(),
            name: "1000.serial".into(),
            driver: Some("acme-uart".into()),
        };
        let idle = |node: &str, name: &str| crate::live::Device {
            node: node.into(),
            name: name.into(),
            driver: None,
        };
        let snap = crate::live::Snapshot {
            read_at: std::time::SystemTime::UNIX_EPOCH,
            fdt: fs::read(dtb).unwrap(),
            // Devices no driver holds: code sets up the timer and the syscon at boot, while the
            // clock controller's code expects a driver too.
            devices: vec![
                serial,
                idle("/timer", "timer"),
                idle("/syscon@6000", "6000.syscon"),
                idle("/clock-controller@5000", "5000.clock-controller"),
            ],
            deferred: Some(Vec::new()),
            config: Some("CONFIG_ACME_UART=m\n".into()),
            pins: Default::default(),
            modules: Default::default(),
        };
        let l = crate::live::Live {
            source: "ssh:board".into(),
            snap,
            labels: Default::default(),
            build: None,
            boot: Default::default(),
            log: None,
        };
        let mut p = Project::with_live(l, Path::new(dtb), &Default::default()).unwrap();
        load(&mut p);
        let uart = p.find("/serial@1000").unwrap();
        let k = kconfig(&p, uart).unwrap().kernel.unwrap();
        assert_eq!(k.values, Some("/proc/config.gz"));
        assert_eq!(k.symbols[0].name, "ACME_UART");
        assert!(matches!(&k.symbols[0].value, Value::Set { value, .. } if value == "m"));
        let c = report::context(&p, uart, &[]);
        assert_eq!(c.driver[0].driver.as_deref(), Some("acme-uart"));
        let item = &c.sections[0].groups[0].items[0];
        assert_eq!((item.parts.len(), item.note.as_str()), (0, ""));
        let words = |key| report::context(&p, p.find(key).unwrap(), &[]).driver[0].words("");
        assert_eq!(words("/timer"), "timer set up at boot by TIMER_OF_DECLARE");
        assert_eq!(
            words("/syscon@6000"),
            "6000.syscon set up at boot by syscon"
        );
        let clk = "5000.clock-controller has no driver";
        assert_eq!(words("/clock-controller@5000"), clk);
        // A syscon set up at boot has no driver to miss; with nothing to set it up, it has.
        let syscon = |p: &Project| report::context(p, p.find("/syscon@6000").unwrap(), &[]).summary;
        assert_eq!(syscon(&p), None);
        p.live.as_mut().unwrap().boot.remove("/syscon@6000");
        let none = "No driver in the kernel tree matches acme,syscfg or syscon.";
        assert_eq!(syscon(&p).as_deref(), Some(none));
        let card = report::context(&p, p.find("/card@3000").unwrap(), &[]);
        assert_eq!(card.driver[0].state, crate::live::Mark::NoDevice);
        assert_eq!(card.summary, None);
        let mmc = p.find("/mmc@2000").unwrap();
        // The build's .config has ACME_MMC=y; the live one leaves it out.
        let k = kconfig(&p, mmc).unwrap().kernel.unwrap();
        assert_eq!(k.symbols[0].value, Value::Absent);
        let c = report::context(&p, mmc, &[]);
        let items: Vec<_> = (c.sections.iter())
            .flat_map(|s| &s.groups)
            .flat_map(|g| &g.items)
            .map(|i| i.note.as_str())
            .collect();
        assert_eq!(items, ["AMBA id 0x00341181 (arm,primecell-periphid)"]);
    }

    /// The fixture build's nodes: a driver whose earlycon entry is left out, an AMBA device by
    /// its id, one whose id no table read matches, and a compatible only code names, which no
    /// driver matches.
    #[test]
    fn fixture_nodes() {
        let dtb = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/linux/used-by/build/arch/arm/boot/dts/acme.dtb"
        );
        let mut p = Project::open(Path::new(dtb), None, &Default::default()).unwrap();
        load(&mut p);
        let context = |key: &str| {
            let n = p.find(key).unwrap();
            let x = report::context(&p, n, &[]);
            let items = x
                .sections
                .iter()
                .flat_map(|s| &s.groups)
                .flat_map(|g| &g.items);
            let items = items.map(|i| format!("{}  {}", i.what, i.note));
            (
                x.summary.clone().unwrap_or_default(),
                items.collect::<Vec<_>>(),
            )
        };
        let uart = context("/serial@1000").1;
        assert_eq!(uart.len(), 1, "{uart:?}");
        assert!(uart[0].starts_with("acme-uart.c:6"), "{uart:?}");
        let amba = "built · AMBA id 0x00341181 (arm,primecell-periphid)";
        assert_eq!(context("/mmc@2000").1, [format!("mmc-core.c:12  {amba}")]);
        let none = "An AMBA device: no amba_id table that dtective reads matches its peripheral id \
                    0x000bb999.";
        assert_eq!(context("/trace@4000"), (none.into(), vec![]));
        let named = "mmc-core.c:23  \"acme,mmc-legacy\"".to_string();
        let none = "No driver in the kernel tree matches acme,mmc-legacy.";
        assert_eq!(context("/card@3000"), (none.into(), vec![named]));
    }

    /// Why a driver is not built, on a small kernel tree: a dependency that is off, one that no
    /// Kconfig file of the architecture defines beside `|| COMPILE_TEST`, a symbol only a Makefile
    /// names, a driver set to y in a directory entered only with a symbol that only an off symbol
    /// selects, a symbol named twice in a condition, and none of it for drivers that are built in
    /// or modules, or for the Makefile line of a symbol the driver selects. A live tree with its
    /// build takes the values of `/proc/config.gz`.
    #[test]
    fn why_not_built() {
        let dtb = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/linux/kconfig-trace/build/arch/arm/boot/dts/acme.dtb"
        );
        let mut p = Project::open(Path::new(dtb), None, &Default::default()).unwrap();
        load(&mut p);
        let chain = |key: &str| {
            let k = kconfig(&p, p.find(key).unwrap()).unwrap().kernel.unwrap();
            let steps = (k.symbols[0].chain.iter()).map(|s| {
                let s = &s.step;
                let why = s.why.as_deref().unwrap_or("");
                let file = s.file.file_name().unwrap().to_string_lossy();
                format!(
                    "{} {:?} {} {} {file}:{} {why}",
                    s.depth, s.via, s.cond, s.holds, s.line
                )
            });
            steps.collect::<Vec<_>>()
        };
        let none: [&str; 0] = [];
        assert_eq!(chain("/serial@1000"), none);
        assert_eq!(chain("/i2c@2000"), none);
        assert_eq!(
            chain("/clock-controller@3000"),
            [
                "0 DependsOn ARCH_OTHER || COMPILE_TEST false Kconfig:13 ",
                "1 Needs ARCH_OTHER false Kconfig:13 no arm Kconfig defines it",
                "1 Needs COMPILE_TEST false Kconfig:2 nothing selects it",
            ]
        );
        // The Makefile line entering can/ waits for CAN too, which the menu already names.
        assert_eq!(
            chain("/can@4000"),
            [
                "0 DependsOn ARM true Kconfig:2 ",
                "0 Menuconfig CAN false Kconfig:18 nothing selects it",
            ]
        );
        assert_eq!(
            chain("/new@5000"),
            ["0 Needs ACME_NEW false Makefile:2 no arm Kconfig defines it"]
        );
        let entered = "obj-$(CONFIG_ACME_TSENS) += acme/ · only ACME_TSENS_SPI selects it";
        assert_eq!(
            chain("/alarm@6000"),
            [format!("0 Makefile ACME_TSENS false Makefile:3 {entered}")]
        );
        // A symbol named twice in a condition shows once.
        assert_eq!(
            chain("/wifi@7000"),
            [
                "0 DependsOn SPI || (COMPILE_TEST && SPI=n) false Kconfig:7 ",
                "1 Needs SPI false Kconfig:15 nothing selects it",
                "1 Needs COMPILE_TEST false Kconfig:2 nothing selects it",
            ]
        );
        // Built drivers keep their JSON.
        let n = report::node(
            &p,
            p.find("/serial@1000").unwrap(),
            None,
            &Problems::default(),
        );
        let json = serde_json::to_value(&n.kconfig).unwrap();
        assert!(
            json["kernel"]["symbols"][0].get("chain").is_none(),
            "{json}"
        );
        let snap = crate::live::Snapshot {
            read_at: std::time::SystemTime::UNIX_EPOCH,
            fdt: fs::read(dtb).unwrap(),
            devices: Vec::new(),
            deferred: None,
            config: Some("CONFIG_COMPILE_TEST=y\n".into()),
            pins: Default::default(),
            modules: Default::default(),
        };
        let l = crate::live::Live {
            source: "ssh:board".into(),
            snap,
            labels: Default::default(),
            build: None,
            boot: Default::default(),
            log: None,
        };
        let mut p = Project::with_live(l, Path::new(dtb), &Default::default()).unwrap();
        load(&mut p);
        let clk = p.find("/clock-controller@3000").unwrap();
        let k = kconfig(&p, clk).unwrap().kernel.unwrap();
        assert_eq!(k.values, Some("/proc/config.gz"));
        let steps: Vec<_> = (k.symbols[0].chain.iter())
            .map(|s| (s.step.cond.as_str(), s.step.holds))
            .collect();
        assert_eq!(steps, [("ARCH_OTHER || COMPILE_TEST", true)]);
    }

    /// Why a driver is not built on the real builds beside the multi_v7 one: on arm64 one for
    /// PowerPC SoCs, and on 5.10 one in a directory entered only with another driver on.
    #[test]
    fn why_not_built_on_real_builds() {
        let Some(build) = crate::kernel::linux_build() else {
            return;
        };
        let cases = [
            (
                "arm64-defconfig",
                "freescale/fsl-ls1028a-kontron-sl28-var4.dtb",
                "EDAC_MPC85XX",
                "needs FSL_SOC: no arm64 Kconfig defines it",
            ),
            (
                "arm-multi_v7-5.10",
                "qcom-msm8974-sony-xperia-honami.dtb",
                "QCOM_SPMI_TEMP_ALARM",
                "makefile QCOM_TSENS: obj-$(CONFIG_QCOM_TSENS) += qcom/",
            ),
        ];
        for (dir, dtb, name, want) in cases {
            let Some(k) = crate::kernel::at(&build.with_file_name(dir)) else {
                continue;
            };
            let dtb = k.dir.join("arch").join(&k.arch).join("boot/dts").join(dtb);
            let mut p = Project::open(&dtb, None, &crate::config::Zephyr::default()).unwrap();
            load(&mut p);
            let steps: Vec<String> = (p.merged.walk())
                .filter_map(|n| kconfig(&p, n)?.kernel)
                .flat_map(|k| k.symbols)
                .filter(|s| s.name == name)
                .flat_map(|s| s.chain)
                .filter(|s| !s.step.holds)
                .map(|s| {
                    let via = serde_json::to_value(s.step.via).unwrap();
                    let why = s.step.why.unwrap_or_default();
                    format!("{} {}: {why}", via.as_str().unwrap(), s.step.cond)
                })
                .collect();
            assert!(
                steps.iter().any(|s| s.starts_with(want)),
                "{dtb:?}: {steps:?}"
            );
        }
    }

    /// The MP135F-DK nodes of the mockups on the multi_v7 build, as `dtective node` reports them.
    #[test]
    fn mp135_nodes() {
        let Some(build) = crate::kernel::linux_build() else {
            return;
        };
        let dtb = build.join("arch/arm/boot/dts/st/stm32mp135f-dk.dtb");
        let mut p = Project::open(&dtb, None, &crate::config::Zephyr::default()).unwrap();
        load(&mut p);
        let problems = Problems::default();
        let node = |key: &str| {
            let n = p.find(key).unwrap();
            let r = report::node(&p, n, None, &problems);
            serde_json::to_value((&r.kconfig, &r.context)).unwrap()
        };
        let symbol = |v: &serde_json::Value| v[0]["kernel"]["symbols"][0].clone();
        let item = |v: &serde_json::Value, s: usize| v[1]["sections"][s]["groups"][0].clone();

        let eth = node("ethernet1");
        assert_eq!(symbol(&eth)["name"], "DWMAC_STM32");
        assert_eq!(
            symbol(&eth)["entry"]["place"],
            "drivers/net/ethernet/stmicro/stmmac/Kconfig:265"
        );
        assert_eq!(
            symbol(&eth)["from"]["text"],
            "obj-$(CONFIG_DWMAC_STM32) += dwmac-stm32.o"
        );
        assert_eq!(item(&eth, 0)["items"][0]["what"], "dwmac-stm32.c:665");
        assert_eq!(item(&eth, 0)["items"][0]["note"], "built");
        assert_eq!(item(&eth, 1)["items"][0]["note"], "no driver matches it");
        assert_eq!(item(&eth, 2)["items"][0]["what"], "stmmac_platform.c:396");

        let dcmipp = node("dcmipp");
        assert_eq!(symbol(&dcmipp)["value"]["value"], "m");
        assert_eq!(
            item(&dcmipp, 0)["items"][0]["parts"][0],
            "module stm32-dcmipp.ko"
        );

        let goodix = node("goodix");
        assert_eq!(symbol(&goodix)["value"]["state"], "not_set");
        // Its conditions all hold: it is just not set.
        let chain = symbol(&goodix)["chain"].as_array().unwrap().clone();
        let conds: Vec<_> = chain.iter().map(|s| (&s["cond"], &s["holds"])).collect();
        assert_eq!(chain.len(), 4, "{conds:?}");
        assert!(chain.iter().all(|s| s["holds"] == true), "{conds:?}");
        assert_eq!(chain[1]["place"], "drivers/input/touchscreen/Kconfig:5");
        assert_eq!(symbol(&goodix)["why"], "all conditions hold");
        assert_eq!(item(&goodix, 0)["items"][0]["note"], "not built");

        let crc = node("crc1");
        assert!(crc[0]["kernel"]["symbols"].as_array().unwrap().is_empty());
        let none = "No driver in the kernel tree matches st,stm32f7-crc.";
        assert_eq!(crc[1]["summary"], none);

        // The SD card binds by its AMBA peripheral id, which no match table names.
        let sd = node("sdmmc1");
        assert_eq!(symbol(&sd)["name"], "MMC_ARMMMCI");
        let what = &item(&sd, 0)["items"][0];
        assert_eq!(what["what"], "mmci.c:2657");
        assert!(
            what["note"]
                .as_str()
                .unwrap()
                .starts_with("built · AMBA id 0x20253180")
        );
    }
}
