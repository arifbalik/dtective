//! Zephyr binding YAML: parse, include and child-binding resolution, and values split by it.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use indexmap::IndexMap;
use serde::Deserialize;

use crate::source::{Cell, Doc, Node, Piece, Property};

/// A binding with its `include:` files merged in, the way Zephyr's edtlib merges them.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Binding {
    /// The file this binding was read from.
    #[serde(skip)]
    pub path: PathBuf,
    pub compatible: Option<String>,
    pub description: Option<String>,
    /// In file order: the binding's own properties first, then those from its includes.
    #[serde(default)]
    pub properties: IndexMap<String, PropSpec>,
    pub child_binding: Option<Box<Binding>>,
    include: Option<Include>,
    /// Every file merged in, in the order they were read (includes of includes too).
    #[serde(skip)]
    pub includes: Vec<String>,
    /// Includes that were not found or did not load; the binding holds the rest.
    #[serde(skip)]
    pub missing: Vec<String>,
    /// Every other key, e.g. `clock-cells: [bus, bits]`.
    #[serde(flatten)]
    extra: IndexMap<String, Yaml>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct PropSpec {
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(rename = "enum")]
    pub choices: Option<Vec<Yaml>>,
    pub default: Option<Yaml>,
    #[serde(rename = "const")]
    pub constant: Option<Yaml>,
    pub min: Option<i64>,
    pub max: Option<i64>,
    pub min_len: Option<usize>,
    pub max_len: Option<usize>,
    #[serde(default)]
    pub deprecated: bool,
    pub target_compatibles: Option<Vec<String>>,
    pub specifier_space: Option<String>,
    /// Declared in a shared include file (see [`SHARED`]) or in a file it includes.
    #[serde(skip)]
    pub well_known: bool,
    /// The include file that declares it; `None` when the binding's own file does.
    #[serde(skip)]
    pub from: Option<String>,
}

/// A YAML value kept for display (`enum`, `default`, `const`, unknown keys).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Yaml {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<Yaml>),
    Map(IndexMap<String, Yaml>),
    Null,
}

