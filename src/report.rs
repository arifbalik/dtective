//! Everything dtective knows about a node or about the whole build, as data that serializes. The
//! TUI lays these reports out and colours them; the command line prints them as text or JSON.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::ptr;

use serde::Serialize;

pub use crate::api::{api, macros};
use crate::blob;
use crate::check::{Check, Edit, Problem, Severity};
use crate::conflict::{self, Claim};
use crate::explain::{self, Explained};
use crate::kconfig::{self, Value, Why};
use crate::kind::{self, Family};
use crate::linux_binding::Shown;
use crate::live;
use crate::project::{Note, Project, Tree};
use crate::source::{Node, Origin, Property, squash};
use crate::tooling::Run;
use crate::usage::{How, Use};

/// What dtective shows about one node.
#[derive(Serialize)]
pub struct NodeReport {
    pub path: String,
    pub labels: Vec<String>,
    pub status: String,
    pub compatible: Vec<String>,
    pub kind: Option<kind::Kind>,
    /// The controller the node sits on, as people name it.
    pub bus: Option<String>,
    pub binding: Binding,
    pub files: Files,
    pub kconfig: Kconfig,
    pub context: Context,
    pub macros: Option<Macros>,
    pub api: Option<Api>,
    pub problems: Vec<ProblemRow>,
}

/// The node at `n` with everything about it; `prop` is the property asked about, whose binding
/// entry the binding summary adds.
pub fn node(p: &Project, n: &Node, prop: Option<&str>, problems: &Problems) -> NodeReport {
    let chain = p.merged.chain(&p.merged.path_at(n.row));
    let kind = p.kinds().get(&n.path).cloned();
    let bus = kind.as_ref().and_then(|k| k.bus.as_ref()).map(|(b, _)| {
        let named = p.merged.find_path(b).map_or(b.as_str(), who);
        named.to_string()
    });
    NodeReport {
        path: n.path.clone(),
        labels: n.labels.clone(),
        status: n.status().to_string(),
        compatible: n.compatibles().map(String::from).collect(),
        kind,
        bus,
        binding: binding_of(p, &chain, prop),
        files: sources(p, n),
        kconfig: kconfig(p, n),
        context: context(p, n, &p.uses_of(n)),
        macros: macros(p, n, prop),
        api: api(p, n, prop),
        problems: (problems.rows.iter())
            .filter(|r| r.node == n.path)
            .cloned()
            .collect(),
    }
}

/// What the `DT_` macros expand to for a node, from the build's `devicetree_generated.h`.
#[derive(Serialize)]
pub struct Macros {
    /// The node identifier, `DT_N_S_soc_S_serial_40004400`.
    pub id: String,
    /// The other names for it: `DT_N_NODELABEL_…`, `DT_N_ALIAS_…`, `DT_N_INST_…`, `DT_CHOSEN_…`.
    pub names: Vec<String>,
    /// `_ORD` and `_EXISTS`.
    pub node: Vec<Define>,
    /// Every macro of the property asked about.
    pub prop: Vec<Define>,
}

/// One `#define`.
#[derive(Serialize)]
pub struct Define {
    pub name: String,
    pub value: String,
}

/// The node as C code names it through Zephyr's devicetree API, with what the macros expand to in
/// the build's `devicetree_generated.h`, and as CMake names it through the `dt_*` functions of
/// Zephyr's `extensions.cmake`, with what they return.
#[derive(Serialize)]
pub struct Api {
    /// The ways to name the node; the first is the one `node` stands for in `prop`. Then come its
    /// other labels and aliases, its instances, its path, `ord N`, its chosen names, and
    /// `DEVICE_DT_GET(node)` when it is a device.
    pub names: Vec<String>,
    /// The macros C code writes for the property asked about.
    pub prop: Vec<Call>,
    /// The same macros one entry per row, when they are more than [`ROWS`].
    pub table: Option<Table>,
    /// The CMake calls that set `node` to the node's path; the first is the one `${node}` in
    /// `cmake` stands for.
    pub cmake_names: Vec<Call>,
    /// The CMake calls for the property asked about; none for a phandle-array or a map, which
    /// CMake cannot read.
    pub cmake: Vec<Call>,
    /// The same calls one entry per row, when they are more than [`ROWS`].
    pub cmake_table: Option<Table>,
}

/// Past this many rows, the helpers of a property with entries show one entry per row.
pub const ROWS: usize = 8;

/// An API macro and its value; `node` is the path of the node the value names.
#[derive(Serialize, Clone)]
pub struct Call {
    pub call: String,
    pub value: Option<String>,
    pub node: Option<String>,
}

/// The helpers of a property one entry per row: `len` counts the entries, `shapes` are the macros
/// with `i` for the entry index, `columns` name the cells of a row.
#[derive(Serialize)]
pub struct Table {
    pub len: Call,
    pub shapes: Vec<String>,
    pub columns: Vec<String>,
    /// The column that names a node, PARENT or CTLR.
    pub link: Option<usize>,
    pub rows: Vec<Entry>,
}

/// One entry of a [`Table`]: its cells, the node it names, the name its source gives it, such
/// as `A0` for `ARDUINO_HEADER_R3_A0`, and its macros in full.
#[derive(Serialize, Default)]
pub struct Entry {
    pub cells: Vec<String>,
    pub node: Option<String>,
    pub source: Option<String>,
    pub calls: Vec<Call>,
}

impl Api {
    /// The macros of entry `i` of the table with `node` replaced by the node's first name, the
    /// one naming a node first, then the others in turn.
    pub fn entry_calls(&self, i: usize) -> Vec<String> {
        let (Some(t), Some(name)) = (&self.table, self.names.first()) else {
            return Vec::new();
        };
        let Some(e) = t.rows.get(i) else {
            return Vec::new();
        };
        let fill = |c: &Call| c.call.replacen("(node", &format!("({name}"), 1);
        let mut calls: Vec<String> = e.calls.iter().map(fill).collect();
        calls.rotate_left(e.calls.iter().position(|c| c.node.is_some()).unwrap_or(0));
        calls
    }
}

pub use crate::check::who;

/// A standard bus of the devicetree specification, which Zephyr maps through `ranges` and has
/// no binding or Kconfig symbol for.
pub fn standard_bus(compatible: &str) -> bool {
    compatible == "simple-bus"
}

// ---- binding ----

/// The node's binding: its file with the includes, the properties it declares itself, and what
/// it says of the property asked about; else why the node has none.
#[derive(Serialize)]
pub struct Binding {
    pub file: Option<PathBuf>,
    /// Why there is no binding.
    pub none: Option<String>,
    pub child_of: Option<ChildOf>,
    pub includes: Vec<Include>,
    /// Includes that did not load.
    pub missing: Vec<String>,
    pub required: Vec<String>,
    pub optional: Vec<String>,
    pub property: Option<PropertyInfo>,
}

/// The ancestor whose binding's child-binding a binding is.
#[derive(Serialize)]
pub struct ChildOf {
    /// The ancestor's compatible.
    pub compatible: String,
    /// How many levels up the ancestor is.
    pub depth: usize,
}

/// A binding file a binding includes, and where it is when it loaded.
#[derive(Serialize)]
pub struct Include {
    pub name: String,
    pub file: Option<PathBuf>,
}

/// What a binding says of one property.
#[derive(Serialize)]
pub struct PropertyInfo {
    pub name: String,
    /// The include it comes from.
    pub from: Option<String>,
    pub choices: Vec<String>,
    /// The first sentence of its description.
    pub about: Option<String>,
}

/// The binding of the last of `nodes` (root first), the property `prop` asked about.
pub fn binding_of(p: &Project, nodes: &[&Node], prop: Option<&str>) -> Binding {
    let n = nodes.last().expect("a node");
    let mut out = Binding {
        file: None,
        none: None,
        child_of: None,
        includes: Vec::new(),
        missing: Vec::new(),
        required: Vec::new(),
        optional: Vec::new(),
        property: None,
    };
    if !p.zephyr() {
        return kernel_binding(p, nodes, prop, out);
    }
    let Some(b) = p.node_binding(n) else {
        // The root's compatibles name the board and SoC, which never have a binding.
        out.none = (n.path != "/").then(|| no_binding(n, nodes.len()));
        return out;
    };
    // The last node above with a compatible, when it is not the node itself.
    let owner = (nodes.iter().rev().enumerate()).find(|(_, n)| n.compatibles().next().is_some());
    if let Some((depth @ 1.., o)) = owner {
        let compatible = o.compatibles().next().unwrap_or_default().into();
        out.child_of = Some(ChildOf { compatible, depth });
    }
    out.includes = (b.includes.iter())
        .map(|i| Include {
            name: i.clone(),
            file: p.binding_index.file(i).cloned(),
        })
        .collect();
    for (name, s) in b.properties.iter().filter(|(_, s)| s.from.is_none()) {
        match s.required {
            true => out.required.push(name.clone()),
            false => out.optional.push(name.clone()),
        }
    }
    out.property = prop.and_then(|c| property_info(&b, c));
    (out.file, out.missing) = (Some(b.path), b.missing);
    out
}

/// What binding `b` says of property `name`.
fn property_info(b: &crate::binding::Binding, name: &str) -> Option<PropertyInfo> {
    let spec = b.properties.get(name)?;
    Some(PropertyInfo {
        name: name.into(),
        from: spec.from.clone(),
        choices: spec
            .choices
            .iter()
            .flatten()
            .map(|v| v.to_string())
            .collect(),
        about: spec.description.as_deref().map(sentence),
    })
}

/// [`binding_of`] on a tree that is not Zephyr's: the kernel schema, with the files it refers to
/// and what it says of `prop`, a legacy `.txt` file, else why there is none; nothing without a
/// kernel tree. The schemas spread a device's properties over files, so none are listed, and
/// references into the dtschema package go unsaid.
fn kernel_binding(p: &Project, nodes: &[&Node], prop: Option<&str>, mut out: Binding) -> Binding {
    let Some(linux) = p.linux_bindings() else {
        return out;
    };
    let (n, above) = nodes.split_last().expect("a node");
    match linux.of(n, above) {
        Some(Shown::Schema(f)) => {
            let b = &f.binding;
            let include = |rel: &String| Include {
                name: rel.rsplit('/').next().unwrap_or(rel).into(),
                file: Some(linux.root.join(rel)),
            };
            out.includes = b.includes.iter().map(include).collect();
            out.property = prop.and_then(|c| property_info(b, c));
            out.file = Some(b.path.clone());
        }
        Some(Shown::Legacy(path)) => out.file = Some(path.to_owned()),
        // Depth 1, since a kernel schema describes a node without a compatible inside its
        // parent's schema, not in a child-binding.
        None => out.none = (n.path != "/").then(|| no_binding(n, 1)),
    }
    out
}

/// The first sentence of a description: up to a full stop and a space that does not end "e.g."
/// or "i.e.", its lines joined.
fn sentence(d: &str) -> String {
    let d = squash(d);
    let end = (d.match_indices(". ").map(|(i, _)| i + 1))
        .find(|&i| !d[..i].ends_with(".e.") && !d[..i].ends_with(".g."));
    d[..end.unwrap_or(d.len())].to_string()
}

/// Why the node has no binding, in one line.
fn no_binding(n: &Node, depth: usize) -> String {
    match n.compatibles().next() {
        _ if n.compatibles().any(standard_bus) => "no binding: a standard bus needs none".into(),
        Some(c) => format!("no binding found for {c}"),
        None if depth > 1 => {
            "no binding: no compatible, and the parent's has no child-binding".into()
        }
        None => "no binding: no compatible".into(),
    }
}

// ---- sources ----

