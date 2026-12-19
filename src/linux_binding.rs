//! Linux kernel bindings: the dt-schema YAML files under `Documentation/devicetree/bindings`
//! that name a tree's compatibles, read into the Zephyr [`Binding`] shape for display. A binding
//! here only describes; it never makes a problem.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use regex::Regex;
use serde_json::Value;

use crate::binding::{Binding, PropSpec, Yaml};
use crate::source::Node;

/// How a schema file names a compatible, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Match {
    /// In `properties: compatible:` as the device itself (a `const`, an `enum`, or the first of
    /// an `items:` list).
    Listed,
    /// Only in the schema's `select:`, as generic schemas such as syscon.yaml pick their nodes,
    /// or by a `pattern:`, as ethernet-phy.yaml names its PHY ids.
    Select,
    /// Only after the first entry of an `items:` list: the file describes another device that
    /// falls back to this compatible.
    Fallback,
}

/// One schema file that names a compatible.
#[derive(Debug, Clone)]
pub struct Found {
    /// `path` is the schema file, `compatible` the compatible looked up, `description` the
    /// schema's; `includes` lists the files the schema itself refers to with `$ref` at its top
    /// or under `allOf:` (relative to the bindings directory), whose properties are merged in
    /// with those of the files they refer to, and `missing` the references into schemas that
    /// are not in the kernel tree, such as the dtschema package's
    /// `/schemas/graph.yaml#/properties/port`.
    pub binding: Binding,
    /// The schema file's title.
    pub title: Option<String>,
    /// The child node name or pattern under which the file describes the compatible, such as
    /// `pwm` in st,stm32-timers.yaml; `None` for the file's own node.
    pub child: Option<String>,
    /// For a child schema, the compatibles of the nearest node schema above it that names any:
    /// the parents the child is described under; empty when none above names one, as for the
    /// states in idle-states.yaml.
    pub parents: Vec<String>,
    pub how: Match,
}

/// The bindings of a set of compatibles in one kernel source tree.
#[derive(Debug, Default)]
pub struct Bindings {
    /// The bindings directory, `Documentation/devicetree/bindings`.
    pub root: PathBuf,
    /// The compatibles scanned for, sorted.
    wanted: Vec<String>,
    yaml: HashMap<String, Vec<Found>>,
    legacy: HashMap<String, Vec<PathBuf>>,
}

impl Bindings {
    /// Every schema that names `compatible`, best first: by [`Match`], the file's own node before
    /// a child schema, the file named after the compatible (`st,stm32-uart.yaml`), the schema
    /// that names the fewest compatibles, then by path.
    pub fn get(&self, compatible: &str) -> &[Found] {
        self.yaml.get(compatible).map_or(&[], Vec::as_slice)
    }

    /// The schema to show for a node with `compatible` under a node with the compatibles
    /// `parent`: the first of [`Bindings::get`] that is not a [`Match::Fallback`], since a file
    /// that only falls back to a compatible describes another device, unless the file is named
    /// after it (tcg,tpm_tis-spi.yaml), and that is the node's own schema or a child schema
    /// under one of `parent` (under no compatible when `parent` is empty), since board files
    /// describe their `simple-bus` children too.
    pub fn best(&self, compatible: &str, parent: &[&str]) -> Option<&Found> {
        self.get(compatible).iter().find(|f| {
            let under = match f.child {
                None => true,
                Some(_) if f.parents.is_empty() => parent.is_empty(),
                Some(_) => f.parents.iter().any(|p| parent.contains(&p.as_str())),
            };
            (f.how != Match::Fallback || named(&f.binding.path, compatible)) && under
        })
    }

    /// The folder under the bindings directory of the first schema that describes `compatible`
    /// itself, else of its first legacy file when no schema names it, as `serial` for serial/st,stm32-uart.yaml: the
    /// node's kind, as Zephyr's binding folders give it. A schema straight in the directory
    /// gives its name, as `trivial-devices`.
    pub fn folder(&self, compatible: &str) -> Option<String> {
        let own = self.own(compatible).map(|f| &f.binding.path);
        let none = self.get(compatible).is_empty();
        let path = own.or(self.legacy(compatible).first().filter(|_| none))?;
        let rel = path.strip_prefix(&self.root).ok()?;
        let folder = match rel.components().count() {
            1 if own.is_some() => rel.file_stem()?,
            1 => return None,
            _ => rel.iter().next()?,
        };
        Some(folder.to_string_lossy().into())
    }

    /// The first schema of `compatible` that is not a [`Match::Fallback`].
    pub fn own(&self, compatible: &str) -> Option<&Found> {
        self.get(compatible)
            .iter()
            .find(|f| f.how != Match::Fallback)
    }

    /// The legacy `.txt` binding files that mention `compatible`; they are not parsed.
    pub fn legacy(&self, compatible: &str) -> &[PathBuf] {
        self.legacy.get(compatible).map_or(&[], Vec::as_slice)
    }

    /// Whether these are the bindings of every one of `compatibles` too, so a tree read again
    /// with no new compatible needs no new scan.
    pub fn covers(&self, compatibles: &[&str]) -> bool {
        let scanned =
            |c: &&str| c.is_empty() || self.wanted.binary_search_by(|w| w.as_str().cmp(c)).is_ok();
        !self.root.as_os_str().is_empty() && compatibles.iter().all(scanned)
    }