impl fmt::Display for Yaml {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Yaml::Bool(b) => write!(f, "{b}"),
            Yaml::Int(n) => write!(f, "{n}"),
            Yaml::Float(n) => write!(f, "{n}"),
            Yaml::Str(s) => write!(f, "{s}"),
            Yaml::List(l) => {
                let items: Vec<String> = l.iter().map(Yaml::to_string).collect();
                write!(f, "[{}]", items.join(", "))
            }
            Yaml::Map(_) => write!(f, "{{...}}"),
            Yaml::Null => write!(f, "null"),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum Include {
    One(String),
    Many(Vec<IncludeItem>),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum IncludeItem {
    Name(String),
    Filtered {
        name: String,
        #[serde(flatten)]
        filter: Filter,
    },
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Filter {
    property_allowlist: Option<Vec<String>>,
    property_blocklist: Option<Vec<String>>,
    child_binding: Option<Box<Filter>>,
}

impl Binding {
    /// Cell names for a specifier space, e.g. `cells("clock")` reads `clock-cells: [bus, bits]`.
    pub fn cells(&self, space: &str) -> Option<Vec<String>> {
        match self.extra.get(&format!("{space}-cells"))? {
            Yaml::List(l) => Some(l.iter().map(Yaml::to_string).collect()),
            _ => None,
        }
    }

    /// `on-bus:`, the bus a node must sit on for this binding to match.
    pub fn on_bus(&self) -> Option<&str> {
        match self.extra.get("on-bus")? {
            Yaml::Str(s) => Some(s),
            _ => None,
        }
    }

    /// `bus:`, the buses this node provides to its children.
    pub fn buses(&self) -> Vec<&str> {
        match self.extra.get("bus") {
            Some(Yaml::Str(s)) => vec![s],
            Some(Yaml::List(l)) => l
                .iter()
                .filter_map(|b| match b {
                    Yaml::Str(s) => Some(s.as_str()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Sets `bus:`, as a kernel schema that refers to its bus's controller schema says it.
    pub(crate) fn set_bus(&mut self, bus: &str) {
        self.extra.insert("bus".into(), Yaml::Str(bus.into()));
    }
}

/// An include file is shared, and its properties well known, when bindings in more than this
/// many binding directories (`serial`, `sensor`, ...) include it. In Zephyr that is base.yaml,
/// pinctrl-device.yaml, reset-device.yaml, spi-device.yaml and i2c-device.yaml (32 directories);
/// the next, such as uart-device.yaml, are included from 14 or fewer.
pub const SHARED: usize = 20;

/// Binding files by the compatibles they declare, scanned once.
#[derive(Debug, Default)]
pub struct Index {
    dirs: Vec<PathBuf>,
    files: HashMap<OsString, PathBuf>,
    by_compatible: HashMap<String, Vec<PathBuf>>,
    shared: HashSet<OsString>,
}

impl Index {
    /// Scans the binding files under `dirs` for `compatible:` lines (child bindings too) and
    /// top-level `include:` lists.
    pub fn new(dirs: &[PathBuf]) -> Index {
        let files = files(dirs);
        let mut by_compatible: HashMap<String, Vec<PathBuf>> = HashMap::new();
        let mut users: HashMap<OsString, HashSet<&OsStr>> = HashMap::new();
        for path in files.values() {
            let Ok(text) = fs::read_to_string(path) else {
                continue;
            };
            let class = dirs
                .iter()
                .find_map(|d| path.strip_prefix(d).ok()?.iter().next());
            let mut include = false;
            for line in text.lines() {
                let rest = line.strip_prefix("include:");
                include = rest.is_some() || (include && !line.starts_with(char::is_alphanumeric));
                let names = rest
                    .unwrap_or(line)
                    .split([' ', ',', '[', ']', ':', '"', '\'']);
                for name in names.filter(|n| include && n.ends_with(".yaml")) {
                    users.entry(name.into()).or_default().extend(class);
                }
                let Some(v) = line.trim_start().strip_prefix("compatible:") else {
                    continue;
                };
                let v = v.trim().trim_matches(['"', '\'']);
                if !v.is_empty() {
                    by_compatible
                        .entry(v.into())
                        .or_default()
                        .push(path.clone());
                }
            }
        }
        by_compatible.values_mut().for_each(|v| v.sort());
        let shared = (users.into_iter())
            .filter(|(_, classes)| classes.len() > SHARED)
            .map(|(name, _)| name)
            .collect();
        Index {
            dirs: dirs.to_vec(),
            files,
            by_compatible,
            shared,
        }
    }

    /// The folder under a binding directory that holds the binding for `compatible`, such as
    /// `serial` or `sensor`.
    pub fn folder(&self, compatible: &str) -> Option<String> {
        let path = self.by_compatible.get(compatible)?.first()?;
        let under = self.dirs.iter().find_map(|d| path.strip_prefix(d).ok())?;
        let mut parts = under.iter();
        let folder = parts.next().filter(|_| parts.next().is_some())?;
        Some(folder.to_string_lossy().into())
    }

    /// Every binding for `compatible`, one per `on-bus:`, includes resolved. A binding that
    /// declares it in a `child-binding:` gives that child binding.
    pub fn get(&self, compatible: &str) -> Vec<Binding> {
        let paths = self.by_compatible.get(compatible).into_iter().flatten();
        paths
            .filter_map(|p| {
                let mut b = load(p, &self.files, &self.shared).ok()?;
                while b.compatible.as_deref() != Some(compatible) {
                    b = *b.child_binding?;
                }
                Some(b)
            })
            .collect()
    }

    /// Every binding of each compatible in `doc`, as [`Index::get`] gives them.
    pub fn found(&self, doc: &Doc) -> HashMap<String, Vec<Binding>> {
        let mut found = HashMap::new();
        for c in doc.walk().flat_map(Node::compatibles) {
            if !found.contains_key(c) {
                found.insert(c.to_string(), self.get(c));
            }
        }
        found
    }

    /// The binding files for `compatible` that do not load, with the reason.
    pub fn broken(&self, compatible: &str) -> Vec<(&PathBuf, String)> {
        let paths = self.by_compatible.get(compatible).into_iter().flatten();
        let err = |p| load(p, &self.files, &self.shared).err();
        paths
            .filter_map(|p| Some((p, format!("{:#}", err(p)?))))
            .collect()
    }

    /// The binding file named `name`, as an `include:` names it.
    pub fn file(&self, name: &str) -> Option<&PathBuf> {
        self.files.get(OsStr::new(name))
    }

    /// The binding for `compatible`, a bus suffix (`on-bus`) not told apart: the file named
    /// after the compatible, else the first by path.
    pub fn one(&self, compatible: &str) -> Option<Binding> {
        let mut all = self.get(compatible);
        let name = format!("{compatible}.yaml");
        let named = all
            .iter()
            .position(|b| b.path.file_name() == Some(name.as_ref()));
        named
            .map(|i| all.swap_remove(i))
            .or_else(|| all.into_iter().next())
    }
}

/// Binding files under `dirs` by file name; the first directory wins.
pub fn files(dirs: &[PathBuf]) -> HashMap<OsString, PathBuf> {
    let mut map = HashMap::new();
    for entry in dirs
        .iter()
        .flat_map(|d| walkdir::WalkDir::new(d).sort_by_file_name())
    {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yaml" | "yml")
        ) {
            map.entry(entry.file_name().to_owned())
                .or_insert_with(|| path.to_owned());
        }
    }
    map
}

/// The binding among `all`, the bindings of `compatible`, for a node on one of `buses`: the one
/// for the first bus that has one, else one for no bus, else the file named after the
/// compatible, else the first.
pub fn pick<'a>(all: &'a [Binding], compatible: &str, buses: &[&str]) -> Option<&'a Binding> {
    let name = format!("{compatible}.yaml");
    (buses.iter())
        .find_map(|bus| all.iter().find(|b| b.on_bus() == Some(*bus)))
        .or_else(|| all.iter().find(|b| b.on_bus().is_none()))
        .or_else(|| (all.iter()).find(|b| b.path.file_name() == Some(name.as_ref())))
        .or_else(|| all.first())
}

/// The node's binding as edtlib picks it (`Node._init_binding`), `all` giving every binding of a
/// compatible: per compatible in order, the binding for one of `on_buses`, else one for no bus;
/// without a compatible, the `child-binding` of `parent`. `Err` holds the buses of the bindings
/// that are for another bus.
pub fn choose<'a>(
    node: &Node,
    parent: Option<&'a Binding>,
    on_buses: &[&str],
    all: &dyn Fn(&str) -> &'a [Binding],
) -> Result<Option<&'a Binding>, Vec<&'a str>> {
    if node.prop("compatible").is_none() {
        return Ok(parent.and_then(|b| b.child_binding.as_deref()));
    }
    let mut other_bus = Vec::new();
    for c in node.compatibles() {
        let all = all(c);
        let on_bus = on_buses
            .iter()
            .find_map(|bus| all.iter().find(|b| b.on_bus() == Some(*bus)));
        if let Some(b) = on_bus.or_else(|| all.iter().find(|b| b.on_bus().is_none())) {
            return Ok(Some(b));
        }
        other_bus.extend(all.iter().filter_map(Binding::on_bus));
    }
    Err(other_bus)
}

/// The buses `child` sits on, under a node with `binding` on `on_buses`: the node's `bus:`, else
/// the node's own; none for fixed-partitions, which edtlib matches on any bus.
pub fn child_buses<'a>(
    binding: Option<&'a Binding>,
    on_buses: &[&'a str],
    child: &Node,
) -> Vec<&'a str> {
    if child.compatibles().any(|c| c == "fixed-partitions") {
        return Vec::new();
    }
    match binding.map(Binding::buses) {
        Some(b) if !b.is_empty() => b,
        _ => on_buses.to_vec(),
    }
}

/// The binding of `node` in `doc` that Files and the checks show: [`choose`] from the root down,
/// by the bus of the nodes above; for a node edtlib gives none, [`pick`] by compatible.
pub fn shown<'a>(node: &Node, doc: &Doc, all: &dyn Fn(&str) -> &'a [Binding]) -> Option<Binding> {
    let mut chain = vec![node];
    while let Some(up) = parent(doc, chain[chain.len() - 1]) {
        chain.push(up);
    }
    let (mut binding, mut on_buses) = (None, Vec::new());
    for (i, n) in chain.iter().rev().enumerate() {
        if i > 0 {
            on_buses = child_buses(binding, &on_buses, n);
        }
        binding = choose(n, binding, &on_buses, all).ok().flatten();
    }
    binding
        .cloned()
        .or_else(|| node_binding(node, doc, &|c| pick(all(c), c, &[]).cloned()))
}

/// Reads the binding at `path`, resolving `include:` by file name in `files`; the properties of
/// the `shared` files are well known.
pub fn load(
    path: &Path,
    files: &HashMap<OsString, PathBuf>,
    shared: &HashSet<OsString>,
) -> anyhow::Result<Binding> {
    read(path, files, shared, &mut Vec::new())
}

/// `stack` holds the files being merged, so an include cycle ends.
fn read(
    path: &Path,
    files: &HashMap<OsString, PathBuf>,
    shared: &HashSet<OsString>,
    stack: &mut Vec<PathBuf>,
) -> anyhow::Result<Binding> {
    let text = fs::read_to_string(path).with_context(|| crate::slashed(path))?;
    let mut binding: Binding =
        serde_saphyr::from_str(&text).with_context(|| crate::slashed(path))?;
    binding.path = path.to_owned();
    stack.push(path.to_owned());
    resolve(&mut binding, files, shared, stack);
    stack.pop();
    // A shared file's own properties and those of the files it includes (pm.yaml in base.yaml).
    if path.file_name().is_some_and(|f| shared.contains(f)) {
        binding
            .properties
            .values_mut()
            .for_each(|p| p.well_known = true);
    }
    Ok(binding)
}

fn resolve(
    binding: &mut Binding,
    files: &HashMap<OsString, PathBuf>,
    shared: &HashSet<OsString>,
    stack: &mut Vec<PathBuf>,
) {
    let items = match binding.include.take() {
        None => vec![],
        Some(Include::One(name)) => vec![IncludeItem::Name(name)],
        Some(Include::Many(items)) => items,
    };
    for item in items {
        let (name, filter) = match item {
            IncludeItem::Name(name) => (name, Filter::default()),
            IncludeItem::Filtered { name, filter } => (name, filter),
        };
        let path = files.get(&OsString::from(&name));
        if path.is_some_and(|p| stack.contains(p)) {
            continue; // a cycle: that file is being merged already
        }
        match path.map(|p| read(p, files, shared, stack)) {
            Some(Ok(mut included)) => {
                binding.includes.push(name);
                apply(&mut included, &filter);
                merge(binding, included);
            }
            _ => binding.missing.push(name),
        }
    }
    // A file read through two includes (base.yaml) is listed once.
    let mut seen = HashSet::new();
    binding.includes.retain(|i| seen.insert(i.clone()));
    if let Some(child) = &mut binding.child_binding {
        child.path.clone_from(&binding.path);
        resolve(child, files, shared, stack);
    }
}

/// `property-allowlist`, `property-blocklist` and their `child-binding:` levels.
fn apply(binding: &mut Binding, filter: &Filter) {
    if let Some(allow) = &filter.property_allowlist {
        binding.properties.retain(|name, _| allow.contains(name));
    } else if let Some(block) = &filter.property_blocklist {
        binding.properties.retain(|name, _| !block.contains(name));
    }
    if let (Some(child), Some(child_filter)) = (&mut binding.child_binding, &filter.child_binding) {
        apply(child, child_filter);
    }
}

/// Merges an included binding into `to`: values already in `to` win, `required` and
/// `well_known` are ORed.
fn merge(to: &mut Binding, from: Binding) {
    to.compatible = to.compatible.take().or(from.compatible);
    to.description = to.description.take().or(from.description);
    let file = from
        .path
        .file_name()
        .map(|f| f.to_string_lossy().to_string());
    for (name, mut spec) in from.properties {
        let Some(t) = to.properties.get_mut(&name) else {
            spec.from = spec.from.or(file.clone());
            to.properties.insert(name, spec);
            continue;
        };
        t.kind = t.kind.take().or(spec.kind);
        t.description = t.description.take().or(spec.description);
        t.required |= spec.required;
        t.well_known |= spec.well_known;
        t.choices = t.choices.take().or(spec.choices);
        t.default = t.default.take().or(spec.default);
        t.constant = t.constant.take().or(spec.constant);
        t.min = t.min.or(spec.min);
        t.max = t.max.or(spec.max);
        t.min_len = t.min_len.or(spec.min_len);
        t.max_len = t.max_len.or(spec.max_len);
        t.deprecated |= spec.deprecated;
        t.target_compatibles = t.target_compatibles.take().or(spec.target_compatibles);
        t.specifier_space = t.specifier_space.take().or(spec.specifier_space);
    }
    match (&mut to.child_binding, from.child_binding) {
        (Some(t), Some(f)) => merge(t, *f),
        (t @ None, f) => *t = f,
        _ => {}
    }
    to.includes.extend(from.includes);
    to.missing.extend(from.missing);
    for (key, value) in from.extra {
        to.extra.entry(key).or_insert(value);
    }
}

/// The cells of `prop` in order, across its `<...>` pieces.
pub fn cells(prop: &Property) -> impl Iterator<Item = &Cell> {
    prop.value.iter().flat_map(|p| match p {
        Piece::Cells { cells, .. } => cells.as_slice(),
        _ => &[],
    })
}

/// The cells of `prop` split into entries of `widths.len()` fields, field `i` joined from
/// `widths[i]` cells; `None` when a cell is not a number or the entries do not split evenly.
fn fields(prop: &Property, widths: &[usize]) -> Option<Vec<Vec<u128>>> {
    let nums: Vec<u64> = cells(prop)
        .map(|c| match c {
            Cell::Num(n) => Some(*n),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let entry = widths.iter().try_fold(0usize, |a, w| a.checked_add(*w))?;
    if entry == 0 || nums.is_empty() || !nums.len().is_multiple_of(entry) {
        return None;
    }
    let join = |cells: &[u64]| {
        cells
            .iter()
            .fold(0u128, |acc, c| (acc << 32) | u128::from(*c))
    };
    let split = |e: &[u64]| {
        let mut at = 0;
        let field = |w: &usize| {
            at += w;
            join(&e[at - w..at])
        };
        widths.iter().map(field).collect()
    };
    Some(nums.chunks(entry).map(split).collect())
}

/// `#address-cells` (default 2) and `#size-cells` (default 1) of `node`.
fn address_size(node: Option<&Node>) -> (usize, usize) {
    let get = |p, d| node.and_then(|n| num(n, p)).unwrap_or(d) as usize;
    (get("#address-cells", 2), get("#size-cells", 1))
}

/// `prop` as `reg` entries split by the parent's `#address-cells` (default 2) and `#size-cells`
/// (default 1): address and size, the size `None` when `#size-cells` is 0; `None` when its cells
/// are not all numbers or do not split evenly.
pub fn regs(prop: &Property, parent: Option<&Node>) -> Option<Vec<(u128, Option<u128>)>> {
    let (address_cells, size_cells) = address_size(parent);
    let entries = fields(prop, &[address_cells, size_cells])?;
    let entry = |f: Vec<u128>| (f[0], (size_cells > 0).then_some(f[1]));
    Some(entries.into_iter().map(entry).collect())
}

/// `prop` (`ranges` or `dma-ranges`) of `node` as child address, parent address and size per
/// entry, by the node's own `#address-cells`/`#size-cells` and its parent's `#address-cells`;
/// `None` when the cells are not all numbers or do not split.
fn ranges(prop: &Property, node: Option<&Node>, parent: Option<&Node>) -> Option<Vec<Vec<u128>>> {
    let (child_cells, size_cells) = address_size(node);
    let parent_cells = address_size(parent).0;
    fields(prop, &[child_cells, parent_cells, size_cells])
}

/// `address`, a `reg` address of the last node in `nodes` (root first), translated through the
/// `ranges` of every node above it to the CPU address Zephyr's `DT_REG_ADDR` gives, as edtlib
/// does: an empty `ranges` maps one to one; a node without one, or an address outside every
/// entry, ends the translation.
pub fn translate(address: u128, nodes: &[&Node]) -> u128 {
    let mut address = address;
    for i in (1..nodes.len()).rev() {
        let (bus, above) = (nodes[i - 1], i.checked_sub(2).map(|g| nodes[g]));
        let Some(p) = bus.prop("ranges") else { break };
        if p.value.is_empty() {
            continue;
        }
        let entries = ranges(p, Some(bus), above).unwrap_or_default();
        let hit = |e: &&Vec<u128>| e[0] <= address && address - e[0] < e[2];
        let Some(e) = entries.iter().find(hit) else {
            break;
        };
        address = e[1].saturating_add(address - e[0]);
    }
    address
}

/// The specifier space of a phandle-array property, as edtlib derives it.
pub(crate) fn space(name: &str, spec: Option<&PropSpec>) -> Option<String> {
    if let Some(s) = spec.and_then(|s| s.specifier_space.clone()) {
        return Some(s);
    }
    if name == "interrupts-extended" {
        return Some("interrupt".into());
    }
    ["gpio", "io-channel", "counter-capture"]
        .into_iter()
        .find(|g| name.ends_with(&format!("{g}s")))
        .map(Into::into)
        .or_else(|| name.strip_suffix('s').map(Into::into))
}

/// One phandle-array entry: its target and the cells after the reference.
#[derive(Debug, Clone)]
pub struct Entry<'a> {
    pub target: &'a Node,
    pub cells: Vec<Cell>,
    /// Cell names from the target's binding (`clock-cells: [bus, bits]`); empty without one.
    pub names: Vec<String>,
}

/// `prop` split into phandle-array entries by the targets' `#<space>-cells`, e.g.
/// `clocks = <&rcc 0x700 0x10000>, <&rcc 0x13 0x1>`; `None` when it is not a phandle-array or
/// does not split.
pub fn specifiers<'a>(
    prop: &Property,
    doc: &'a Doc,
    spec: Option<&PropSpec>,
    lookup: &dyn Fn(&str) -> Option<Binding>,
) -> Option<Vec<Entry<'a>>> {
    let kind = spec.and_then(|s| s.kind.as_deref());
    if !matches!(kind, None | Some("phandle-array" | "compound")) {
        return None;
    }
    let space = space(&prop.name, spec)?;
    let cells: Vec<&Cell> = cells(prop).collect();
    let mut entries = Vec::new();
    let mut i = 0;
    while i < cells.len() {
        let Cell::Ref(r) = cells[i] else { return None };
        let target = target(doc, r)?;
        let n = num(target, &format!("#{space}-cells"))? as usize;
        let args = cells[i + 1..].get(..n)?;
        let names = node_binding(target, doc, lookup)
            .and_then(|b| b.cells(&space))
            .unwrap_or_default();
        entries.push(Entry {
            target,
            cells: args.iter().map(|c| (*c).clone()).collect(),
            names,
        });
        i += 1 + n;
    }
    (!entries.is_empty()).then_some(entries)
}

/// The binding of `node` in `doc` as edtlib gives it: by compatible, else the `child-binding` as
/// many levels down in the binding of the nearest node above with a compatible as `node` is below it.
pub fn node_binding(
    node: &Node,
    doc: &Doc,
    lookup: &dyn Fn(&str) -> Option<Binding>,
) -> Option<Binding> {
    let (mut owner, mut depth) = (node, 0);
    while owner.prop("compatible").is_none() {
        owner = parent(doc, owner)?;
        depth += 1;
    }
    let mut b = owner.compatibles().find_map(lookup)?;
    for _ in 0..depth {
        b = *b.child_binding?;
    }
    Some(b)
}

/// The node above `node` in `doc`.
pub fn parent<'a>(doc: &'a Doc, node: &Node) -> Option<&'a Node> {
    let (up, _) = node.path.rsplit_once('/').filter(|_| node.path != "/")?;
    doc.find_path(if up.is_empty() { "/" } else { up })
}