/// The files that write the node, in build order, and the merged node the build generated.
#[derive(Serialize, Clone, Default)]
pub struct Files {
    pub layers: Vec<Layer>,
    /// The merged node in `zephyr.dts`, when other files built it.
    pub merged: Option<Origin>,
    /// Where the layers came from when not the opened tree itself, such as a live tree's
    /// `--build`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

/// One file's block of the node and what it changes from the values the blocks above it left.
#[derive(Serialize, Clone)]
pub struct Layer {
    pub file: PathBuf,
    pub line: usize,
    /// The file relative to the workspace, and the line.
    pub place: String,
    pub added: Vec<Write>,
    pub changed: Vec<Write>,
    pub deleted: Vec<Write>,
    /// The problems that point into this block.
    pub problems: Vec<LayerProblem>,
}

/// A problem that points into a block.
#[derive(Serialize, Clone)]
pub struct LayerProblem {
    pub severity: Severity,
    pub message: String,
}

/// A property a block writes: its value before and after, as written; `in_effect` when no
/// later block changes it.
#[derive(Serialize, Clone)]
pub struct Write {
    pub name: String,
    pub old: Option<String>,
    pub new: Option<String>,
    pub in_effect: bool,
}

/// Each block that writes node `n`, with what it changes; a write that keeps the value is left
/// out, and so is a later block that changes nothing.
pub fn sources(p: &Project, n: &Node) -> Files {
    // A blob alone has no blocks to show; a live tree with --build shows the build's.
    let from_build = p.live.as_ref().and_then(|l| l.build.as_ref()).is_some();
    if p.tree == Tree::Blob && !from_build {
        return Files::default();
    }
    let layers = p.built.layers(&p.merged, &n.path);
    // A problem goes on the last block of its file that starts at or above its line.
    let on = |i: usize, o: &Origin| {
        let mine = |l: &crate::source::Layer| l.file == p.full(&o.file) && l.line <= o.line;
        mine(&layers[i]) && !layers[i + 1..].iter().any(mine)
    };
    let problems: Vec<&Problem> = p.all_problems().filter(|q| q.node == n.path).collect();
    let value = |q: &Property| {
        let o = q.origin.as_ref();
        let v = o.and_then(|o| p.as_written(&o.file, o.line, &q.name));
        v.unwrap_or_else(|| squash(&q.raw))
    };
    let write = |name: &str, old: Option<&Property>, new: Option<&Property>| Write {
        name: name.into(),
        old: old.map(value),
        new: new.map(value),
        in_effect: false,
    };
    let (mut now, mut last, mut out) = (HashMap::new(), HashMap::new(), Vec::new());
    for (i, l) in layers.iter().enumerate() {
        let mut s = Layer {
            file: l.file.clone(),
            line: l.line,
            place: format!("{}:{}", p.rel(&l.file), l.line),
            added: Vec::new(),
            changed: Vec::new(),
            deleted: Vec::new(),
            problems: (problems.iter())
                .filter(|q| q.at.as_ref().is_some_and(|o| on(i, o)))
                .map(|q| LayerProblem {
                    severity: q.severity,
                    message: q.message.clone(),
                })
                .collect(),
        };
        for q in &l.props {
            match now.insert(q.name.as_str(), q) {
                None => s.added.push(write(&q.name, None, Some(q))),
                Some(old) if squash(&old.raw) == squash(&q.raw) => continue,
                Some(old) => s.changed.push(write(&q.name, Some(old), Some(q))),
            }
            last.insert(q.name.as_str(), out.len());
        }
        for d in &l.deleted {
            if let Some(old) = now.remove(d.as_str()) {
                s.deleted.push(write(d, Some(old), None));
                last.insert(d.as_str(), out.len());
            }
        }
        // A later block that changes nothing, such as a dtsi included twice, is left out.
        let changes = [&s.added, &s.changed, &s.deleted]
            .iter()
            .any(|w| !w.is_empty());
        if i == 0 || changes || !s.problems.is_empty() {
            out.push(s);
        }
    }
    for (name, i) in last {
        let l = &mut out[i];
        for w in [&mut l.added, &mut l.changed, &mut l.deleted]
            .into_iter()
            .flatten()
        {
            w.in_effect |= w.name == name;
        }
    }
    // dtc's annotated text of a kernel build's blob has no lines to name.
    let other = layers.iter().any(|l| l.file != p.dts) && p.tree == Tree::Dts;
    let merged = other.then(|| Origin {
        file: p.dts.clone(),
        line: n.row + 1,
    });
    let from = (from_build && !out.is_empty()).then(|| {
        let name = p
            .live
            .as_ref()
            .and_then(|l| l.build.as_deref())
            .and_then(|b| b.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "build".into());
        format!("from {name}")
    });
    Files {
        layers: out,
        merged,
        from,
    }
}

// ---- Kconfig ----

/// The Kconfig symbols of a node: its drivers or why none is built, the symbols the devicetree
/// switches for it, and the `DT_HAS` symbols it comes from; `note` when there is no link to show.
#[derive(Serialize, Default)]
pub struct Kconfig {
    pub note: Option<Note>,
    pub drivers: Vec<Driver>,
    pub switches: Vec<Switched>,
    pub symbols: Vec<DtHas>,
    /// Every `DT_HAS` symbol of the node, the root's too, with the entries that name it in full.
    pub entries: Vec<Entries>,
    /// Why the node gets no device, besides a status that is not okay.
    pub why: Vec<String>,
    /// A kernel tree's drivers in place of the rest.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel: Option<crate::linux_used::Kconfig>,
}

/// A Kconfig symbol where it is defined, with its prompt and `.config` value.
#[derive(Serialize)]
pub struct Symbol {
    pub name: String,
    pub file: PathBuf,
    pub line: usize,
    /// The file relative to the workspace, and the line.
    pub place: String,
    pub prompt: Option<String>,
    pub value: Value,
}

/// One line of the drivers part. The TUI marks them ● built, ○ no device, ✗ not built.
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Driver {
    /// A driver the build compiles; `needed` when another driver depends on it, as on a menu.
    Built { symbol: Symbol, needed: bool },
    /// The driver is built for `others`, but this node is disabled and gets no device.
    NoDevice { node: String, others: Vec<String> },
    /// The node is disabled and no okay node has the compatible, so no driver is built.
    Unused { node: String, compatible: String },
    /// A driver that is not built: its conditions down to what keeps it off, and the line that
    /// turns it on. `disabled` names the node when it is disabled too.
    NotBuilt {
        name: String,
        symbol: Option<Symbol>,
        chain: Vec<Step>,
        disabled: Option<String>,
        fix: Option<ConfigFix>,
    },
    /// No Kconfig symbol of the build depends on the node's `DT_HAS` symbols.
    NoSymbol { symbols: usize },
}

/// The settings that build a driver, and the file they go in.
#[derive(Serialize)]
pub struct ConfigFix {
    /// `CONFIG_X=y`, one per symbol.
    pub settings: Vec<String>,
    pub file: String,
}

/// A link in the chain of a driver that is not built, with its place: the file relative to the
/// workspace, and the line.
#[derive(Serialize)]
pub struct Step {
    #[serde(flatten)]
    pub step: kconfig::Step,
    pub place: String,
}

/// A symbol the devicetree switches for the node (▲), and how many more have the same reason.
#[derive(Serialize)]
pub struct Switched {
    pub name: String,
    pub file: PathBuf,
    pub line: usize,
    pub value: Value,
    pub why: String,
    pub more: usize,
}

/// A `DT_HAS_<compatible>_ENABLED` symbol of the node; `note` says why the build has none.
#[derive(Serialize)]
pub struct DtHas {
    pub name: String,
    pub compatible: String,
    pub generated: bool,
    pub value: Value,
    pub note: Option<String>,
}

/// A `DT_HAS` symbol and the Kconfig entries that name it.
#[derive(Serialize)]
pub struct Entries {
    #[serde(flatten)]
    pub symbol: DtHas,
    /// Whether an okay node has the compatible.
    pub enabled: bool,
    pub symbols: Vec<FullEntry>,
}

/// A Kconfig entry with its prompt and its `depends on`, `default`, `select` and `if` lines.
#[derive(Serialize)]
pub struct FullEntry {
    #[serde(flatten)]
    pub symbol: Symbol,
    pub attrs: Vec<Attr>,
}

/// A line of a Kconfig entry; `place` when another file holds it.
#[derive(Serialize)]
pub struct Attr {
    pub text: String,
    pub place: Option<String>,
}

/// The node's Kconfig link.
pub fn kconfig(p: &Project, n: &Node) -> Kconfig {
    if let Some(k) = crate::linux_used::kconfig(p, n) {
        return k;
    }
    let index = match p.kconfig_for(n) {
        Ok(i) => i,
        Err(note) => {
            let note = Some(note);
            return Kconfig {
                note,
                ..Kconfig::default()
            };
        }
    };
    let mut r = index.report(&p.merged, n);
    let symbol = |s: &kconfig::Symbol, value: &Value| Symbol {
        name: s.name.clone(),
        file: s.file.clone(),
        line: s.line,
        place: format!("{}:{}", p.rel(&s.file), s.line),
        prompt: s.prompt.clone(),
        value: value.clone(),
    };
    let entries = (r.links.iter())
        .map(|l| Entries {
            symbol: dt_has(l),
            enabled: l.enabled,
            symbols: (l.symbols.iter())
                .map(|(s, v)| FullEntry {
                    symbol: symbol(s, v),
                    attrs: (s.attrs.iter())
                        .map(|a| Attr {
                            text: a.text.clone(),
                            place: a.file.as_ref().map(|f| format!("{}:{}", p.rel(f), a.line)),
                        })
                        .collect(),
                })
                .collect(),
        })
        .collect();
    // A disabled status shows in the tree and the Text block.
    let why = (r.why.iter())
        .filter(|w| !matches!(w, Why::Disabled { .. }))
        .map(|w| w.to_string())
        .collect();
    if n.path == "/" {
        r.links.retain(|l| l.generated);
    }
    let drivers: Vec<_> = r.links.iter().flat_map(|l| l.drivers()).collect();
    // A driver another one depends on, such as the menu it sits in, is on the way.
    let on_way = |s: &kconfig::Symbol| drivers.iter().any(|(d, _)| d.waits_for(&s.name));
    let mut built: Vec<_> = drivers.iter().filter(|(_, v)| v.is_y()).collect();
    built.sort_by_key(|(s, _)| on_way(s));
    let mut out: Vec<Driver> = (built.iter())
        .map(|(s, v)| Driver::Built {
            symbol: symbol(s, v),
            needed: on_way(s),
        })
        .collect();
    let who = who(n).to_string();
    let conf = p.build().and_then(|b| b.conf_file.as_ref());
    let conf = conf
        .and_then(|c| c.file_name())
        .map(|c| c.to_string_lossy());
    for w in &r.why {
        out.push(match w {
            Why::Disabled { others, .. } if !built.is_empty() => Driver::NoDevice {
                node: who.clone(),
                others: others.clone(),
            },
            Why::NoOkayNode { compat, .. } => Driver::Unused {
                node: who.clone(),
                compatible: compat.clone(),
            },
            Why::DriverOff { name, value, unmet } => {
                let link = (r.links.iter()).find_map(|l| {
                    let d = l.drivers().find(|(s, _)| s.name == *name)?;
                    Some((d, &l.dt_has))
                });
                let chain = (link.into_iter())
                    .flat_map(|((s, _), dt)| index.chain(&p.merged, s, dt))
                    .collect::<Vec<_>>();
                // The symbols the chain waits for, else the driver's own when it is not set.
                let mut set = index.to_set(&p.merged, &chain);
                if set.is_empty() && unmet.is_empty() && matches!(value, Value::NotSet { .. }) {
                    set.push(name.clone());
                }
                let set: Vec<String> = set.iter().map(|s| format!("CONFIG_{s}=y")).collect();
                Driver::NotBuilt {
                    name: name.clone(),
                    symbol: link.map(|((s, v), _)| symbol(s, v)),
                    chain: (chain.into_iter())
                        .map(|step| Step {
                            place: format!("{}:{}", p.rel(&step.file), step.line),
                            step,
                        })
                        .collect(),
                    disabled: (!p.merged.resolve(n).okay()).then(|| who.clone()),
                    fix: (conf.as_ref())
                        .filter(|_| !set.is_empty())
                        .map(|c| ConfigFix {
                            settings: set,
                            file: c.to_string(),
                        }),
                }
            }
            _ => continue,
        });
    }
    let generated = r.links.iter().filter(|l| l.generated).count();
    if drivers.is_empty() && generated > 0 {
        out.push(Driver::NoSymbol { symbols: generated });
    }
    // The symbols the devicetree switches, those with the same reason once.
    let mut switches: Vec<Switched> = Vec::new();
    for s in index.switches(&p.merged, n, &r) {
        match switches.iter_mut().find(|o| o.why == s.why) {
            Some(o) => o.more += 1,
            None => switches.push(Switched {
                name: s.name,
                file: s.file,
                line: s.line,
                value: s.value,
                why: s.why,
                more: 0,
            }),
        }
    }
    Kconfig {
        note: None,
        drivers: out,
        switches,
        symbols: r.links.iter().map(dt_has).collect(),
        entries,
        why,
        kernel: None,
    }
}

fn dt_has(l: &kconfig::Link) -> DtHas {
    DtHas {
        name: l.dt_has.clone(),
        compatible: l.compat.clone(),
        generated: l.generated,
        value: l.value.clone(),
        note: (!l.generated).then(|| link_note(l)),
    }
}

/// Why a compatible has no `DT_HAS` symbol.
pub fn link_note(l: &kconfig::Link) -> String {
    match standard_bus(&l.compat) {
        true => format!(
            "not generated, not needed: {} is a standard bus with no binding or driver",
            l.compat
        ),
        false => format!(
            "not generated: DT_HAS symbols need a binding, and {} has none",
            l.compat
        ),
    }
}

// ---- context ----

/// What uses a node, in sections: its driver, objects, code and Kconfig lines, the build
/// tooling, other images, its devicetree dependencies and the nodes that reference it.
#[derive(Serialize)]
pub struct Context {
    /// Scans still running, or failed.
    pub notes: Vec<Note>,
    /// Why the node is not ready at boot: the chain to the first broken dependency, and the fix.
    pub not_ready: Vec<NotReady>,
    /// What the node lacks, when nothing but its dependencies uses it.
    pub summary: Option<String>,
    pub sections: Vec<Section>,
    /// A kernel tree's driver story: no sections from other uses, a shorter legend.
    #[serde(skip)]
    pub kernel: bool,
    /// On a live tree, what the kernel made of the node: its first section.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub driver: Vec<crate::live::Seen>,
    /// On a live tree without a kernel build, the modules that would drive the node.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<crate::live::Module>,
}

/// A dependency chain that keeps the node from being ready at boot, and its fix.
#[derive(Serialize)]
pub struct NotReady {
    /// The device, then each dependency down to the one that is not ready.
    pub chain: Vec<String>,
    /// Why the last one is not ready: `is disabled`.
    pub what: String,
    pub fix: String,
}

#[derive(Serialize)]
pub struct Section {
    pub title: &'static str,
    /// A section of the build tooling: CMake, the linker script, the flash runner, tests and
    /// samples, other images.
    pub tooling: bool,
    pub groups: Vec<Group>,
}

/// Uses in one directory, or with no directory for those that are not in a file.
#[derive(Serialize)]
pub struct Group {
    pub dir: Option<String>,
    pub items: Vec<Item>,
}

/// One use: how sure the match is, what it names, its parts and a note.
#[derive(Serialize)]
pub struct Item {
    pub mark: Mark,
    pub what: String,
    pub parts: Vec<String>,
    pub note: String,
    pub file: PathBuf,
    pub line: Option<usize>,
}

#[derive(Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    /// `=` an exact match.
    Exact,
    /// `~` a match by text.
    Text,
    /// `&` another node.
    Node,
    /// `○` a use that does not apply: a CMake call that does not run, a disabled image.
    NotRun,
    /// No mark: a compatible no driver matches, with why in the note.
    None,
}