    /// The binding to show for `node` below the nodes `above`, nearest last: for its first
    /// compatible that has one, the [`Bindings::best`] schema under its parent, else under the
    /// nearest node above with compatibles (an emc-table sits in a plain emc-tables node), else
    /// the legacy `.txt` file named after the compatible, else the first. A generic compatible
    /// without a vendor prefix, such as `cache`, only counts in its own file, since it turns up
    /// in the prose of other devices' files.
    pub fn of(&self, node: &Node, above: &[&Node]) -> Option<Shown<'_>> {
        let parent: Vec<&str> = above
            .last()
            .into_iter()
            .flat_map(|n| n.compatibles())
            .collect();
        let mut all = above
            .iter()
            .rev()
            .map(|n| n.compatibles().collect::<Vec<_>>());
        let nearest = all.find(|c| !c.is_empty()).unwrap_or_default();
        node.compatibles().find_map(|c| {
            if let Some(f) = self.best(c, &parent).or_else(|| self.best(c, &nearest)) {
                return Some(Shown::Schema(f));
            }
            let all = self.legacy(c);
            let first = all.first().filter(|_| c.contains(','));
            let own = all.iter().find(|p| named(p, c));
            own.or(first).map(|p| Shown::Legacy(p))
        })
    }
}

/// A node's binding as [`Bindings::of`] gives it.
#[derive(Debug, Clone, Copy)]
pub enum Shown<'a> {
    Schema(&'a Found),
    /// A legacy `.txt` binding, which is not parsed.
    Legacy(&'a Path),
}

/// Reads the bindings of `compatibles` from the kernel source tree `kernel`. Only the files
/// whose text names one of them, and the few that name compatibles by pattern, are parsed;
/// files that do not parse are left out.
pub fn scan(kernel: &Path, compatibles: &[&str]) -> Bindings {
    let Ok(root) = dunce::canonicalize(kernel.join("Documentation/devicetree/bindings")) else {
        return Bindings::default();
    };
    let mut wanted: Vec<&str> = compatibles
        .iter()
        .copied()
        .filter(|c| !c.is_empty())
        .collect();
    wanted.sort_unstable();
    wanted.dedup();
    let mut out = Bindings {
        root: root.clone(),
        wanted: wanted.iter().map(|c| c.to_string()).collect(),
        ..Bindings::default()
    };
    if wanted.is_empty() {
        return out;
    }
    // Bounded on both sides so `arm,gic` does not stand for `arm,gic-400`; a comma may follow,
    // as in a YAML flow list. In chunks, since one alternation of many thousand compatibles
    // outgrows the regex size limit; a chunk that still does not build finds nothing.
    let names: Vec<Regex> = (wanted.chunks(1000))
        .filter_map(|chunk| {
            let alt: Vec<String> = chunk.iter().map(|c| regex::escape(c)).collect();
            Regex::new(&format!(
                r"(?:^|[^\w,.+-])({})(?:[^\w.+-]|$)",
                alt.join("|")
            ))
            .ok()
        })
        .collect();
    // A `pattern:` in a `compatible:` block, indented deeper than the key, so the few files
    // that name compatibles only by pattern (ethernet-phy.yaml, at24.yaml) are always parsed.
    let blocks = (1..=8).map(|i| {
        let s = "  ".repeat(i);
        format!(r"^{s}compatible:[ \t]*\n(?:{s}  .*\n|[ \t]*\n)*?{s}  [ -]*pattern:")
    });
    let by_pattern = Regex::new(&format!("(?m){}", blocks.collect::<Vec<_>>().join("|")))
        .expect("a fixed regex");
    // A legacy file's examples show other devices' compatibles too, so there only the file's
    // own compatible counts, as nvidia,tegra20-gpio.txt names it only in its example, and after
    // the files whose text names it.
    let example = Regex::new(r"(?mi)^[ \t]*example").expect("a fixed regex");
    let mut loader = Loader {
        root: root.clone(),
        files: HashMap::new(),
    };
    // Each find with the number of compatibles its file names, for the order.
    let mut yaml: HashMap<String, Vec<(usize, Found)>> = HashMap::new();
    let mut late = Vec::new();
    for entry in walkdir::WalkDir::new(&root).sort_by_file_name() {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str());
        if !matches!(ext, Some("yaml" | "txt")) {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        if ext == Some("txt") {
            let examples = example.find(&text).map_or(text.len(), |m| m.start());
            for re in &names {
                // From the end of each name, so the separator after it bounds the next one.
                let mut at = 0;
                while let Some(m) = re.captures_at(&text, at).and_then(|c| c.get(1)) {
                    at = m.end();
                    if m.start() >= examples {
                        if named(path, m.as_str()) {
                            late.push((m.as_str().to_string(), path.to_owned()));
                        }
                        continue;
                    }
                    let list = out.legacy.entry(m.as_str().to_string()).or_default();
                    if list.last().is_none_or(|p| p != path) {
                        list.push(path.to_owned());
                    }
                }
            }
            continue;
        }
        if !names.iter().any(|re| re.is_match(&text)) && !by_pattern.is_match(&text) {
            continue;
        }
        let Some(schema) = loader.file(path) else {
            continue;
        };
        let title = schema["title"].as_str().map(str::to_string);
        let mut nodes = vec![(String::new(), None)];
        children(&schema, "", &mut nodes);
        // The node schemas that name compatibles, by pointer, for the parents of a child.
        let mut naming: Vec<(String, Vec<String>)> = Vec::new();
        for (pointer, child) in nodes {
            let mut node = schema.pointer(&pointer).unwrap_or(&Value::Null);
            // A child that is a `$ref` into the file, as nvidia,tegra20-emc.yaml's emc-table.
            if let Some(local) = node["$ref"].as_str().and_then(|r| r.strip_prefix('#')) {
                node = schema.pointer(local).unwrap_or(node);
            }
            let mut named = Vec::new();
            // A schema that says nothing but which compatibles are well formed, such as
            // qcom-soc.yaml, describes no device: its patterns name nothing.
            let mut own = node["properties"].as_object().into_iter().flatten();
            let describes = own.any(|(k, _)| k != "compatible" && k != "$nodename")
                || refs(node).next().is_some();
            let by: &[&str] = if describes { &wanted } else { &[] };
            let listed = &node["properties"]["compatible"];
            declared(listed, Match::Listed, by, &mut named);
            let select = &node["select"]["properties"]["compatible"];
            declared(select, Match::Select, by, &mut named);
            let total = named.len();
            let parents = (naming.iter().rev())
                .find(|(p, _)| pointer.starts_with(&format!("{p}/")))
                .map(|(_, c)| c.clone())
                .unwrap_or_default();
            if total > 0 {
                let all = named.iter().map(|(c, _)| c.clone()).collect();
                naming.push((pointer.clone(), all));
            }
            named.retain(|(c, _)| wanted.contains(&c.as_str()));
            if named.is_empty() {
                continue;
            }
            let mut binding = loader.load(path, &pointer, node);
            // A child schema without a description of its own has the file's, as its title.
            if binding.description.is_none() {
                binding.description = schema["description"].as_str().map(str::to_string);
            }
            for (c, how) in named {
                let mut binding = binding.clone();
                binding.compatible = Some(c.clone());
                let found = Found {
                    binding,
                    title: title.clone(),
                    child: child.clone(),
                    parents: parents.clone(),
                    how,
                };
                yaml.entry(c).or_default().push((total, found));
            }
        }
    }
    for (c, path) in late {
        let list = out.legacy.entry(c).or_default();
        if !list.contains(&path) {
            list.push(path);
        }
    }
    for (c, mut all) in yaml {
        all.sort_by_cached_key(|(total, f)| {
            (
                f.how,
                f.child.is_some(),
                !named(&f.binding.path, &c),
                *total,
                f.binding.path.clone(),
            )
        });
        out.yaml
            .insert(c, all.into_iter().map(|(_, f)| f).collect());
    }
    out
}

/// Adds to `out` the compatibles a `compatible:` schema names, each once with its best
/// [`Match`]; `how` is how the enclosing schema names them. A `pattern:` anchored at both ends
/// names the `wanted` compatibles it matches, at most as a [`Match::Select`], since it describes
/// a family; unanchored ones, such as at24.yaml's `c02$`, only constrain. Entries under `not:`
/// are left out.
fn declared(schema: &Value, how: Match, wanted: &[&str], out: &mut Vec<(String, Match)>) {
    let literal =
        std::iter::once(&schema["const"]).chain(schema["enum"].as_array().into_iter().flatten());
    let mut names: Vec<(&str, Match)> = literal
        .filter_map(Value::as_str)
        .map(|c| (c, how))
        .collect();
    let anchored = schema["pattern"]
        .as_str()
        .filter(|p| p.starts_with('^') && p.ends_with('$'));
    if let Some(re) = anchored.and_then(|p| Regex::new(p).ok()) {
        let family = how.max(Match::Select);
        names.extend(
            wanted
                .iter()
                .filter(|c| re.is_match(c))
                .map(|c| (*c, family)),
        );
    }
    for (c, how) in names {
        match out.iter_mut().find(|(o, _)| o == c) {
            Some((_, h)) => *h = (*h).min(how),
            None => out.push((c.to_string(), how)),
        }
    }
    let inner: Box<dyn Iterator<Item = (&str, &Value)>> = match schema {
        Value::Object(o) => Box::new(o.iter().map(|(k, v)| (k.as_str(), v))),
        Value::Array(a) => Box::new(a.iter().map(|v| ("", v))),
        _ => return,
    };
    for (key, v) in inner {
        match (key, v) {
            ("items", Value::Array(a)) => {
                for (i, v) in a.iter().enumerate() {
                    let how = if i == 0 {
                        how
                    } else {
                        how.max(Match::Fallback)
                    };
                    declared(v, how, wanted, out);
                }
            }
            (
                "const" | "enum" | "pattern" | "not" | "description" | "$comment" | "deprecated",
                _,
            ) => {}
            _ => declared(v, how, wanted, out),
        }
    }
}

/// Whether the file at `path` is named after `compatible` or after it without its vendor, as
/// st,stm32-uart.yaml or mmci.txt.
fn named(path: &Path, compatible: &str) -> bool {
    let short = compatible.split_once(',').map_or(compatible, |(_, s)| s);
    path.file_stem()
        .is_some_and(|s| s == compatible || s == short)
}

/// Adds to `out` the JSON pointer and name of every child node schema under `schema`, at
/// `pointer`: the entries of `properties:` and `patternProperties:` that are objects, at any
/// depth, also where the node's `allOf:` entries and their `then:` and `else:` add them, as
/// ti,twl.yaml its regulators.
fn children(schema: &Value, pointer: &str, out: &mut Vec<(String, Option<String>)>) {
    for key in ["properties", "patternProperties"] {
        let entries = schema[key].as_object().into_iter().flatten();
        for (name, v) in entries.filter(|(_, v)| v.is_object()) {
            let escaped = name.replace('~', "~0").replace('/', "~1");
            let at = format!("{pointer}/{key}/{escaped}");
            out.push((at.clone(), Some(name.clone())));
            children(v, &at, out);
        }
    }
    let all = schema["allOf"].as_array().into_iter().flatten().enumerate();
    let parts = all.map(|(i, v)| (format!("allOf/{i}"), v));
    let branches = ["then", "else"].map(|k| (k.to_string(), &schema[k]));
    for (key, v) in parts.chain(branches).filter(|(_, v)| v.is_object()) {
        children(v, &format!("{pointer}/{key}"), out);
    }
}

/// Parses schema files, each once per scan, and follows `$ref` between them.
struct Loader {
    root: PathBuf,
    files: HashMap<PathBuf, Option<Rc<Value>>>,
}

/// The schemas being merged, by file and JSON pointer, so a reference cycle ends.
type Stack = Vec<(PathBuf, String)>;

impl Loader {
    /// The parsed schema file at `path`, a canonical path; `None` when it is missing or does
    /// not parse.
    fn file(&mut self, path: &Path) -> Option<Rc<Value>> {
        let parse = || serde_saphyr::from_str(&fs::read_to_string(path).ok()?).ok();
        let v = self
            .files
            .entry(path.to_owned())
            .or_insert_with(|| parse().map(Rc::new));
        v.clone()
    }

    /// The binding of the schema file `path`, with the properties of the schemas it refers to
    /// at the top or under `allOf:` merged in after its own.
    fn load(&mut self, path: &Path, pointer: &str, schema: &Value) -> Binding {
        let mut b = Binding::default();
        b.path = path.to_owned();
        b.description = schema["description"].as_str().map(str::to_string);
        let mut stack = vec![(path.to_owned(), pointer.to_string())];
        self.absorb(&mut b, path, schema, &mut stack);
        // A controller's schema refers to its bus's, as st,stm32-i2c.yaml to
        // /schemas/i2c/i2c-controller.yaml: its children sit on that bus.
        let named = |r: &String| r.split('#').next().unwrap_or_default().to_string();
        let refs: Vec<String> = b.includes.iter().chain(&b.missing).map(named).collect();
        let bus = ["i2c", "spi"].into_iter().find(|bus| {
            refs.iter()
                .any(|r| r.ends_with(&format!("{bus}-controller.yaml")))
        });
        if let Some(bus) = bus {
            b.set_bus(bus);
        }
        b
    }

    /// Merges `schema`, from `file`, into `b`; a property that only another file declares
    /// names that file as the one it comes from, as in a Zephyr binding.
    fn absorb(&mut self, b: &mut Binding, file: &Path, schema: &Value, stack: &mut Stack) {
        let props = schema["properties"].as_object().into_iter().flatten();
        let from = (file != b.path).then(|| file.file_name().unwrap_or_default());
        for (name, v) in props.filter(|(n, _)| !n.starts_with('$')) {
            let mut spec = self.spec(file, v, &mut b.missing, stack);
            match b.properties.get_mut(name) {
                Some(to) => fill(to, spec),
                None => {
                    spec.from = from.map(|f| f.to_string_lossy().into());
                    b.properties.insert(name.clone(), spec);
                }
            }
        }
        // After what the files it refers to declare, so a property it only requires comes
        // from the file that declares it.
        let required = schema["required"].as_array().into_iter().flatten();
        let required: Vec<&str> = required.filter_map(Value::as_str).collect();
        for r in refs(schema) {
            let Some((key, v)) = self.target(file, r) else {
                if !b.missing.iter().any(|m| m == r) {
                    b.missing.push(r.to_string());
                }
                continue;
            };
            if stack.contains(&key) {
                continue;
            }
            let rel = key.0.strip_prefix(&self.root).unwrap_or(&key.0);
            let rel = crate::slashed(rel);
            let own = stack.len() == 1;
            if own && key.0 != b.path && !b.includes.contains(&rel) {
                b.includes.push(rel);
            }
            let f = key.0.clone();
            stack.push(key);
            self.absorb(b, &f, &v, stack);
            stack.pop();
        }
        for name in required {
            b.properties.entry(name.to_string()).or_default().required = true;
        }
    }

    /// The property schema `v` of `file`, with what the schemas it refers to say filled in.
    /// The type is the JSON `type:` or the types.yaml definition a `$ref` names. An `items:`
    /// list whose entries are all `const` or `enum` gives its values in order as the const, an
    /// `enum` entry as a list.
    fn spec(
        &mut self,
        file: &Path,
        v: &Value,
        missing: &mut Vec<String>,
        stack: &mut Stack,
    ) -> PropSpec {
        let text = |key: &str| v[key].as_str().map(str::to_string);
        let mut p = PropSpec {
            description: text("description"),
            // dt-schema reads `type: boolean` as the types.yaml `flag`.
            kind: text("type").map(|t| if t == "boolean" { "flag".into() } else { t }),
            deprecated: v["deprecated"] == Value::Bool(true),
            constant: v.get("const").map(yaml),
            choices: v.get("enum").and_then(list),
            ..PropSpec::default()
        };
        match &v["items"] {
            Value::Array(items) => {
                let each = |i: &Value| {
                    i.get("const")
                        .map(yaml)
                        .or_else(|| Some(Yaml::List(list(&i["enum"])?)))
                };
                p.constant = p.constant.or_else(|| {
                    items
                        .iter()
                        .map(each)
                        .collect::<Option<_>>()
                        .map(Yaml::List)
                });
            }
            items => {
                p.constant = p.constant.or_else(|| items.get("const").map(yaml));
                p.choices = p.choices.or_else(|| list(&items["enum"]));
            }
        }
        for r in refs(v) {
            let r2 = r.strip_prefix("http://devicetree.org").unwrap_or(r);
            if let Some(def) = r2.strip_prefix("/schemas/types.yaml#/definitions/") {
                p.kind.get_or_insert_with(|| def.to_string());
                continue;
            }
            let Some((key, t)) = self.target(file, r) else {
                if !missing.iter().any(|m| m == r) {
                    missing.push(r.to_string());
                }
                continue;
            };
            if stack.contains(&key) {
                continue;
            }
            let f = key.0.clone();
            stack.push(key);
            let from = self.spec(&f, &t, missing, stack);
            stack.pop();
            fill(&mut p, from);
        }
        p
    }

    /// The schema `r` points at from `file`, with its file and JSON pointer; `None` when the
    /// file is not in the kernel tree (the dtschema package's own schemas) or does not parse.
    fn target(&mut self, file: &Path, r: &str) -> Option<((PathBuf, String), Value)> {
        let r = r.strip_prefix("http://devicetree.org").unwrap_or(r);
        let (name, pointer) = r.split_once('#').unwrap_or((r, ""));
        let path = match name.strip_prefix("/schemas/") {
            _ if name.is_empty() => file.to_owned(),
            Some(rest) => dunce::canonicalize(self.root.join(rest)).ok()?,
            None => dunce::canonicalize(file.parent()?.join(name)).ok()?,
        };
        let v = self.file(&path)?.pointer(pointer)?.clone();
        Some(((path, pointer.to_string()), v))
    }
}

/// The `$ref`s of a schema: its own, then those of its `allOf:` entries.
fn refs(schema: &Value) -> impl Iterator<Item = &str> {
    let all = schema["allOf"].as_array().into_iter().flatten();
    let refs = std::iter::once(schema).chain(all).map(|s| &s["$ref"]);
    refs.filter_map(Value::as_str)
}

/// Fills what `to` leaves open from `from`.
fn fill(to: &mut PropSpec, from: PropSpec) {
    to.kind = to.kind.take().or(from.kind);
    to.description = to.description.take().or(from.description);
    to.constant = to.constant.take().or(from.constant);
    to.choices = to.choices.take().or(from.choices);
    to.required |= from.required;
    to.deprecated |= from.deprecated;
}

fn yaml(v: &Value) -> Yaml {
    serde_json::from_value(v.clone()).unwrap_or(Yaml::Null)
}

fn list(v: &Value) -> Option<Vec<Yaml>> {
    Some(v.as_array()?.iter().map(yaml).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kernel source tree of the test build (`DTECTIVE_LINUX_BUILD`, else
    /// ~/Work/linux-build/arm-multi_v7), through its `source` link; `None`, with a note, without one.
    fn kernel() -> Option<PathBuf> {
        let build = std::env::var_os("DTECTIVE_LINUX_BUILD")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                Some(PathBuf::from(std::env::var_os("HOME")?).join("Work/linux-build/arm-multi_v7"))
            })?;
        let source = [build.join("source"), build.clone()]
            .into_iter()
            .find(|s| s.join("Documentation/devicetree/bindings").is_dir());
        if source.is_none() {
            eprintln!("skipped: no kernel source for {}", build.display());
        }
        source
    }

    /// The compatibles in the devicetree source `dts` and the files it includes, each once.
    fn dts_compatibles(kernel: &Path, dts: &Path) -> Vec<String> {
        let include = Regex::new(r#"(?m)^\s*(?:#include|/include/)\s*[<"]([^>"]+)[>"]"#).unwrap();
        let compatible = Regex::new(r"(?s)\bcompatible\s*=([^;]*);").unwrap();
        let quoted = Regex::new(r#""([^"]*)""#).unwrap();
        let prefixes = kernel.join("scripts/dtc/include-prefixes");
        let (mut out, mut todo) = (Vec::new(), vec![dts.to_owned()]);
        while let Some(file) = todo.pop() {
            let text = fs::read_to_string(&file).unwrap();
            for c in include.captures_iter(&text) {
                let dirs = [file.parent().unwrap().to_owned(), prefixes.clone()];
                if !c[1].ends_with(".h") {
                    todo.extend(dirs.iter().map(|d| d.join(&c[1])).find(|p| p.is_file()));
                }
            }
            for c in compatible.captures_iter(&text) {
                for q in quoted.captures_iter(&c[1]) {
                    if !out.contains(&q[1].to_string()) {
                        out.push(q[1].to_string());
                    }
                }
            }
        }
        out
    }

    fn names_of(paths: &[PathBuf]) -> Vec<String> {
        let name = |p: &PathBuf| p.file_name().unwrap().to_string_lossy().into();
        paths.iter().map(name).collect()
    }

    fn names(found: &[Found]) -> Vec<(String, Match)> {
        let name = |f: &Found| f.binding.path.file_name().unwrap().to_string_lossy().into();
        found.iter().map(|f| (name(f), f.how)).collect()
    }

    #[test]
    fn fixture() {
        let kernel =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux/linux_binding");
        let wanted = [
            "st,stm32h7-uart",
            "st,stm32mp13-rcc",
            "syscon",
            "st,stm32-pwm",
            "st,stm32-sdmmc2",
            "arm,pl18x",
            "arm,primecell",
            "st,stm32-sai-sub-a",
            "st,stm32-timers",
            "acme,widget",
            "acme,none",
            // A prefix of st,stm32h7-uart, which the text filter must not take for it.
            "st,stm32h7",
        ];
        let b = scan(&kernel, &wanted);

        let uart = b.best("st,stm32h7-uart", &[]).unwrap();
        assert_eq!(
            uart.title.as_deref(),
            Some("STMicroelectronics STM32 USART")
        );
        assert_eq!(uart.binding.compatible.as_deref(), Some("st,stm32h7-uart"));
        assert_eq!(uart.binding.includes, ["serial/serial.yaml"]);
        // rs485.yaml is GPL-2.0 only, so not among the fixtures: as out of reach as dtschema's
        // graph.yaml, which serial.yaml refers to.
        let missing = ["rs485.yaml#", "/schemas/graph.yaml#/properties/port"];
        assert_eq!(uart.binding.missing, missing);
        let props = &uart.binding.properties;
        assert_eq!(props["st,hw-flow-ctrl"].kind.as_deref(), Some("flag"));
        assert_eq!(props["rx-threshold"].kind.as_deref(), Some("uint32"));
        assert_eq!(props["rx-tx-swap"].kind.as_deref(), Some("flag"));
        assert!(props["reg"].required && !props["dmas"].required);
        let cts = props["cts-gpios"].description.as_deref().unwrap();
        assert!(cts.starts_with("Must contain a GPIO specifier"), "{cts}");
        let rx_tx = Some(vec![Yaml::Str("rx".into()), Yaml::Str("tx".into())]);
        assert_eq!(props["dma-names"].choices, rx_tx);
        assert!(!props.contains_key("$nodename"));
        // A property names the include that declares it, unless the schema does too.
        assert_eq!(props["dcd-gpios"].from.as_deref(), Some("serial.yaml"));
        assert_eq!(props["cts-gpios"].from, None);

        // A node's kind is its schema's folder; a file that only falls back to a compatible
        // gives it none.
        assert_eq!(b.folder("st,stm32h7-uart").as_deref(), Some("serial"));
        assert_eq!(b.folder("st,stm32-timers").as_deref(), Some("mfd"));
        assert_eq!(b.folder("syscon"), None);

        let rcc = b.best("st,stm32mp13-rcc", &[]).unwrap();
        let cells = &rcc.binding.properties["#clock-cells"];
        assert_eq!(cells.constant, Some(Yaml::Int(1)));

        // A file that lists a compatible only as the fallback describes another device.
        assert_eq!(
            names(b.get("syscon")),
            [("st,stm32mp1-rcc.yaml".into(), Match::Fallback)]
        );
        assert!(b.best("syscon", &[]).is_none());
        assert!(b.best("arm,primecell", &[]).is_none());
        assert_eq!(
            names(b.get("arm,pl18x")),
            [("arm,pl18x.yaml".into(), Match::Listed)]
        );
        assert_eq!(b.best("st,stm32-sdmmc2", &[]).unwrap().how, Match::Listed);
        assert!(b.get("st,stm32h7").is_empty());

        // An items list of consts is the const list.
        let timers = b.best("st,stm32-timers", &[]).unwrap();
        let int = Some(Yaml::List(vec![Yaml::Str("int".into())]));
        assert_eq!(timers.binding.properties["clock-names"].constant, int);

        // Child schemas count under their parent only, by const or by pattern, and have the
        // file's description when they have none of their own.
        assert!(b.best("st,stm32-pwm", &[]).is_none());
        let pwm = b.best("st,stm32-pwm", &["st,stm32-timers"]).unwrap();
        assert_eq!(pwm.child.as_deref(), Some("pwm"));
        assert_eq!(
            pwm.title.as_deref(),
            Some("STMicroelectronics STM32 Timers")
        );
        assert_eq!(pwm.binding.description, timers.binding.description);
        assert!(pwm.binding.description.is_some());
        let sai = b.best("st,stm32-sai-sub-a", &["st,stm32h7-sai"]).unwrap();
        assert_eq!(sai.child.as_deref(), Some("^audio-controller@[0-9a-f]+$"));
        assert_eq!(sai.how, Match::Select);

        let legacy = b.legacy("acme,widget");
        assert!(legacy.len() == 1 && legacy[0].ends_with("misc/acme-widget.txt"));
        assert!(b.get("acme,widget").is_empty() && b.get("acme,none").is_empty());
    }

    /// Select, patterns, `$ref` pointers and cycles, legacy lists, odd input, on schemas
    /// written here.
    #[test]
    fn edge_cases() {
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("{}-linux-binding-{pid}", crate::NAME));
        let bindings = dir.join("Documentation/devicetree/bindings/t");
        fs::create_dir_all(&bindings).unwrap();
        let files = [
            (
                "one.yaml",
                "title: One\nproperties:\n  compatible:\n    const: t,one\n  foo:\n    \
                 $ref: '#/$defs/foo'\nallOf:\n  - $ref: two.yaml#\n$defs:\n  foo:\n    \
                 description: From a pointer.\n",
            ),
            (
                "two.yaml",
                "title: Two\nproperties:\n  bar:\n    description: From two.\nallOf:\n  - \
                 $ref: one.yaml#\n",
            ),
            (
                "generic.yaml",
                "title: Generic\nselect:\n  properties:\n    compatible:\n      contains:\n        \
                 const: t,picked\nproperties:\n  compatible:\n    minItems: 1\n  reg: true\n",
            ),
            (
                "family.yaml",
                "title: Family\nproperties:\n  compatible:\n    oneOf:\n      - pattern: \
                 '^t,fam-[0-9]+$'\n      - items:\n          pattern: c02$\n  reg: true\n",
            ),
            (
                "naming.yaml",
                "title: Naming convention\nproperties:\n  compatible:\n    contains:\n      \
                 pattern: '^t,.*$'\n",
            ),
            (
                "legacy.txt",
                "compatible: t,txta t,txtb\n\nExample:\n  compatible = \"t,txtc\";\n",
            ),
            ("a,txtd.txt", "Example:\n  compatible = \"t,txtd\";\n"),
            ("txtd.txt", "compatible: t,txtd\n"),
            (
                "t,txtd.txt",
                "compatible: t,txt<n>\n\nExample:\n  compatible = \"t,txtd\", \"t,txte\";\n",
            ),
            (
                "t,fb.yaml",
                "title: Fallback\nproperties:\n  compatible:\n    items:\n      - const: t,dev\n      \
                 - const: t,fb\n  reg: true\n",
            ),
            (
                "parent.yaml",
                "title: Parent\nproperties:\n  compatible:\n    const: t,par\n  reg: true\n\
                 patternProperties:\n  '^table@':\n    $ref: '#/$defs/table'\n\
                 allOf:\n  - if:\n      properties:\n        compatible:\n          const: t,par\n    \
                 then:\n      patternProperties:\n        '^kid-':\n          properties:\n            \
                 compatible:\n              const: t,kid\n            reg: true\n\
                 $defs:\n  table:\n    properties:\n      compatible:\n        const: t,table\n      \
                 reg: true\n",
            ),
        ];
        for (name, text) in files {
            fs::write(bindings.join(name), text).unwrap();
        }
        let trivial = "title: Trivial\nproperties:\n  compatible:\n    enum:\n      - t,tiny\n";
        fs::write(bindings.with_file_name("trivial-devices.yaml"), trivial).unwrap();
        let many: Vec<String> = (0..20_000).map(|i| format!("t,many-{i}")).collect();
        let mut wanted = vec![
            "t,one",
            "t,picked",
            "t,fam-7",
            "t,board-c02",
            "t,txta",
            "t,txtb",
            "t,tiny",
            "t,txtc",
            "t,txtd",
            "t,txte",
            "t,fb",
            "t,kid",
            "t,table",
        ];
        wanted.extend(["", "t,on"]);
        wanted.extend(many.iter().map(String::as_str));
        let b = scan(&dir, &wanted);
        fs::remove_dir_all(&dir).unwrap();

        // Two files that refer to each other, and a property from a pointer into its own file.
        let one = b.best("t,one", &[]).unwrap();
        assert_eq!(one.binding.includes, ["t/two.yaml"]);
        let props = &one.binding.properties;
        assert_eq!(props["foo"].description.as_deref(), Some("From a pointer."));
        assert_eq!(props["bar"].description.as_deref(), Some("From two."));
        assert_eq!(props["bar"].from.as_deref(), Some("two.yaml"));
        assert_eq!(props["foo"].from, None);
        assert_eq!(names(b.get("t,one")), [("one.yaml".into(), Match::Listed)]);

        assert_eq!(
            names(b.get("t,picked")),
            [("generic.yaml".into(), Match::Select)]
        );
        // A pattern names a compatible that the file's text does not; an unanchored one
        // and a file that only checks the form of compatibles name nothing.
        assert_eq!(
            names(b.get("t,fam-7")),
            [("family.yaml".into(), Match::Select)]
        );
        assert!(b.get("t,board-c02").is_empty() && b.get("t,many-5").is_empty());

        assert_eq!(b.legacy("t,txta").len(), 1);
        assert_eq!(b.legacy("t,txtb").len(), 1);
        assert!(b.legacy("t,txtc").is_empty() && b.legacy("t,txte").is_empty());
        // A file named after a compatible that only its example names is still its binding.
        // It comes after the files whose text names the compatible.
        assert_eq!(names_of(b.legacy("t,txtd")), ["txtd.txt", "t,txtd.txt"]);
        // So is a schema named after the compatible it lists only as a fallback.
        assert_eq!(b.best("t,fb", &[]).unwrap().how, Match::Fallback);
        // Children that an allOf branch adds, and one by a $ref into the file.
        assert!(b.best("t,kid", &[]).is_none());
        assert_eq!(
            b.best("t,kid", &["t,par"]).unwrap().child.as_deref(),
            Some("^kid-")
        );
        let table = b.best("t,table", &["t,par"]).unwrap();
        assert!(table.binding.properties.contains_key("reg"));
        assert!(b.legacy("").is_empty() && b.get("").is_empty());
        assert!(b.get("t,on").is_empty() && b.legacy("t,on").is_empty());

        // The kind folder: a schema's, a legacy file's, a top-level schema's name.
        let folders = ["t,one", "t,txta", "t,tiny", "t,on"].map(|c| b.folder(c));
        let [t, tiny] = ["t", "trivial-devices"].map(|f| Some(f.to_string()));
        assert_eq!(folders, [t.clone(), t, tiny, None]);
    }

    /// Every compatible of the STM32MP135F-DK tree that a kernel schema describes is found, with
    /// its title and, when the file has one, its description.
    #[test]
    fn stm32mp135f_dk() {
        let Some(kernel) = kernel() else { return };
        let dts = kernel.join("arch/arm/boot/dts/st/stm32mp135f-dk.dts");
        if !dts.is_file() {
            eprintln!("skipped: no {}", dts.display());
            return;
        }
        let all = dts_compatibles(&kernel, &dts);
        let wanted: Vec<&str> = all.iter().map(String::as_str).collect();
        let b = scan(&kernel, &wanted);
        let mut none = Vec::new();
        for c in &wanted {
            // Any compatible of the tree stands in for the parent, as the dts is read as text.
            let Some(f) = b.best(c, &wanted) else {
                none.push(*c);
                continue;
            };
            let path = f.binding.path.display();
            assert!(f.title.is_some(), "{c}: {path}");
            let text = fs::read_to_string(&f.binding.path).unwrap();
            let has = text.lines().any(|l| l.starts_with("description:"));
            assert!(f.binding.description.is_some() || !has, "{c}: {path}");
        }
        // The board's SoC fallback and two schemas of the dtschema package.
        none.sort_unstable();
        assert_eq!(none, ["simple-bus", "st,stm32mp135", "u-boot,config"]);
        let phy = b.best("ethernet-phy-id0007.c131", &[]).unwrap();
        assert!(phy.binding.path.ends_with("net/ethernet-phy.yaml"));
        let lp = b
            .best("st,stm32-lptimer-counter", &["st,stm32-lptimer"])
            .unwrap();
        assert_eq!(lp.child.as_deref(), Some("counter"));
        assert!(lp.binding.description.is_some());
        assert!(
            b.best("st,stm32-lptimer-counter", &["st,stm32-timers"])
                .is_none()
        );
        let uart = b.best("st,stm32h7-uart", &[]).unwrap();
        assert!(uart.binding.path.ends_with("serial/st,stm32-uart.yaml"));
        // Controllers provide the bus whose controller schema theirs refers to.
        let bus = |c: &str| b.own(c).unwrap().binding.buses().join(" ");
        let buses = ["st,stm32mp13-i2c", "st,stm32h7-spi", "st,stm32h7-uart"].map(bus);
        assert_eq!(buses, ["i2c", "spi", ""]);
        assert!(
            uart.binding
                .includes
                .contains(&"serial/rs485.yaml".to_string())
        );
    }

    /// Patterns name compatibles whatever else is looked up, and unanchored ones name nothing:
    /// at24.yaml's `c02$` does not take a board whose compatible ends in c02.
    #[test]
    fn patterns_on_the_kernel_tree() {
        let Some(kernel) = kernel() else { return };
        let path = |c: &str, parent: &[&str]| {
            let b = scan(&kernel, &[c]);
            b.best(c, parent).map(|f| crate::slashed(&f.binding.path))
        };
        let board = path("dh,stm32mp153c-dhcom-drc02", &[]).unwrap();
        assert!(board.ends_with("arm/stm32/stm32.yaml"), "{board}");
        assert!(
            path("st,24c256", &["st,stm32mp13-i2c"])
                .unwrap()
                .ends_with("eeprom/at24.yaml")
        );
        let nor = path("winbond,w25q128", &["st,stm32mp25-omm"]).unwrap();
        assert!(nor.ends_with("mtd/jedec,spi-nor.yaml"), "{nor}");
    }
}