/// The interrupt parent of the last node in `nodes` (root first): the nearest `interrupt-parent`.
pub fn interrupt_parent<'a>(nodes: &[&Node], doc: &'a Doc) -> Option<&'a Node> {
    let p = nodes
        .iter()
        .rev()
        .find_map(|n| n.prop("interrupt-parent"))?;
    target(doc, p.refs().first()?)
}

/// The first cell of a `<n>` property.
pub fn num(node: &Node, prop: &str) -> Option<u64> {
    match node.prop(prop)?.value.first()? {
        Piece::Cells { cells, .. } => match cells.first()? {
            Cell::Num(n) => Some(*n),
            _ => None,
        },
        _ => None,
    }
}

/// The node a reference (a label, or a path starting with `/`) points at.
pub fn target<'a>(doc: &'a Doc, r: &str) -> Option<&'a Node> {
    if r.starts_with('/') {
        doc.find_path(r)
    } else {
        doc.find_label(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs() -> Option<Vec<PathBuf>> {
        Some(vec![crate::workspace_dir("zephyr/dts/bindings")?])
    }

    fn cells(cells: Vec<Cell>) -> Vec<Piece> {
        vec![Piece::Cells { bits: 32, cells }]
    }

    fn prop(name: &str, value: Vec<Piece>, raw: &str) -> Property {
        Property {
            name: name.into(),
            value,
            raw: raw.into(),
            ..Default::default()
        }
    }

    /// One rule picks a binding for Files and for the checks: the node's bus, else no bus, else
    /// the file named after the compatible, else the first by path.
    #[test]
    fn pick_by_bus_then_name() {
        let b = |file: &str, bus: Option<&str>| Binding {
            path: PathBuf::from(file),
            extra: bus
                .map(|b| ("on-bus".into(), Yaml::Str(b.into())))
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let file = |all: &[Binding], buses: &[&str]| {
            let p = pick(all, "x,y", buses).map(|b| b.path.to_str().unwrap().to_string());
            p.unwrap_or_default()
        };
        let all = [
            b("a/x,y-i2c.yaml", Some("i2c")),
            b("b/x,y.yaml", Some("spi")),
        ];
        assert_eq!(file(&all, &["i2c"]), "a/x,y-i2c.yaml");
        assert_eq!(file(&all, &[]), "b/x,y.yaml");
        let all = [
            b("a/x,y-i2c.yaml", Some("i2c")),
            b("b/x,y-spi.yaml", Some("spi")),
        ];
        assert_eq!(file(&all, &[]), "a/x,y-i2c.yaml");
        let all = [b("a/x,y.yaml", Some("i2c")), b("b/x,y-any.yaml", None)];
        assert_eq!(file(&all, &[]), "b/x,y-any.yaml");
        assert_eq!(file(&[], &[]), "");
    }

    fn node(path: &str, labels: &[&str], props: Vec<Property>) -> Node {
        Node {
            name: path.rsplit('/').next().unwrap_or_default().into(),
            path: path.into(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
            props,
            ..Default::default()
        }
    }

    fn no_lookup(_: &str) -> Option<Binding> {
        None
    }

    #[test]
    fn stm32_uart_with_includes() {
        let Some(dirs) = dirs() else { return };
        let b = Index::new(&dirs).one("st,stm32-uart").expect("binding");
        assert_eq!(b.compatible.as_deref(), Some("st,stm32-uart"));
        assert_eq!(b.description.as_deref(), Some("STM32 UART"));
        assert!(b.path.ends_with("serial/st,stm32-uart.yaml"));
        // From st,stm32-uart-base.yaml: required ORed over base.yaml's `reg`.
        let reg = &b.properties["reg"];
        assert!(reg.required);
        assert_eq!(reg.kind.as_deref(), Some("array"));
        assert!(b.properties.contains_key("single-wire"));
        // uart-controller.yaml, with `clock-frequency` blocked.
        assert_eq!(b.properties["parity"].kind.as_deref(), Some("string"));
        assert!(!b.properties.contains_key("clock-frequency"));
        // pinctrl-device.yaml, base.yaml.
        assert!(b.properties.contains_key("pinctrl-0"));
        assert_eq!(b.properties["status"].kind.as_deref(), Some("string"));
        assert!(b.properties["status"].choices.is_some());
        assert_eq!(b.cells("clock"), None);
        // Shared includes give the well-known properties, the UART ones are its own.
        let known = |k: &str| b.properties[k].well_known;
        assert!(known("status") && known("zephyr,pm-device-runtime-auto"));
        assert!(known("pinctrl-0") && known("resets"));
        assert!(!known("current-speed") && !known("parity") && !known("single-wire"));
        // Each property names the include that declares it, an include of an include too.
        let from = |k: &str| b.properties[k].from.as_deref();
        assert_eq!(from("reg"), Some("st,stm32-uart-base.yaml"));
        assert_eq!(from("status"), Some("base.yaml"));
    }

    /// gt911 reads base.yaml and pm.yaml through both i2c-device.yaml and touchscreen-common.yaml.
    #[test]
    fn includes_listed_once() {
        let Some(dirs) = dirs() else { return };
        let b = Index::new(&dirs).one("goodix,gt911").expect("binding");
        assert_eq!(
            b.includes,
            [
                "i2c-device.yaml",
                "base.yaml",
                "pm.yaml",
                "power.yaml",
                "touchscreen-common.yaml"
            ]
        );
    }

    /// H5 `die_temp` `io-channels = <&adc3 0x10>`: adc3 has no compatible, its binding is the
    /// child-binding of `st,stm32-adc`, which names the cell `input`.
    #[test]
    fn cell_names_from_child_binding() {
        let Some((ws, build)) = crate::big_build("stm32h5f5j_dk-all") else {
            return;
        };
        let index = Index::new(&[ws.join("zephyr/dts/bindings")]);
        let doc =
            crate::source::parse(&fs::read_to_string(build.join("zephyr/zephyr.dts")).unwrap());
        let p = doc
            .find_label("die_temp")
            .unwrap()
            .prop("io-channels")
            .unwrap();
        let s = specifiers(p, &doc, None, &|c| index.one(c)).unwrap();
        assert_eq!(s[0].target.labels, ["adc3"]);
        assert_eq!(s[0].names, ["input"]);
    }

    /// Every `reg[0]` address of the big trees, translated, matches `DT_REG_ADDR` in
    /// `devicetree_generated.h`; nRF54H20 uart136 sits at 0x9d5000 on a bus mapped to 0x5f000000.
    #[test]
    fn reg_through_ranges() {
        for name in ["nrf54h20dk-all", "stm32n6570_dk-all", "mimxrt1170_evk-all"] {
            if let Some((_, build)) = crate::big_build(name) {
                reg_matches_generated(&build);
            }
        }
    }

    fn reg_matches_generated(build: &Path) {
        let doc =
            crate::source::parse(&fs::read_to_string(build.join("zephyr/zephyr.dts")).unwrap());
        let header = fs::read_to_string(
            build.join("zephyr/include/generated/zephyr/devicetree_generated.h"),
        )
        .unwrap();
        let addr = |n: &Node| {
            let nodes = doc.chain(&doc.path_at(n.row));
            let parent = nodes.len().checked_sub(2).map(|i| nodes[i]);
            let regs = regs(n.prop("reg")?, parent)?;
            Some(translate(regs[0].0, &nodes))
        };
        if let Some(uart136) = doc.find_label("uart136") {
            assert_eq!(addr(uart136), Some(0x5f9d5000));
        }
        let generated: HashMap<&str, u128> = (header.lines())
            .filter_map(|l| {
                let mut words = l.strip_prefix("#define ")?.split_whitespace();
                let id = words.next()?.strip_suffix("_REG_IDX_0_VAL_ADDRESS")?;
                Some((id, words.next()?.parse().ok()?))
            })
            .collect();
        let mut checked = 0;
        for n in doc.walk() {
            let Some(want) = generated.get(crate::usage::path_ident(&n.path).as_str()) else {
                continue;
            };
            assert_eq!(addr(n), Some(*want), "{}", n.path);
            checked += 1;
        }
        eprintln!("{}: {checked} reg addresses", build.display());
        assert!(checked > 100, "{checked}");
    }

    #[test]
    fn gpio_keys_child_binding() {
        let Some(dirs) = dirs() else { return };
        let b = Index::new(&dirs).one("gpio-keys").expect("binding");
        assert_eq!(
            b.properties["debounce-interval-ms"].default,
            Some(Yaml::Int(30))
        );
        let child = b.child_binding.as_ref().expect("child-binding");
        let gpios = &child.properties["gpios"];
        assert_eq!(gpios.kind.as_deref(), Some("phandle-array"));
        assert!(gpios.required);
        assert!(child.properties.contains_key("zephyr,code"));
    }

    #[test]
    fn gpio_leds_child_include_allowlist() {
        let Some(dirs) = dirs() else { return };
        let b = Index::new(&dirs).one("gpio-leds").expect("binding");
        let child = b.child_binding.as_ref().expect("child-binding");
        let names: Vec<&str> = child.properties.keys().map(String::as_str).collect();
        assert_eq!(names, ["gpios", "label"]);
        assert!(b.properties.contains_key("status"));
    }

    #[test]
    fn every_zephyr_binding_loads() {
        let Some(dirs) = dirs() else { return };
        let files = files(&dirs);
        // Its `reg:` is a list, which edtlib rejects as well.
        let broken = OsString::from("microchip,mpfs-mailbox.yaml");
        let failed: Vec<String> = files
            .iter()
            .filter(|(name, _)| **name != broken)
            .filter_map(|(_, p)| match load(p, &files, &HashSet::new()) {
                Err(e) => Some(format!("{e:#}")),
                Ok(b) if !b.missing.is_empty() => Some(format!("{}: {:?}", p.display(), b.missing)),
                Ok(_) => None,
            })
            .collect();
        assert!(files.len() > 1000);
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// An include cycle and a missing include still give the binding with what loaded.
    #[test]
    fn include_cycle_and_missing_include() {
        let dir =
            std::env::temp_dir().join(format!("{}-binding-{}", crate::NAME, std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let yaml = [
            (
                "a.yaml",
                "include: [b.yaml, gone.yaml]\nproperties:\n  pa:\n    type: int\n",
            ),
            (
                "b.yaml",
                "include: [a.yaml, base.yaml]\nproperties:\n  pb:\n    type: int\n",
            ),
            ("base.yaml", "properties:\n  status:\n    type: string\n"),
        ];
        for (name, text) in yaml {
            fs::write(dir.join(name), text).unwrap();
        }
        let files = files(std::slice::from_ref(&dir));
        let shared = HashSet::from(["base.yaml".into()]);
        let b = load(&dir.join("a.yaml"), &files, &shared).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        let names: Vec<&str> = b.properties.keys().map(String::as_str).collect();
        assert_eq!(names, ["pa", "pb", "status"]);
        assert_eq!(b.missing, ["gone.yaml"]);
        assert!(b.properties["status"].well_known && !b.properties["pb"].well_known);
    }

    /// Cell counts and values too large for the arithmetic do not panic.
    #[test]
    fn huge_cells() {
        let max = Cell::Num(u64::MAX);
        let parent = node(
            "/soc",
            &["gpioa"],
            vec![
                prop("#address-cells", cells(vec![Cell::Num(4)]), ""),
                prop("#size-cells", cells(vec![Cell::Num(1)]), ""),
                prop("#gpio-cells", cells(vec![max.clone()]), ""),
            ],
        );
        let reg = prop("reg", cells(vec![max.clone(); 5]), "");
        regs(&reg, Some(&parent));
        let doc = Doc {
            nodes: vec![parent],
            ..Default::default()
        };
        let gpios = prop("gpios", cells(vec![Cell::Ref("gpioa".into()), max]), "");
        assert!(specifiers(&gpios, &doc, None, &no_lookup).is_none());
    }

    #[test]
    fn unknown_compatible() {
        let Some(dirs) = dirs() else { return };
        assert!(Index::new(&dirs).one("no,such-device").is_none());
    }

    #[test]
    fn reg_address_size_range() {
        let parent = node(
            "/soc",
            &[],
            vec![
                prop("#address-cells", cells(vec![Cell::Num(1)]), "<1>"),
                prop("#size-cells", cells(vec![Cell::Num(1)]), "<1>"),
            ],
        );
        let reg = prop(
            "reg",
            cells(vec![Cell::Num(0x4001_0000), Cell::Num(0x400)]),
            "< 0x40010000 0x400 >",
        );
        let r = regs(&reg, Some(&parent));
        assert_eq!(r, Some(vec![(0x4001_0000, Some(0x400))]));
        // No parent: 2 address cells, 1 size cell.
        let reg = prop(
            "reg",
            cells(vec![Cell::Num(1), Cell::Num(0), Cell::Num(16)]),
            "",
        );
        assert_eq!(regs(&reg, None), Some(vec![(0x1_0000_0000, Some(16))]));
    }

    fn soc() -> Doc {
        let rcc = node(
            "/soc/rcc@50000000",
            &["rcc"],
            vec![
                prop("compatible", vec![Piece::Str("st,stm32h7-rcc".into())], ""),
                prop("#clock-cells", cells(vec![Cell::Num(2)]), ""),
            ],
        );
        let gpioa = node(
            "/soc/pinctrl/gpio@50002000",
            &["gpioa"],
            vec![
                prop("compatible", vec![Piece::Str("st,stm32-gpio".into())], ""),
                prop("#gpio-cells", cells(vec![Cell::Num(2)]), ""),
            ],
        );
        let mut soc = node("/soc", &[], vec![]);
        soc.children = vec![rcc, gpioa];
        let mut root = node("/", &[], vec![]);
        root.children = vec![soc];
        Doc {
            nodes: vec![root],
            ..Default::default()
        }
    }

    #[test]
    fn clocks_named_cells() {
        let Some(dirs) = dirs() else { return };
        let doc = soc();
        let clocks = prop(
            "clocks",
            vec![
                Piece::Cells {
                    bits: 32,
                    cells: vec![
                        Cell::Ref("rcc".into()),
                        Cell::Num(0x700),
                        Cell::Num(0x10000),
                    ],
                },
                Piece::Cells {
                    bits: 32,
                    cells: vec![
                        Cell::Ref("/soc/rcc@50000000".into()),
                        Cell::Num(0x13),
                        Cell::Num(1),
                    ],
                },
            ],
            "< &rcc 0x700 0x10000 >, < &rcc 0x13 0x1 >",
        );
        let spec = PropSpec {
            kind: Some("phandle-array".into()),
            ..Default::default()
        };
        let index = Index::new(&dirs);
        let lookup = |c: &str| index.one(c);
        let s = specifiers(&clocks, &doc, Some(&spec), &lookup).unwrap();
        let paths: Vec<&str> = s.iter().map(|e| e.target.path.as_str()).collect();
        assert_eq!(paths, ["/soc/rcc@50000000"; 2]);
        assert_eq!(s[0].names, ["bus", "bits"]);
        assert_eq!(s[1].cells, [Cell::Num(0x13), Cell::Num(1)]);
        // Without a binding for the target, cells stay unnamed.
        let s = specifiers(&clocks, &doc, None, &no_lookup).unwrap();
        assert!(s[0].names.is_empty());
    }

    #[test]
    fn gpios_named_cells() {
        let Some(dirs) = dirs() else { return };
        let doc = soc();
        let led = prop(
            "led-gpios",
            cells(vec![
                Cell::Ref("gpioa".into()),
                Cell::Num(5),
                Cell::Expr("GPIO_ACTIVE_LOW".into()),
            ]),
            "<&gpioa 5 GPIO_ACTIVE_LOW>",
        );
        let index = Index::new(&dirs);
        let lookup = |c: &str| index.one(c);
        let s = specifiers(&led, &doc, None, &lookup).unwrap();
        assert_eq!(s[0].target.path, "/soc/pinctrl/gpio@50002000");
        assert_eq!(s[0].names, ["pin", "flags"]);
        // A count that does not match `#gpio-cells` does not split.
        let bad = prop(
            "led-gpios",
            cells(vec![Cell::Ref("gpioa".into()), Cell::Num(5)]),
            "",
        );
        assert!(specifiers(&bad, &doc, None, &lookup).is_none());
    }
}