/// Node `n`'s Context, from what uses it.
pub fn context(p: &Project, n: &Node, uses: &[Use]) -> Context {
    let mut notes = Vec::new();
    match &p.index {
        None if p.build().is_some() => notes.push(Note::new("scanning the build…")),
        Some(Err(e)) => notes.push(Note {
            text: e.clone(),
            error: true,
        }),
        Some(Ok(i)) if i.lto => notes.push(Note::new(
            "The objects are LTO bitcode, so which source defines or takes each device is not known.",
        )),
        _ => {}
    }
    if p.kconfig.is_none() && p.build().is_some() {
        notes.push(Note::new("Reading the Kconfig files."));
    }
    let mine = |q: &&Problem| q.kind == Check::Boot && q.node == n.path;
    let not_ready = (p.checks.iter().filter(mine))
        .filter_map(|q| {
            let (what, names) = q.chain.split_last()?;
            Some(NotReady {
                chain: names.to_vec(),
                what: what.clone(),
                fix: q.fix.clone(),
            })
        })
        .collect();
    let mut c = Context {
        notes,
        not_ready,
        summary: None,
        sections: Vec::new(),
        kernel: false,
        driver: p.live.as_ref().map(|l| l.seen(n)).unwrap_or_default(),
        modules: p.live.as_ref().map(|l| l.modules(n)).unwrap_or_default(),
    };
    // A live tree without a kernel build says what the kernel made of the node, and only that.
    if p.live_alone().is_some() {
        return c;
    }
    let graph = |u: &&Use| {
        matches!(
            u.how,
            How::Requires(_) | How::RequiredBy(_) | How::Image { .. }
        )
    };
    let kernel = crate::linux_used::context(p, n, uses, &mut c);
    if c.kernel {
        return c;
    }
    let scanned = !kernel && (p.index.is_some() || p.build().is_none());
    if scanned && uses.iter().all(|u| graph(&u)) {
        c.summary = Some(
            match (p.build(), uses.is_empty()) {
                (None, _) => {
                    "No other node refers to this one. Open a build directory to see the \
                     drivers, code and Kconfig lines that use it."
                }
                (Some(_), true) => {
                    "Nothing uses this node: no driver, compiled code, Kconfig line or other node."
                }
                (Some(_), false) => {
                    "No driver, compiled code, Kconfig line or other node uses this node; only \
                     its devicetree dependencies are below."
                }
            }
            .into(),
        );
        if uses.is_empty() {
            return c;
        }
    }
    let rank = |h: &How| match h {
        How::Driver { .. } => 0,
        How::Object => 1,
        How::Compat(_) => 2,
        How::Text(_) => 3,
        How::Kconfig(_) => 4,
        How::RequiredBy(_) => 5,
        How::Requires(_) => 6,
        How::Node { .. } => 7,
        // The build tooling's sections, after Kconfig.
        _ => 8,
    };
    let titles = [
        "implemented by",
        "used by (object reference)",
        "uses the compatible (sources and included headers)",
        "named in code",
        "Kconfig",
        "required by (devicetree dependency)",
        "requires (devicetree dependency)",
        "referenced by",
    ];
    let label = |path: &str| {
        let n = p.merged.find_path(path);
        n.and_then(|n| n.labels.first())
            .cloned()
            .unwrap_or_default()
    };
    // A file once, under the strongest way it uses the node.
    let mut listed: Vec<&Path> = Vec::new();
    for (k, title) in titles.into_iter().enumerate() {
        if k == 5 {
            c.sections.extend(tooling(p, uses));
        }
        let mut group: Vec<&Use> = (uses.iter())
            .filter(|u| rank(&u.how) == k && !listed.contains(&u.file.as_path()))
            .collect();
        if group.is_empty() {
            continue;
        }
        // Dependencies by node path, not in the build's dependency order.
        fn key(u: &Use) -> &str {
            match &u.how {
                How::Requires(p) | How::RequiredBy(p) => p,
                _ => "",
            }
        }
        group.sort_by(|a, b| {
            (a.subsystem(), &a.file, key(a)).cmp(&(b.subsystem(), &b.file, key(b)))
        });
        if k < 5 {
            listed.extend(group.iter().map(|u| u.file.as_path()));
        }
        let mut s = Section {
            title,
            tooling: false,
            groups: Vec::new(),
        };
        for u in group {
            let at = u.line.map(|l| format!(":{l}")).unwrap_or_default();
            let file = u.file.file_name().unwrap_or_default().to_string_lossy();
            let (what, note) = match &u.how {
                How::Driver { built } => (
                    format!("{file}{at}"),
                    if *built { "built" } else { "not built" }.into(),
                ),
                How::Object => (format!("{file}{at}"), String::new()),
                How::Requires(r) | How::RequiredBy(r) => (r.clone(), label(r)),
                How::Node { node, prop } => (format!("{node} {prop}"), at.replace(':', "line ")),
                How::Text(t) | How::Compat(t) | How::Kconfig(t) => {
                    (format!("{file}{at}"), squash(t))
                }
                _ => continue,
            };
            let in_file = !matches!(
                u.how,
                How::Node { .. } | How::Requires(_) | How::RequiredBy(_)
            );
            let dir = in_file.then(|| p.rel(u.subsystem()));
            let mark = match &u.how {
                How::Node { .. } => Mark::Node,
                h if h.exact() => Mark::Exact,
                _ => Mark::Text,
            };
            let item = Item {
                mark,
                what,
                parts: Vec::new(),
                note,
                file: u.file.clone(),
                line: u.line,
            };
            add(&mut s.groups, dir, item);
        }
        c.sections.push(s);
    }
    c
}

/// `item` added to the last of `groups` when it has the same directory, else to a new one; an
/// item with no directory joins the last group.
pub(crate) fn add(groups: &mut Vec<Group>, dir: Option<String>, item: Item) {
    match groups.last_mut() {
        Some(g) if dir.is_none() || g.dir == dir => g.items.push(item),
        _ => groups.push(Group {
            dir,
            items: vec![item],
        }),
    }
}

/// The build tooling's sections: CMake, the linker script, the flash runner, tests and
/// samples, other images.
fn tooling(p: &Project, uses: &[Use]) -> Vec<Section> {
    let mut out = Vec::new();
    let at = |u: &Use| {
        let name = u.file.file_name().unwrap_or_default().to_string_lossy();
        format!("{name}:{}", u.line.unwrap_or(1))
    };
    // A file of the build by its path in the build directory.
    let in_build = |u: &Use| {
        let b = p.build().and_then(|b| u.file.strip_prefix(&b.dir).ok());
        let f = b.map_or_else(|| p.rel(&u.file), crate::slashed);
        format!("{f}:{}", u.line.unwrap_or(1))
    };
    let item = |u: &Use, mark, what, parts, note| Item {
        mark,
        what,
        parts,
        note,
        file: u.file.clone(),
        line: u.line,
    };

    // CMake: by directory, the directories with a call that ran first.
    let runs = |u: &Use| match &u.how {
        How::Cmake { run: Run::Yes, .. } => 0,
        How::Cmake {
            run: Run::Maybe(_), ..
        } => 1,
        _ => 2,
    };
    let cmake: Vec<&Use> = (uses.iter())
        .filter(|u| matches!(u.how, How::Cmake { .. }))
        .collect();
    let best = |d: &Path| {
        let all = cmake.iter().filter(|u| u.subsystem() == d);
        all.map(|u| runs(u)).min().unwrap_or(2)
    };
    let mut keyed: Vec<(usize, &Use)> = cmake.iter().map(|u| (best(u.subsystem()), *u)).collect();
    keyed.sort_by(|(a, x), (b, y)| {
        (a, x.subsystem(), &x.file, x.line).cmp(&(b, y.subsystem(), &y.file, y.line))
    });
    let mut s = Section {
        title: "used in CMake",
        tooling: true,
        groups: Vec::new(),
    };
    for (_, u) in keyed {
        let How::Cmake { call, outputs, run } = &u.how else {
            continue;
        };
        let outs = match outputs.is_empty() {
            true => String::new(),
            false => format!(" · {}", outputs.join(", ")),
        };
        let (mark, note) = match run {
            Run::No(why) => (Mark::NotRun, format!("{outs} · not run: {why}")),
            Run::Maybe(why) => (Mark::Text, format!("{outs} · {why}")),
            Run::Yes => (Mark::Exact, outs),
        };
        let dir = Some(p.rel(u.subsystem()));
        add(
            &mut s.groups,
            dir,
            item(u, mark, at(u), vec![call.clone()], note),
        );
    }
    out.push(s);

    // Test files by their path from above the application directory.
    let app = p.build().and_then(|b| b.app_dir.parent());
    let in_app = |f: &Path| {
        let r = app.and_then(|a| f.strip_prefix(a).ok());
        r.map_or_else(|| p.rel(f), crate::slashed)
    };
    let section = |h: &How| match h {
        How::Linker(_) => Some(0),
        How::Runner { .. } => Some(1),
        How::Filter { .. } => Some(2),
        How::Image { .. } => Some(3),
        _ => None,
    };
    let titles = [
        "used in the linker script",
        "used by the flash runner",
        "used in tests and samples",
        "used by other images",
    ];
    for (k, title) in titles.into_iter().enumerate() {
        let mut found: Vec<&Use> = (uses.iter())
            .filter(|u| section(&u.how) == Some(k))
            .collect();
        found.sort_by_key(|u| (&u.file, u.line));
        let mut s = Section {
            title,
            tooling: true,
            groups: Vec::new(),
        };
        for u in found {
            // What the line names, then its parts.
            let (what, parts) = match &u.how {
                How::Linker(t) => (in_build(u), vec![t.clone()]),
                How::Runner {
                    runners,
                    default,
                    address,
                } => {
                    let west = match default {
                        true => "west flash".to_string(),
                        false => format!("west flash -r {}", runners.join(" or -r ")),
                    };
                    (in_build(u), vec![format!("{west} writes at {address:#x}")])
                }
                How::Filter { scenario, expr } => {
                    let file = format!("{}:{}", in_app(&u.file), u.line.unwrap_or(1));
                    (file, vec![scenario.clone(), expr.clone()])
                }
                How::Image { name, okay, chosen } => {
                    let status = if *okay { "okay" } else { "disabled" };
                    let chosen = chosen.iter().map(|c| format!("chosen {c}"));
                    let parts = [status.into()].into_iter().chain(chosen).collect();
                    (name.clone(), parts)
                }
                _ => continue,
            };
            let mark = match u.how {
                How::Image { okay: false, .. } => Mark::NotRun,
                _ => Mark::Exact,
            };
            add(
                &mut s.groups,
                None,
                item(u, mark, what, parts, String::new()),
            );
        }
        out.push(s);
    }
    out.retain(|s| !s.groups.is_empty());
    out
}

// ---- problems ----

/// Every problem of the build, grouped by kind, and what was checked.
#[derive(Serialize, Default)]
pub struct Problems {
    /// What was checked and what is still running.
    pub checked: Vec<String>,
    pub rows: Vec<ProblemRow>,
}

/// One problem from any of the checks, with the line to fix.
#[derive(Serialize, Clone)]
pub struct ProblemRow {
    /// The check that found it.
    pub group: Check,
    pub severity: Severity,
    /// Node path; empty when a build error names none.
    pub node: String,
    /// The node as people name it; for a node the tree lacks, the last part of its path.
    pub who: String,
    /// The node's family, which gives it its colour.
    pub family: Option<Family>,
    pub message: String,
    pub why: String,
    pub fix: String,
    /// The file and 1-based line to edit, and how to name them; line 0 in a blob.
    pub file: PathBuf,
    pub line: usize,
    pub place: String,
    /// What the line's caret points at.
    pub needle: String,
    /// Index in the build log's errors.
    pub build: Option<usize>,
    /// The fix as an exact change, when there is one.
    #[serde(skip)]
    pub edit: Option<Edit>,
}

impl Problems {
    /// The node's worst problem.
    pub fn worst(&self, path: &str) -> Option<&ProblemRow> {
        let rows = self.rows.iter().filter(|r| r.node == path);
        rows.min_by_key(|r| r.severity)
    }

    /// How many errors and warnings.
    pub fn counts(&self) -> (usize, usize) {
        let n = |s| self.rows.iter().filter(|r| r.severity == s).count();
        (n(Severity::Error), n(Severity::Warning))
    }
}

/// Every problem the checks, dtc and the build log found so far.
pub fn problems(p: &Project) -> Problems {
    let kinds = p.kinds();
    let named = |path: &str| {
        let who = match p.merged.find_path(path) {
            Some(n) => who(n).to_string(),
            None => path.rsplit('/').next().unwrap_or_default().to_string(),
        };
        (who, kinds.get(path).map(|k| k.family))
    };
    let mut rows = Vec::new();
    for group in [
        Check::Binding,
        Check::Reference,
        Check::Dtc,
        Check::Schema,
        Check::Conflict,
        Check::Override,
        Check::Boot,
    ] {
        for q in p.all_problems().filter(|q| q.kind == group) {
            // The origin file when it is there, else the line in the merged text; a blob has no
            // lines, so line 0.
            let origin = q.at.as_ref().filter(|_| p.root.is_some());
            let (file, line) = match origin.map(|o| (p.full(&o.file), o.line.max(1))) {
                Some((f, l)) if f.is_file() => (f, l),
                _ if p.tree == Tree::Blob => (p.dts.clone(), 0),
                _ => (p.dts.clone(), q.row + 1),
            };
            let place = match (&q.at, line) {
                (Some(o), _) => format!("{}:{}", crate::slashed(&o.file), o.line),
                (None, 0) => p.rel(&file),
                (None, _) => format!("{}:{line}", p.rel(&file)),
            };
            let needle = (q.property.clone())
                .or_else(|| p.merged.find_path(&q.node)?.labels.first().cloned())
                .unwrap_or_default();
            let (who, family) = named(&q.node);
            rows.push(ProblemRow {
                group,
                severity: q.severity,
                node: q.node.clone(),
                who,
                family,
                message: q.message.clone(),
                why: q.why.clone(),
                fix: q.fix.clone(),
                file,
                line,
                place,
                needle,
                build: None,
                edit: q.edit.clone(),
            });
        }
    }
    for (i, e) in p.explained.iter().flatten().flatten().enumerate() {
        let log = p.log.clone().unwrap_or_default();
        let at = e.fix.as_ref().map(|f| &f.at).or(e.used_at.as_ref());
        let (file, line) = at.map_or((log, e.line), |l| (l.file.clone(), l.line));
        let failed: Vec<&str> = (e.checks.iter())
            .filter(|c| !c.ok)
            .map(|c| c.what.as_str())
            .collect();
        let node = e.node.clone().unwrap_or_default();
        let place = match e.severity {
            Some(_) => format!("{}:{line}", p.log_name()),
            None => format!("{}:{line}", p.rel(&file)),
        };
        // The pin conflict the tree shows already says the kernel refused the pin too.
        let pin = |r: &ProblemRow| {
            let pin = e.pin.as_ref().map(|q| format!("{q} "));
            r.group == Check::Conflict && pin.is_some_and(|q| r.message.starts_with(&q))
        };
        let same = (rows.iter()).position(|r| pin(r) && r.node == node);
        if let Some(i) = same.or_else(|| rows.iter().position(pin)) {
            rows[i].why = format!("{} The kernel refused it too: {place}.", rows[i].why);
            continue;
        }
        let (who, family) = named(&node);
        rows.push(ProblemRow {
            group: match e.severity {
                Some(_) => Check::Boot,
                None => Check::Build,
            },
            severity: e.severity.unwrap_or(Severity::Error),
            node,
            who,
            family,
            message: format!("{}: {}", e.symbol, e.meaning),
            why: match failed.is_empty() {
                // A log file's line is quoted below the row.
                true if e.severity.is_some() && p.log.is_some() => String::new(),
                true => e.raw[0].clone(),
                false => format!("likely cause: {}", failed.join("; ")),
            },
            fix: e.fix.as_ref().map_or(String::new(), |f| f.what.clone()),
            place,
            file,
            line,
            // A kernel log's line is quoted, the caret under the device it names.
            needle: match e.severity {
                Some(_) => e.symbol.clone(),
                None => e.prop.clone().unwrap_or_default(),
            },
            build: Some(i),
            edit: None,
        });
    }
    // A kernel's tree or a blob gets dtc and the checks that need no binding, and the one for
    // writes with no effect when the tree has its sources.
    let mut checked = match (p.zephyr(), p.has_bindings()) {
        (false, _) => Vec::new(),
        (true, true) => vec!["bindings, references".to_string()],
        (true, false) => vec!["references (no bindings found)".into()],
    };
    checked.push(match &p.dtc {
        None => "dtc running…".into(),
        Some(Ok(_)) => "dtc".into(),
        Some(Err(e)) => format!("dtc failed: {e}"),
    });
    if p.validates() {
        checked.push(match &p.schema {
            None => "dt-validate running…".into(),
            Some(Ok(_)) => "dt-validate".into(),
            Some(Err(e)) => e.clone(),
        });
    }
    if !p.zephyr() {
        let mut kernel = vec!["references", "pin conflicts"];
        if p.tree == Tree::Annotated {
            kernel.extend(["register overlaps", "writes with no effect"]);
        }
        kernel.push("the other checks are Zephyr only");
        checked.extend(kernel.into_iter().map(String::from));
    }
    if let Some(log) = &p.log
        && p.zephyr()
    {
        let log = p.rel(log);
        checked.push(match &p.explained {
            None => format!("{log} running…"),
            Some(Ok(_)) => log,
            Some(Err(e)) => format!("build log failed: {e}"),
        });
    } else if let Some(found) = p.explained.as_ref().filter(|_| !p.zephyr()) {
        checked.push(match (found, p.unmatched) {
            (Err(e), _) => format!("kernel log failed: {e}"),
            (Ok(_), 0) => p.log_name(),
            (Ok(_), n) => format!("{} ({})", p.log_name(), crate::dmesg::unmatched(n)),
        });
    }
    Problems { checked, rows }
}

// ---- build log ----

/// The devicetree errors of a build log, decoded and checked against a build.
#[derive(Serialize)]
pub struct BuildLog {
    /// The log as the command line names it: its path, or `stdin`.
    pub log: String,
    /// Why the errors are decoded from the log alone, when the build has no `zephyr.dts`.
    pub note: Option<String>,
    pub errors: Vec<Explained>,
    /// For a kernel log, how many lines of the kinds decoded name no node of the tree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unmatched: Option<usize>,
}

/// The devicetree errors in `text`, the build log `log`, checked against `ctx`, the build in `dir`.
pub fn build_log(log: String, text: &str, dir: &Path, ctx: &explain::Context) -> BuildLog {
    let note = ctx.doc.nodes.is_empty().then(|| {
        format!(
            "{} has no zephyr.dts, so the errors come from the log alone. Pass --build DIR to read the build.",
            crate::slashed(dir)
        )
    });
    BuildLog {
        log,
        note,
        errors: explain::explain(text, ctx),
        unmatched: None,
    }
}

// ---- pins ----

/// A pin with the nodes that claim it, in text order, and whether two of them conflict.
#[derive(Serialize)]
pub struct PinRow {
    pub pin: String,
    pub conflict: bool,
    pub users: Vec<PinUser>,
    /// Why the board shares the pin on purpose, when it does.
    #[serde(skip)]
    pub shared: Option<&'static str>,
    /// What a live tree's kernel says holds the pin, when debugfs could be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel: Option<Kernel>,
}

/// What the kernel says holds a pin, and how that differs from the tree.
#[derive(Serialize)]
pub struct Kernel {
    #[serde(flatten)]
    pub held: live::Held,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub differs: Option<Differs>,
    /// Why, a line each, as Context shows it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub why: Vec<String>,
}

/// How the kernel and the tree disagree on a pin.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Differs {
    /// The tree gives the pin to an enabled node and nothing holds it.
    Unclaimed,
    /// The kernel holds the pin for something the tree does not give it to.
    Other,
}

impl Differs {
    pub fn mark(self) -> &'static str {
        match self {
            Differs::Unclaimed => "○",
            Differs::Other => "▲",
        }
    }
}

/// One node's hold on a pin.
#[derive(Serialize)]
pub struct PinUser {
    pub node: String,
    /// The node's first label, else its name.
    pub who: String,
    pub label: Option<String>,
    /// The pin's function, else the property.
    pub what: String,
    pub function: Option<String>,
    pub property: String,
    /// The pinctrl state; none for a GPIO.
    pub state: Option<String>,
    /// The node and every node above it are okay.
    pub enabled: bool,
    /// The claim holds while the device runs.
    pub runtime: bool,
    /// Where the property is set.
    pub at: Option<Origin>,
    /// The node's row in the merged text.
    #[serde(skip)]
    pub row: usize,
    /// The claim is one of a conflict.
    #[serde(skip)]
    pub conflict: bool,
}

/// The lines under the Pins heading of a tree that is not Zephyr's: each pin controller whose
/// cells are not read.
pub fn pin_notes(p: &Project) -> Vec<String> {
    let mut out = Vec::new();
    if !p.zephyr() {
        out.extend(
            crate::pin::undecoded(&p.merged)
                .into_iter()
                .map(crate::pin::not_decoded),
        );
    }
    out
}

/// The live tree whose debugfs could not be read, where it was read: ` on mp135`, or nothing for
/// this system.
pub fn no_debugfs(p: &Project) -> Option<String> {
    let l = p.live.as_ref().filter(|l| l.snap.deferred.is_none())?;
    Some(l.host().map(|h| format!(" on {h}")).unwrap_or_default())
}

/// The pins in port order with the claims `keep` keeps; the conflicts are among all claims. On a
/// live tree whose debugfs was read, each pin has what the kernel says holds it, and a pin the
/// kernel holds and the tree does not claim has a row of its own.
pub fn pins(p: &Project, keep: &dyn Fn(&Claim) -> bool) -> Vec<PinRow> {
    let claims = p.claims();
    let held = (p.live.as_ref()).and_then(|l| {
        let undecoded = crate::pin::undecoded(&p.merged);
        Some((l, l.held(&p.merged, &undecoded)?))
    });
    let shared = conflict::shared(&p.merged, &claims);
    let bad = |c: &Claim| {
        let mine = |s: &&(&Claim, &Claim, _)| ptr::eq(s.0, c) || ptr::eq(s.1, c);
        shared.iter().filter(mine).any(|s| s.2.is_none())
    };
    let why = |c: &Claim| shared.iter().find_map(|s| s.2.filter(|_| s.0.pin == c.pin));
    let mut rows: Vec<(crate::pin::Pin, PinRow)> = Vec::new();
    for c in claims.iter().filter(|c| keep(c)) {
        let pin = c.pin.to_string();
        let user = PinUser {
            node: c.node.path.clone(),
            who: c.who().into(),
            label: c.node.labels.first().cloned(),
            what: c.what().into(),
            function: c.function.clone(),
            property: c.prop.name.clone(),
            state: c.state.clone(),
            enabled: c.enabled,
            runtime: c.runtime(),
            at: c.prop.origin.clone(),
            row: c.node.row,
            conflict: bad(c),
        };
        match rows.last_mut() {
            Some((_, r)) if r.pin == pin => r.users.push(user),
            _ => rows.push((
                c.pin.clone(),
                PinRow {
                    conflict: shared.iter().any(|s| s.2.is_none() && s.0.pin == c.pin),
                    shared: why(c),
                    pin,
                    users: vec![user],
                    kernel: None,
                },
            )),
        }
    }
    let Some((l, mut held)) = held else {
        return rows.into_iter().map(|(_, r)| r).collect();
    };
    // A pin the kernel holds and no node claims.
    for (pin, h) in &held {
        if !rows.iter().any(|(p, _)| p == pin) && (h.device().is_some() || h.requested()) {
            let row = PinRow {
                pin: pin.to_string(),
                conflict: false,
                users: Vec::new(),
                shared: None,
                kernel: None,
            };
            rows.push((pin.clone(), row));
        }
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    for (pin, r) in &mut rows {
        let h = held.iter().position(|(p, _)| p == pin);
        let h = h.map(|i| held.swap_remove(i).1).unwrap_or_default();
        r.kernel = Some(kernel(p, l, &claims, pin, h));
    }
    rows.into_iter().map(|(_, r)| r).collect()
}

/// What the kernel holds pin `pin` with, against the enabled claims among `claims` that hold it
/// while running: free when the tree gives it out, or held by a device whose node's pinctrl does
/// not set it or by a GPIO consumer when no node claims it; neither when either side is unread.
fn kernel(
    p: &Project,
    l: &live::Live,
    claims: &[Claim],
    pin: &crate::pin::Pin,
    held: live::Held,
) -> Kernel {
    let on: Vec<&Claim> = (claims.iter())
        .filter(|c| c.pin == *pin && c.enabled && c.runtime())
        .collect();
    let mut why = Vec::new();
    let muxes = |d: &str| {
        on.iter()
            .any(|c| c.prop.name.starts_with("pinctrl-") && l.node_of(d) == Some(&c.node.path))
    };
    let differs = match held.device() {
        _ if held.unread.is_some() => {
            why.extend(held.unread.clone());
            None
        }
        None if !on.is_empty() && !held.requested() => {
            let mut nodes: Vec<&Node> = on.iter().map(|c| c.node).collect();
            nodes.dedup_by_key(|n| n.row);
            for n in nodes {
                why.extend(l.seen(n).iter().map(|s| s.words(crate::check::who(n))));
            }
            Some(Differs::Unclaimed)
        }
        Some(d) if !muxes(d) => {
            let n = l.node_of(d).and_then(|n| p.merged.find_path(n));
            why.push(match n {
                Some(n) => {
                    let mine = claims.iter().filter(|c| ptr::eq(c.node, n) && c.runtime());
                    let mut pins: Vec<String> = mine.map(|c| c.pin.to_string()).collect();
                    pins.dedup();
                    let off = claims.iter().any(|c| ptr::eq(c.node, n) && !c.enabled);
                    let to = if pins.is_empty() {
                        "no pin".into()
                    } else {
                        pins.join(" ")
                    };
                    let off = if off { " and has disabled" } else { "" };
                    format!(
                        "{d} is {}, which the tree connects to {to}{off}",
                        crate::check::who(n)
                    )
                }
                None => format!("no node of the tree has the device {d}"),
            });
            Some(Differs::Other)
        }
        _ if on.is_empty() && held.requested() => {
            let consumer = held.gpio.as_ref().map(|g| g.consumer.as_str());
            why.extend(consumer.map(|c| format!("no node in the tree names the consumer {c}")));
            Some(Differs::Other)
        }
        _ => None,
    };
    Kernel { held, differs, why }
}

// ---- find ----

/// A node the find text matches, by what (`name`, `pin`, `reg`, `irq` or `bus`), and why when
/// its name, a label or a compatible does not hold the text: `pin PA13 gpios`,
/// `reg 0x40010000`, `on i2c5 0x14`, `SPI 53` or `irq 5`.
#[derive(Serialize)]
pub struct Found {
    pub node: String,
    pub who: String,
    pub by: &'static str,
    pub reason: Option<String>,
}

/// The nodes, in tree order, that text `q` finds: those whose name, a label or a compatible
/// holds it, then by reason those
/// that claim pin `q` (case and leading zeros ignored), whose registers start with address `0x…`
/// or else hold it, that sit on a bus whose name or label holds `q`, or that take interrupt
/// `irq N`.
pub fn find(p: &Project, q: &str) -> Vec<Found> {
    let q = q.trim();
    let mut why: HashMap<&str, (&str, String)> = HashMap::new();
    for c in p.claims() {
        let pin = c.pin.to_string();
        if bare(&pin) == bare(q) {
            let what = c.what().to_string();
            why.entry(&c.node.path)
                .or_insert(("pin", format!("pin {pin} {what}")));
        }
    }
    let hex = (q.strip_prefix("0x"))
        .filter(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_hexdigit()));
    let irq = (q
        .split_once(' ')
        .filter(|(w, _)| w.eq_ignore_ascii_case("irq")))
    .map(|(_, n)| n.trim_start())
    .and_then(|n| match n.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => n.parse().ok(),
    });
    // Regions that hold the address count only when no reg starts with it: else it is still typed.
    let (mut starts, mut holds) = (false, Vec::new());
    for (chain, _) in conflict::nodes(&p.merged) {
        let n = chain[chain.len() - 1];
        let parent = chain.len().checked_sub(2).map(|i| chain[i]);
        let regs = n.prop("reg").and_then(|r| crate::binding::regs(r, parent));
        if let Some((h, regs)) = hex.zip(regs) {
            let a = u128::from_str_radix(h, 16).unwrap_or(u128::MAX);
            let h = h.to_lowercase();
            for (at, size) in regs {
                let at = crate::binding::translate(at, &chain);
                if [format!("{at:x}"), format!("{at:08x}")]
                    .iter()
                    .any(|s| s.starts_with(&h))
                {
                    starts = true;
                    why.entry(&n.path)
                        .or_insert(("reg", format!("reg {at:#x}")));
                } else if at <= a && a - at < size.unwrap_or(0).max(1) {
                    holds.push((&n.path, ("reg", format!("reg {at:#x} holds 0x{h}"))));
                }
            }
        }
        for (_, line, _, gic) in irq.map_or(Vec::new(), |_| {
            conflict::interrupts(&p.merged, &chain, &|c| p.node_binding(c))
        }) {
            if let Some(i) = irq.filter(|i| line.get(usize::from(gic)) == Some(i)) {
                let kind = match line[0] {
                    0 if gic => "SPI",
                    1 if gic => "PPI",
                    _ => "irq",
                };
                why.entry(&n.path).or_insert(("irq", format!("{kind} {i}")));
            }
        }
        let on = p.kinds().get(&n.path).and_then(|k| k.bus.as_ref());
        let bus = on.and_then(|(b, a)| Some((p.merged.find_path(b)?, a)));
        if let Some((b, a)) =
            bus.filter(|(b, _)| b.name.contains(q) || b.labels.iter().any(|l| l.contains(q)))
        {
            why.entry(&n.path)
                .or_insert(("bus", format!("on {} {a}", who(b))));
        }
    }
    for (n, r) in holds.into_iter().filter(|_| !starts) {
        why.entry(n).or_insert(r);
    }
    (p.merged.walk())
        .filter_map(|n| {
            let hit = n.name.contains(q)
                || n.labels.iter().any(|l| l.contains(q))
                || n.compatibles().any(|c| c.contains(q));
            let (by, reason) = match hit {
                true => ("name", None),
                false => why.remove(n.path.as_str()).map(|(by, r)| (by, Some(r)))?,
            };
            Some(Found {
                node: n.path.clone(),
                who: who(n).into(),
                by,
                reason,
            })
        })
        .collect()
}

/// `s` in lower case without the zeros that lead a run of digits, so `P0.08` reads as `p0.8`.
pub fn bare(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        let lead = c == '0' && !out.ends_with(|p: char| p.is_ascii_digit());
        if !(lead && it.peek().is_some_and(char::is_ascii_digit)) {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

// ---- board and kinds ----

/// The board: its memory map, its buses with their devices, and the roles `/chosen` gives.
#[derive(Serialize)]
pub struct Board {
    pub memory: Vec<Region>,
    pub buses: Vec<Bus>,
    pub roles: Vec<Roles>,
}

/// A memory region by its CPU address and size.
#[derive(Serialize)]
pub struct Region {
    pub node: String,
    pub who: String,
    pub at: u128,
    pub size: u128,
    pub text: String,
}

/// A bus controller and the devices on it, by address.
#[derive(Serialize)]
pub struct Bus {
    pub node: String,
    pub who: String,
    /// Its kind word and fact.
    pub kind: String,
    pub devices: Vec<Device>,
}

#[derive(Serialize)]
pub struct Device {
    pub node: String,
    pub who: String,
    pub at: String,
    pub kind: String,
    pub okay: bool,
}

/// The roles one node has, such as `console`.
#[derive(Serialize)]
pub struct Roles {
    pub node: String,
    pub who: String,
    pub roles: Vec<String>,
}

/// The board, of the nodes `keep` keeps.
pub fn board(p: &Project, keep: &dyn Fn(&Node) -> bool) -> Board {
    let kinds = p.kinds();
    let picked: Vec<&Node> = p.merged.walk().filter(|n| keep(n)).collect();
    let mut memory: Vec<Region> = (picked.iter())
        .filter_map(|n| {
            let k = kinds.get(&n.path).filter(|k| k.word == "memory")?;
            let (at, size) = k.region?;
            Some(Region {
                node: n.path.clone(),
                who: who(n).into(),
                at,
                size,
                text: k.fact.clone()?,
            })
        })
        .collect();
    memory.sort_by_key(|m| m.at);

    let at = |n: &Node| kinds[&n.path].bus.as_ref().map_or("", |b| b.1.as_str());
    let num =
        |n: &&Node| u128::from_str_radix(at(n).trim_start_matches("0x"), 16).unwrap_or(u128::MAX);
    let kind_of = |n: &Node| {
        let k = kinds.get(&n.path);
        let words = k
            .into_iter()
            .flat_map(|k| [Some(k.word.clone()), k.fact.clone()]);
        words.flatten().collect::<Vec<_>>().join(" ")
    };
    let mut buses: Vec<(&Node, Vec<&Node>)> = Vec::new();
    for &n in &picked {
        let Some((c, _)) = kinds.get(&n.path).and_then(|k| k.bus.as_ref()) else {
            continue;
        };
        let Some(c) = p.merged.find_path(c).filter(|c| keep(c)) else {
            continue;
        };
        match buses.iter_mut().find(|b| b.0.path == c.path) {
            Some(b) => b.1.push(n),
            None => buses.push((c, vec![n])),
        }
    }
    let buses = (buses.into_iter())
        .map(|(c, mut devices)| {
            devices.sort_by_key(num);
            Bus {
                node: c.path.clone(),
                who: who(c).into(),
                kind: kind_of(c),
                devices: (devices.iter())
                    .map(|n| Device {
                        node: n.path.clone(),
                        who: who(n).into(),
                        at: at(n).into(),
                        kind: kind_of(n),
                        okay: n.okay(),
                    })
                    .collect(),
            }
        })
        .collect();

    let mut roles: Vec<Roles> = Vec::new();
    for (role, path) in p.roles() {
        let Some(n) = p.merged.find_path(&path).filter(|n| keep(n)) else {
            continue;
        };
        match roles.iter_mut().find(|r| r.node == n.path) {
            Some(r) => r.roles.push(role),
            None => roles.push(Roles {
                node: n.path.clone(),
                who: who(n).into(),
                roles: vec![role],
            }),
        }
    }
    Board {
        memory,
        buses,
        roles,
    }
}

/// The nodes of one family, the okay ones and the disabled ones.
#[derive(Serialize)]
pub struct FamilyNodes {
    pub family: Family,
    pub okay: Vec<KindNode>,
    pub disabled: Vec<KindNode>,
}

/// A node by kind: what it is, then a memory region's address, size and name, else its fact,
/// the bus it sits on, the pins it holds while running and its roles.
#[derive(Serialize)]
pub struct KindNode {
    pub node: String,
    pub who: String,
    pub summary: Vec<String>,
}

/// The nodes `keep` keeps that have a kind, by family.
pub fn kinds(p: &Project, keep: &dyn Fn(&Node) -> bool) -> Vec<FamilyNodes> {
    let kinds = p.kinds();
    let (claims, roles) = (p.claims(), p.roles());
    let who_at = |path: &str| p.merged.find_path(path).map_or(path, who).to_string();
    let summary = |n: &Node, k: &kind::Kind| {
        let mut parts = Vec::new();
        match (k.region, &k.fact) {
            (Some((at, _)), Some(size)) => {
                let name = n.prop("zephyr,memory-region").and_then(|p| p.strs().next());
                let text = format!("{at:#010x} {size:>7} {}", name.unwrap_or_default());
                parts.push(text.trim_end().to_string());
            }
            (_, fact) => parts.extend(fact.clone()),
        }
        parts.extend(k.bus.as_ref().map(|(b, a)| format!("{} {a}", who_at(b))));
        // A pin once, as its first claim names it: a pinctrl function before a GPIO property.
        let (mut pins, mut seen) = (Vec::new(), Vec::new());
        for c in (claims.iter()).filter(|c| c.node.path == n.path && c.runtime()) {
            if seen.contains(&&c.pin) {
                continue;
            }
            seen.push(&c.pin);
            pins.push(
                match c.what().trim_end_matches("gpios").trim_end_matches('-') {
                    "" => c.pin.to_string(),
                    w => format!("{w} {}", c.pin),
                },
            );
        }
        if pins.len() > 4 {
            pins.truncate(4);
            pins.push("…".into());
        }
        parts.extend(pins);
        parts.extend(roles.iter().filter(|r| r.1 == n.path).map(|r| r.0.clone()));
        parts.extend(k.home.map(String::from));
        parts
    };
    let mut by: BTreeMap<Family, FamilyNodes> = BTreeMap::new();
    for n in p.merged.walk().filter(|n| keep(n)) {
        let Some(k) = kinds.get(&n.path) else {
            continue;
        };
        let f = by.entry(k.family).or_insert_with(|| FamilyNodes {
            family: k.family,
            okay: Vec::new(),
            disabled: Vec::new(),
        });
        let row = KindNode {
            node: n.path.clone(),
            who: who(n).into(),
            summary: summary(n, k),
        };
        match n.okay() {
            true => f.okay.push(row),
            false => f.disabled.push(row),
        }
    }
    by.into_values().collect()
}

// ---- diff ----

/// What differs from one build to another: the nodes, their status and property values, and
/// the problems.
#[derive(Serialize)]
pub struct Diff {
    pub nodes: Vec<NodeDiff>,
    pub problems_added: Vec<ProblemRow>,
    pub problems_removed: Vec<ProblemRow>,
    /// Whether both were checked, so that the problems compare; not when one is a live tree.
    #[serde(skip)]
    pub checked: bool,
}

/// A node only one build has, or whose status or property values differ. `old` and `new` are
/// its status in each build, `None` in the build without it.
#[derive(Serialize)]
pub struct NodeDiff {
    pub path: String,
    pub old: Option<String>,
    pub new: Option<String>,
    pub props: Vec<PropDiff>,
}

/// A property whose value in the merged tree differs, `None` in the build without it.
#[derive(Serialize)]
pub struct PropDiff {
    pub name: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

impl Diff {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.problems_added.is_empty() && self.problems_removed.is_empty()
    }
}

/// Build `b` against build `a`: the values come from the merged tree of each build, the problems
/// from the problems report.
pub fn diff(a: &Project, b: &Project) -> Diff {
    // Kernel trees and blobs compare values as bytes, references by node, without the `phandle`
    // properties dtc numbers on its own.
    let linux = !a.zephyr() || !b.zephyr();
    let nodes = |p: &Project| {
        let node = |n: &Node| {
            let dtc = |q: &&Property| linux && matches!(&*q.name, "phandle" | "linux,phandle");
            let props = (n.props.iter().filter(|q| q.name != "status" && !dtc(q)))
                .map(|q| (q.name.clone(), squash(&q.raw)));
            (
                n.path.clone(),
                (n.status().to_string(), props.collect::<Vec<_>>()),
            )
        };
        p.merged.walk().map(node).collect::<Vec<_>>()
    };
    let nodes = (changes(&nodes(a), &nodes(b)).into_iter())
        .map(|(path, x, y)| {
            let props = match (&x, &y) {
                (Some((_, x)), Some((_, y))) => changes(x, y),
                _ => Vec::new(),
            };
            let same = |name: &String| {
                let (x, y) = (a.merged.find_path(&path), b.merged.find_path(&path));
                match (x.and_then(|n| n.prop(name)), y.and_then(|n| n.prop(name))) {
                    (Some(x), Some(y)) => linux && blob::same_value(x, &a.merged, y, &b.merged),
                    _ => false,
                }
            };
            let props: Vec<_> = props.into_iter().filter(|(n, _, _)| !same(n)).collect();
            NodeDiff {
                path,
                old: x.map(|x| x.0),
                new: y.map(|y| y.0),
                props: (props.into_iter())
                    .map(|(name, old, new)| PropDiff { name, old, new })
                    .collect(),
            }
        })
        .filter(|n| n.old != n.new || !n.props.is_empty())
        .collect();
    let (pa, pb) = (problems(a), problems(b));
    let key = |r: &ProblemRow| (r.group, r.severity, r.node.clone(), r.message.clone());
    let only = |x: &Problems, y: &Problems| {
        let y: Vec<_> = y.rows.iter().map(key).collect();
        x.rows
            .iter()
            .filter(|r| !y.contains(&key(r)))
            .cloned()
            .collect()
    };
    Diff {
        nodes,
        problems_added: only(&pb, &pa),
        problems_removed: only(&pa, &pb),
        checked: a.dtc.is_some() && b.dtc.is_some(),
    }
}

/// Each key whose value differs between `a` and `b`, with its value in each, in `a`'s order
/// and then `b`'s.
fn changes<K: PartialEq + Clone, V: PartialEq + Clone>(
    a: &[(K, V)],
    b: &[(K, V)],
) -> Vec<(K, Option<V>, Option<V>)> {
    let get = |x: &[(K, V)], k: &K| x.iter().find(|(j, _)| j == k).map(|(_, v)| v.clone());
    let only_b = b.iter().filter(|(k, _)| !a.iter().any(|(j, _)| j == k));
    (a.iter().chain(only_b))
        .map(|(k, _)| (k.clone(), get(a, k), get(b, k)))
        .filter(|(_, x, y)| x != y)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The API rows of `prop` of the node labelled `label`, as `call = value`.
    fn calls(p: &Project, label: &str, prop: &str) -> Vec<String> {
        let n = p.merged.find_label(label).unwrap();
        let api = api(p, n, Some(prop)).unwrap();
        let row = |c: &Call| match &c.value {
            Some(v) => format!("{} = {v}", c.call),
            None => c.call.clone(),
        };
        api.prop.iter().map(row).collect()
    }

    /// A value that only the merged tree changes, as a macro from a header does, is a difference.
    #[test]
    fn diff_compares_merged_values() {
        let dir = std::env::temp_dir().join(format!("{}-report-diff", crate::NAME));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.dts");
        let text = "/dts-v1/;\n/ {\n\tn {\n\t\treg = <0x50>;\n\t};\n};\n";
        std::fs::write(&file, text).unwrap();
        let cfg = crate::config::Zephyr::default();
        let a = Project::open(&file, None, &cfg).unwrap();
        let mut b = Project::open(&file, None, &cfg).unwrap();
        b.merged = crate::source::parse(&text.replace("0x50", "0x51"));
        let d = diff(&a, &b);
        let reg = &d.nodes[0].props[0];
        assert_eq!(
            (reg.old.as_deref(), reg.new.as_deref()),
            (Some("<0x50>"), Some("<0x51>"))
        );
    }

    /// A kernel tree read with its origins and the same dtb read as a blob hold the same values,
    /// whatever phandle numbers, labels and grouping each shows; two boards differ in their
    /// values, never in the `phandle` numbers dtc gave each.
    #[test]
    fn diff_of_kernel_trees() {
        let Some(build) = crate::kernel::linux_build() else {
            return;
        };
        let dts = build.join("arch/arm/boot/dts/st");
        let cfg = crate::config::Zephyr::default();
        let a = Project::open(&dts.join("stm32mp135f-dk.dtb"), None, &cfg).unwrap();
        let mut b = Project::open(&dts.join("stm32mp135f-dk.dtb"), None, &cfg).unwrap();
        let mut blob = blob::read(&std::fs::read(&b.dts).unwrap()).unwrap();
        blob.refer(None, None);
        (b.merged, b.tree) = (blob.doc, Tree::Blob);
        let paths = |d: &Diff| d.nodes.iter().map(|n| n.path.clone()).collect::<Vec<_>>();
        assert_eq!(paths(&diff(&a, &b)), Vec::<String>::new());
        let b = Project::open(&dts.join("stm32mp157c-dk2.dtb"), None, &cfg).unwrap();
        let d = diff(&a, &b);
        let props = d.nodes.iter().flat_map(|n| &n.props);
        assert!(props.clone().count() > 0);
        assert!(props.clone().all(|p| p.name != "phandle"));
    }

    /// Find reads an address with leading zeros as a prefix and counts a region that holds it
    /// only when no reg starts with it; it reads `irq N` in any case, spacing and base.
    #[test]
    fn find_as_typed() {
        let dir = std::env::temp_dir().join(format!("{}-report-find", crate::NAME));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.dts");
        let text = "/dts-v1/;\n/ {\n#address-cells = <1>;\n#size-cells = <1>;\n\
            intc: intc { interrupt-controller; #interrupt-cells = <1>; };\n\
            flash@8000000 { reg = <0x8000000 0x10000>; interrupts = <53>; \
            interrupt-parent = <&intc>; };\nahb@0 { reg = <0x0 0x10000000>; };\n};\n";
        std::fs::write(&file, text).unwrap();
        let p = Project::open(&file, None, &crate::config::Zephyr::default()).unwrap();
        let find = |q| {
            let found = find(&p, q).into_iter();
            found.map(|f| format!("{} {}", f.who, f.reason.unwrap_or_default()))
        };
        for q in ["0x0800", "0x08000000", "0x8000"] {
            assert_eq!(find(q).collect::<Vec<_>>(), ["flash@8000000 reg 0x8000000"]);
        }
        let holds = [
            "flash@8000000 reg 0x8000000 holds 0x8000010",
            "ahb@0 reg 0x0 holds 0x8000010",
        ];
        assert_eq!(find("0x8000010").collect::<Vec<_>>(), holds);
        for q in ["irq 53", "IRQ 0x35", " irq  53 "] {
            assert_eq!(find(q).collect::<Vec<_>>(), ["flash@8000000 irq 53"]);
        }
        assert_eq!([bare("P0.08"), bare("GPIO_AD_00")], ["p0.8", "gpio_ad_0"]);
    }

    /// A nexus map reads through devicetree/map.h and ranges through DT_RANGES_*, on the RT1170.
    #[test]
    fn maps_and_ranges_on_the_rt1170() {
        let Some((_, build)) = crate::build_in("big/mimxrt1170_evk-all") else {
            return;
        };
        let mut p = Project::open(&build, None, &crate::config::Zephyr::default()).unwrap();
        p.scan();
        let map = calls(&p, "nxp_cam_connector", "gpio-map");
        assert_eq!(map[0], "DT_MAP_LEN(node, gpio_map) = 2");
        assert!(map.contains(
            &"DT_MAP_ENTRY_PARENT_BY_IDX(node, gpio_map, 1) = DT_NODELABEL(gpio9)".into()
        ));
        assert!(
            map.contains(&"DT_MAP_ENTRY_PARENT_SPECIFIER_BY_IDX(node, gpio_map, 1, 0) = 25".into())
        );
        assert_eq!(
            calls(&p, "ext_flash_ctrl", "ranges"),
            [
                "DT_NUM_RANGES(node) = 1",
                "DT_RANGES_CHILD_BUS_ADDRESS_BY_IDX(node, 0) = 0x0",
                "DT_RANGES_PARENT_BUS_ADDRESS_BY_IDX(node, 0) = 0x30000000",
                "DT_RANGES_LENGTH_BY_IDX(node, 0) = 0x4000000"
            ]
        );
    }

    /// A table row as its cells, the node's label in the link column, and the source name.
    fn cells(t: &Table, i: usize) -> String {
        let r = &t.rows[i];
        let mut c = r.cells.clone();
        c.extend(r.source.clone());
        c.join(" | ")
    }

    /// The long gpio-map of the Arduino header and the clocks of the CSI-2 receiver show one
    /// entry per row; `y` on entry 12 copies its parent, then its specifier cells.
    #[test]
    fn tables_on_the_rt1170() {
        let Some((_, build)) = crate::build_in("big/mimxrt1170_evk-all") else {
            return;
        };
        let mut p = Project::open(&build, None, &crate::config::Zephyr::default()).unwrap();
        p.scan();
        let n = p.merged.find_label("arduino_header").unwrap();
        let map = api(&p, n, Some("gpio-map")).unwrap();
        let t = map.table.as_ref().unwrap();
        assert_eq!(t.len.call, "DT_MAP_LEN(node, gpio_map)");
        assert_eq!(t.len.value.as_deref(), Some("22"));
        assert_eq!(
            t.shapes,
            ["DT_MAP_ENTRY_<column>_BY_IDX(node, gpio_map, i[, k])"]
        );
        assert_eq!(t.columns, ["CHILD_SPECIFIER", "PARENT", "PARENT_SPECIFIER"]);
        assert_eq!((t.link, t.rows.len()), (Some(1), 22));
        assert_eq!(cells(t, 0), "0 0 | gpio9 | 9 0 | A0");
        assert_eq!(cells(t, 12), "12 0 | gpio8 | 31 0 | D6");
        assert_eq!(t.rows[12].node.as_deref(), Some("/soc/gpio@40c60000"));
        assert!(map.cmake.is_empty());
        assert_eq!(
            map.entry_calls(12),
            [
                "DT_MAP_ENTRY_PARENT_BY_IDX(DT_NODELABEL(arduino_header), gpio_map, 12)",
                "DT_MAP_ENTRY_PARENT_SPECIFIER_BY_IDX(DT_NODELABEL(arduino_header), gpio_map, 12, 0)",
                "DT_MAP_ENTRY_PARENT_SPECIFIER_BY_IDX(DT_NODELABEL(arduino_header), gpio_map, 12, 1)",
                "DT_MAP_ENTRY_CHILD_SPECIFIER_BY_IDX(DT_NODELABEL(arduino_header), gpio_map, 12, 0)",
                "DT_MAP_ENTRY_CHILD_SPECIFIER_BY_IDX(DT_NODELABEL(arduino_header), gpio_map, 12, 1)",
            ]
        );
        let n = p.merged.find_label("mipi_csi2rx").unwrap();
        let clocks = api(&p, n, Some("clocks")).unwrap();
        let t = clocks.table.as_ref().unwrap();
        assert_eq!(
            (t.len.call.as_str(), t.len.value.as_deref()),
            ("DT_NUM_CLOCKS(node)", Some("3"))
        );
        assert_eq!(
            t.shapes,
            [
                "DT_CLOCKS_CTLR_BY_IDX(node, i)",
                "DT_PHA_BY_IDX(node, clocks, i, <cell>)"
            ]
        );
        assert_eq!(t.columns, ["CTLR", "name", "offset", "bits"]);
        assert_eq!(cells(t, 1), "ccm | 0x2000 | 0x0 | 0x0");
        assert!(clocks.cmake.is_empty());
        // A short property keeps its rows.
        let n = p.merged.find_label("nxp_cam_connector").unwrap();
        assert!(api_short(&p, n, "status"));
    }

    fn api_short(p: &Project, n: &Node, prop: &str) -> bool {
        api(p, n, Some(prop)).unwrap().table.is_none()
    }

    /// usart2 as CMake reads it: its names over `${node}`, and the calls for reg, current-speed
    /// and status; clocks, a phandle-array, has none.
    #[test]
    fn cmake_of_usart2_on_the_tsc_build() {
        let Some((_, build)) = crate::build_in("tsc") else {
            return;
        };
        let mut p = Project::open(&build, None, &crate::config::Zephyr::default()).unwrap();
        p.scan();
        let n = p.merged.find_label("usart2").unwrap();
        let row = |c: &Call| format!("{} → {}", c.call, c.value.as_deref().unwrap_or(""));
        let of = |prop: &str| {
            let api = api(&p, n, Some(prop)).unwrap();
            api.cmake.iter().map(row).collect::<Vec<_>>()
        };
        let names: Vec<String> = api(&p, n, None)
            .unwrap()
            .cmake_names
            .iter()
            .map(row)
            .collect();
        assert_eq!(
            names,
            [
                "dt_nodelabel(node NODELABEL usart2) → /soc/serial@40004400",
                "dt_nodelabel(node NODELABEL arduino_serial) → /soc/serial@40004400",
                "dt_chosen(node PROPERTY zephyr,console) → /soc/serial@40004400",
                "dt_chosen(node PROPERTY zephyr,shell-uart) → /soc/serial@40004400",
                "dt_comp_path(node COMPATIBLE st,stm32-usart INDEX 0) → /soc/serial@40004400",
                "dt_comp_path(node COMPATIBLE st,stm32-uart INDEX 0) → /soc/serial@40004400",
            ]
        );
        let reg = [
            "dt_reg_addr(v PATH ${node}) → 0x40004400",
            "dt_reg_size(v PATH ${node}) → 0x400",
            "dt_num_regs(v PATH ${node}) → 1",
            "dt_prop(v PATH ${node} PROPERTY reg) → 1073759232;1024",
        ];
        assert_eq!(of("reg"), reg);
        let speed = ["dt_prop(v PATH ${node} PROPERTY current-speed) → 115200"];
        assert_eq!(of("current-speed"), speed);
        let status = ["dt_node_has_status(v PATH ${node} STATUS okay) → TRUE"];
        assert_eq!(of("status"), status);
        assert!(of("clocks").is_empty());
    }

    /// A chosen or alias entry is named by DT_CHOSEN or DT_ALIAS and gives the node it points at.
    #[test]
    fn chosen_and_aliases_on_the_tsc_build() {
        let Some((_, build)) = crate::build_in("tsc") else {
            return;
        };
        let mut p = Project::open(&build, None, &crate::config::Zephyr::default()).unwrap();
        p.scan();
        let of = |path: &str, prop: &str| {
            let api = api(&p, p.merged.find_path(path).unwrap(), Some(prop)).unwrap();
            assert!(api.names.is_empty());
            let row = |c: &Call| format!("{} = {}", c.call, c.value.as_deref().unwrap_or(""));
            api.prop.iter().map(row).collect::<Vec<_>>()
        };
        assert_eq!(
            of("/chosen", "zephyr,console"),
            [
                "DT_CHOSEN(zephyr_console) = DT_NODELABEL(usart2)",
                "DT_HAS_CHOSEN(zephyr_console) = 1"
            ]
        );
        assert_eq!(
            of("/aliases", "led0"),
            [
                "DT_ALIAS(led0) = DT_NODELABEL(green_led_1)",
                "DT_HAS_ALIAS(led0) = 1"
            ]
        );
    }

    /// usart2 of the TSC build as C code names it, its values from devicetree_generated.h.
    #[test]
    fn api_of_usart2_on_the_tsc_build() {
        let Some((_, build)) = crate::build_in("tsc") else {
            return;
        };
        let mut p = Project::open(&build, None, &crate::config::Zephyr::default()).unwrap();
        p.scan();
        let n = p.merged.find_label("usart2").unwrap();
        let names = api(&p, n, None).unwrap().names;
        assert_eq!(
            names,
            [
                "DT_NODELABEL(usart2)",
                "DT_NODELABEL(arduino_serial)",
                "DT_INST(0, st_stm32_usart)",
                "DT_INST(0, st_stm32_uart)",
                "DT_PATH(soc, serial_40004400)",
                "ord 51",
                "DT_CHOSEN(zephyr_console)",
                "DT_CHOSEN(zephyr_shell_uart)",
                "DEVICE_DT_GET(node)",
            ]
        );
        let cases: [(&str, &[&str]); 7] = [
            ("current-speed", &["DT_PROP(node, current_speed) = 115200"]),
            (
                "clocks",
                &[
                    "DT_CLOCKS_CTLR(node) = DT_NODELABEL(rcc)",
                    "DT_PHA_BY_IDX(node, clocks, 0, bus) = 0x58",
                    "DT_PHA_BY_IDX(node, clocks, 0, bits) = 0x20000",
                    "DT_NUM_CLOCKS(node) = 1",
                ],
            ),
            (
                "reg",
                &[
                    "DT_REG_ADDR(node) = 0x40004400",
                    "DT_REG_SIZE(node) = 0x400",
                    "DT_NUM_REGS(node) = 1",
                ],
            ),
            (
                "interrupts",
                &["DT_IRQN(node) = 28", "DT_IRQ(node, priority) = 0"],
            ),
            ("pinctrl-0", &["PINCTRL_DT_DEV_CONFIG_GET(node)"]),
            ("status", &["DT_NODE_HAS_STATUS_OKAY(node) = 1"]),
            (
                "pinctrl-names",
                &[
                    "DT_PROP(node, pinctrl_names) = {\"default\"}",
                    "DT_PROP_LEN(node, pinctrl_names) = 1",
                ],
            ),
        ];
        for (prop, want) in cases {
            assert_eq!(calls(&p, "usart2", prop), want, "{prop}");
        }
        let rcc = api(&p, n, Some("clocks")).unwrap().prop.remove(0).node;
        assert_eq!(rcc.as_deref(), Some("/soc/rcc@40021000"));
    }

    /// On the nRF54H20 build: a button's GPIO, named by its aliases too, and a disabled node.
    #[test]
    fn api_on_the_nrf_build() {
        let Some((_, build)) = crate::big_build("nrf54h20dk-all") else {
            return;
        };
        let mut p = Project::open(&build, None, &crate::config::Zephyr::default()).unwrap();
        p.scan();
        let n = p.merged.find_label("button0").unwrap();
        let names = api(&p, n, None).unwrap().names;
        assert_eq!(
            names[..3],
            [
                "DT_NODELABEL(button0)",
                "DT_ALIAS(sw0)",
                "DT_ALIAS(mcuboot_button0)"
            ]
        );
        assert!(!names.iter().any(|n| n.starts_with("DEVICE_DT_GET")));
        assert_eq!(
            calls(&p, "button0", "gpios"),
            [
                "DT_GPIO_CTLR(node, gpios) = DT_NODELABEL(gpio0)",
                "DT_PHA_BY_IDX(node, gpios, 0, pin) = 0x8",
                "DT_PHA_BY_IDX(node, gpios, 0, flags) = 0x11",
            ]
        );
        let off = p
            .merged
            .walk()
            .find(|n| !n.okay() && !n.labels.is_empty())
            .unwrap();
        let label = off.labels[0].clone();
        assert_eq!(
            calls(&p, &label, "status"),
            ["DT_NODE_HAS_STATUS_OKAY(node) = 0"]
        );
    }

    /// The RT1170 tree reads skeleton.dtsi three times; the two repeats change nothing and are
    /// left out of the root's blocks.
    #[test]
    fn a_block_that_changes_nothing_is_left_out() {
        let Some((_, build)) = crate::big_build("mimxrt1170_evk-all") else {
            return;
        };
        let p = Project::open(&build, None, &crate::config::Zephyr::default()).unwrap();
        let root = p.merged.find_path("/").unwrap();
        let places: Vec<String> = (sources(&p, root).layers.iter())
            .map(|l| l.place.rsplit('/').next().unwrap().to_string())
            .collect();
        assert_eq!(
            places,
            ["skeleton.dtsi:9", "mimxrt1170_evk_mimxrt1176_cm7.dts:12"]
        );
    }

    /// The board compatible on the root has no binding, and that goes unsaid.
    #[test]
    fn the_root_has_no_binding_note() {
        let Some((_, build)) = crate::big_build("stm32n6570_dk-all") else {
            return;
        };
        let p = Project::open(&build, None, &crate::config::Zephyr::default()).unwrap();
        let root = p.merged.find_path("/").unwrap();
        let b = binding_of(&p, &[root], None);
        assert!(b.file.is_none() && b.none.is_none(), "{:?}", b.none);
    }

    /// The MP135F-DK kernel tree: kinds from the kernel's schema folders, the I2C buses with
    /// their devices, the console `/chosen` names through an alias, no merged node at a line of
    /// the blob, and the kernel checks named after dtc's and dt-validate's entries, the one for
    /// writes with no effect too.
    #[test]
    fn the_mp135_kernel_tree() {
        let Some(build) = crate::kernel::linux_build() else {
            return;
        };
        let dtb = build.join("arch/arm/boot/dts/st/stm32mp135f-dk.dtb");
        let mut p = Project::open(&dtb, None, &crate::config::Zephyr::default()).unwrap();
        let goodix = p.find("goodix").unwrap();
        let k = &p.kinds()[&goodix.path];
        assert_eq!((k.word.as_str(), k.family), ("input", Family::Sensors));
        let b = board(&p, &|_| true);
        let i2c5 = b.buses.iter().find(|b| b.who == "i2c5").unwrap();
        let on: Vec<&str> = i2c5.devices.iter().map(|d| d.who.as_str()).collect();
        assert_eq!(on, ["stmipi", "gc2145", "goodix"]);
        assert_eq!(
            (b.roles[0].who.as_str(), &b.roles[0].roles[..]),
            ("uart4", &["stdout-path".to_string()][..])
        );
        let s = sources(&p, goodix);
        assert!(s.merged.is_none() && !s.layers.is_empty());
        // dtc and dt-validate are left running; without dt-validate or the schema its entry says
        // what is missing.
        drop(p.check());
        let checked = problems(&p).checked;
        assert_eq!(checked[0], "dtc running…");
        let crate::project::Context::Kernel(k) = &p.context else {
            panic!("not a kernel build")
        };
        let path = std::env::var_os("PATH").unwrap_or_default();
        let schema = crate::schema::validate(k, &dtb, &path);
        assert_eq!(
            checked[1],
            schema.err().unwrap_or("dt-validate running…".into())
        );
        assert_eq!(
            checked[2..],
            [
                "references",
                "pin conflicts",
                "register overlaps",
                "writes with no effect",
                "the other checks are Zephyr only"
            ]
        );
    }

    /// A kernel tree's Files names the schema with the files it refers to, without property
    /// lists or the dtschema files it cannot reach, a child schema under its parent, a legacy
    /// file for a vendor's compatible, else why there is none; a blob alone names nothing.
    #[test]
    fn kernel_bindings() {
        let dir = std::env::temp_dir().join(format!("{}-kernel-bindings", crate::NAME));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("k.dts");
        let text = "/dts-v1/;\n/ {\n\tu { compatible = \"st,stm32h7-uart\"; };\n\
                    \tt { compatible = \"st,stm32-timers\";\n\
                    \t\tpwm { compatible = \"st,stm32-pwm\"; };\n\t};\n\
                    \tt2 { compatible = \"st,stm32-timers\";\n\
                    \t\tmid { pwm { compatible = \"st,stm32-pwm\"; }; };\n\t};\n\
                    \tx { compatible = \"acme,widget\", \"st,stm32h7-uart\"; };\n\
                    \tw { compatible = \"acme,none\", \"acme,widget\"; };\n\
                    \tl { compatible = \"legacy\"; };\n\tplain { };\n};\n";
        std::fs::write(&file, text).unwrap();
        let cfg = crate::config::Zephyr::default();
        let mut p = Project::open(&file, None, &cfg).unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux");
        let source = fixtures.join("linux_binding");
        p.tree = Tree::Annotated;
        p.context = crate::project::Context::Kernel(crate::kernel::Kernel {
            dir: dir.clone(),
            source: source.clone(),
            arch: "arm".into(),
        });
        let of = |path: &str, prop: Option<&str>| {
            let chain = p
                .merged
                .chain(&p.merged.path_at(p.merged.find_path(path).unwrap().row));
            binding_of(&p, &chain, prop)
        };
        let name = |b: &Binding| {
            let f = b
                .file
                .as_ref()
                .map(|f| f.file_name().unwrap().to_string_lossy());
            (f.unwrap_or_default().to_string(), b.none.clone())
        };
        let uart = of("/u", Some("dma-names"));
        assert_eq!(name(&uart).0, "st,stm32-uart.yaml");
        let bindings = dunce::canonicalize(source.join("Documentation/devicetree/bindings"));
        let serial = bindings.unwrap().join("serial/serial.yaml");
        let inc: Vec<_> = uart
            .includes
            .iter()
            .map(|i| (&*i.name, i.file.as_ref()))
            .collect();
        assert_eq!(inc, [("serial.yaml", Some(&serial))]);
        assert!(uart.missing.is_empty() && uart.required.is_empty() && uart.optional.is_empty());
        let dma = uart.property.unwrap();
        assert_eq!(
            (dma.name.as_str(), dma.choices),
            ("dma-names", vec!["rx".into(), "tx".into()])
        );
        assert_eq!(name(&of("/t/pwm", None)).0, "st,stm32-timers.yaml");
        assert_eq!(name(&of("/w", None)).0, "acme-widget.txt");
        // A child schema counts under the nearest node above with compatibles, and the first
        // compatible with a binding wins, even a legacy one.
        assert_eq!(name(&of("/t2/mid/pwm", None)).0, "st,stm32-timers.yaml");
        assert_eq!(name(&of("/x", None)).0, "acme-widget.txt");
        let dcd = of("/u", Some("dcd-gpios")).property.unwrap();
        assert_eq!(dcd.from.as_deref(), Some("serial.yaml"));
        let none = |s: &str| (String::new(), Some(s.to_string()));
        assert_eq!(name(&of("/l", None)), none("no binding found for legacy"));
        assert_eq!(name(&of("/plain", None)), none("no binding: no compatible"));
        assert_eq!(name(&of("/", None)), (String::new(), None));

        // A kernel source tree without bindings names none.
        let mut q = Project::open(&file, None, &cfg).unwrap();
        q.tree = Tree::Annotated;
        q.context = crate::project::Context::Kernel(crate::kernel::Kernel {
            dir: dir.clone(),
            source: dir.clone(),
            arch: "arm".into(),
        });
        let u = q.merged.path_at(q.merged.find_path("/u").unwrap().row);
        let b = binding_of(&q, &q.merged.chain(&u), None);
        assert!(b.file.is_none() && b.none.is_none(), "{:?}", b.none);

        let blob = fixtures.join("blob/zephyr.dtb");
        let p = Project::open(&blob, None, &cfg).unwrap();
        let n = p
            .merged
            .walk()
            .find(|n| n.path != "/" && n.compatibles().next().is_some())
            .unwrap();
        let chain = p.merged.chain(&p.merged.path_at(n.row));
        let b = binding_of(&p, &chain, None);
        assert!(b.file.is_none() && b.none.is_none(), "{:?}", b.none);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
